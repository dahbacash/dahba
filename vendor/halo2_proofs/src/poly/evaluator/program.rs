//! The evaluation of an [`Ast`] that works every different part of the tree out once.
//!
//! This file is no part of the published crate: see `DAHBA.md` beside `Cargo.toml`.
//!
//! The tree of a circuit's gates names the same parts over and over: a column at a rotation, a
//! selector times a difference, the fifth power of a cell. Walked as a tree, each of them is
//! worked out again wherever it stands, into a vector of its own. Here the tree is first
//! written down as a list of steps in which every different part stands once, each made from
//! steps before it, and the list is then run over the rows, a few rows at a time.
//!
//! A step's value is the field element the walk of the tree gives for that part: the same
//! additions and multiplications of the same values, each done once. So the polynomial that
//! comes out is the same, value for value, and so is the proof it goes into.

use std::collections::HashMap;

use ff::WithSmallOrderMulGroup;

use super::{Ast, AstMul, BasisOps};
use crate::{
    multicore,
    poly::{Basis, EvaluationDomain, Polynomial, Rotation},
};

/// How many rows a step is worked out for at a time: few enough that the values the steps of
/// one such run hold stay in the processor's nearest memory.
const ROWS: usize = 64;

/// How many pieces of work there are for each thread. More than one, so that a slow core does
/// not hold the others up: whichever thread is free takes the next piece.
const PIECES_A_THREAD: usize = 8;

/// How many emptied buffers a piece of work keeps for its next steps
const KEPT: usize = 32;

/// One value of a row, made from the values of steps before it in the list
#[derive(Clone, Copy)]
enum Step<F> {
    /// A registered polynomial, at a rotation
    Poly(usize, Rotation),
    Linear(F),
    Constant(F),
    Add(usize, usize),
    Mul(usize, usize),
    Scale(usize, F),
    Neg(usize),
    /// The first times the scalar, plus the second
    Horner(usize, usize, F),
}

impl<F> Step<F> {
    /// The steps this one is made from
    fn reads(&self) -> [Option<usize>; 2] {
        match *self {
            Step::Poly(..) | Step::Linear(_) | Step::Constant(_) => [None, None],
            Step::Scale(a, _) | Step::Neg(a) => [Some(a), None],
            Step::Add(a, b) | Step::Mul(a, b) | Step::Horner(a, b, _) => [Some(a), Some(b)],
        }
    }
}

/// What makes two parts of the tree the same part. A scalar is told by its bytes.
#[derive(PartialEq, Eq, Hash)]
enum Part {
    Poly(usize, i32),
    Linear(Vec<u8>),
    Constant(Vec<u8>),
    Add(usize, usize),
    Mul(usize, usize),
    Scale(usize, Vec<u8>),
    Neg(usize),
    Horner(usize, usize, Vec<u8>),
}

/// A tree as the list of its different parts, each after the parts it is made from
pub(super) struct Program<F> {
    steps: Vec<Step<F>>,
    /// The last step that reads a step's value
    last: Vec<usize>,
    /// The step whose value is the tree's
    root: usize,
}

/// The parts of a tree that are in the list so far
struct Parts<F> {
    steps: Vec<Step<F>>,
    known: HashMap<Part, usize>,
}

impl<F: WithSmallOrderMulGroup<3>> Parts<F> {
    /// The step of a part: the one in the list where the part is there, else a new one at its end
    fn step(&mut self, part: Part, step: Step<F>) -> usize {
        let steps = &mut self.steps;
        *self.known.entry(part).or_insert_with(|| {
            steps.push(step);
            steps.len() - 1
        })
    }

    /// The step that stands for `ast`, with the parts it is made from before it in the list
    fn step_of<E, B: Basis>(&mut self, ast: &Ast<E, F, B>) -> usize {
        let bytes = |scalar: &F| scalar.to_repr().as_ref().to_vec();
        match ast {
            Ast::Poly(leaf) => self.step(
                Part::Poly(leaf.index, leaf.rotation.0),
                Step::Poly(leaf.index, leaf.rotation),
            ),
            Ast::LinearTerm(scalar) => self.step(Part::Linear(bytes(scalar)), Step::Linear(*scalar)),
            Ast::ConstantTerm(scalar) => {
                self.step(Part::Constant(bytes(scalar)), Step::Constant(*scalar))
            }
            // A sum is the same whichever side comes first, and so is a product
            Ast::Add(a, b) => {
                let (a, b) = (self.step_of(a), self.step_of(b));
                self.step(Part::Add(a.min(b), a.max(b)), Step::Add(a, b))
            }
            Ast::Mul(AstMul(a, b)) => {
                let (a, b) = (self.step_of(a), self.step_of(b));
                self.step(Part::Mul(a.min(b), a.max(b)), Step::Mul(a, b))
            }
            Ast::Scale(a, scalar) => {
                let a = self.step_of(a);
                if *scalar == F::ONE {
                    // The part itself
                    a
                } else if *scalar == -F::ONE {
                    // The tree writes a negation as a product with minus one
                    self.step(Part::Neg(a), Step::Neg(a))
                } else {
                    self.step(Part::Scale(a, bytes(scalar)), Step::Scale(a, *scalar))
                }
            }
            // Term by term: what is there so far times the base, plus the term. The first term
            // stands as it is (nothing times the base, plus it), and no term at all is zero.
            Ast::DistributePowers(terms, base) => {
                let mut sum = None;
                for term in terms.iter() {
                    let term = self.step_of(term);
                    sum = Some(match sum {
                        None => term,
                        Some(sum) => self.step(
                            Part::Horner(sum, term, bytes(base)),
                            Step::Horner(sum, term, *base),
                        ),
                    });
                }
                match sum {
                    Some(sum) => sum,
                    None => self.step(Part::Constant(bytes(&F::ZERO)), Step::Constant(F::ZERO)),
                }
            }
        }
    }
}

/// The values of the steps over one run of rows, and buffers to put the next ones in
struct Work<F> {
    values: Vec<Vec<F>>,
    spare: Vec<Vec<F>>,
}

impl<F> Work<F> {
    /// Takes the value of a step that is not read again, for its buffer
    fn give_back(&mut self, step: usize) {
        let emptied = std::mem::take(&mut self.values[step]);
        if emptied.capacity() > 0 && self.spare.len() < KEPT {
            self.spare.push(emptied);
        }
    }

    /// An empty buffer for a step's value
    fn buffer(&mut self) -> Vec<F> {
        let mut buffer = self.spare.pop().unwrap_or_default();
        buffer.clear();
        buffer
    }
}

impl<F: WithSmallOrderMulGroup<3>> Program<F> {
    pub(super) fn of<E, B: Basis>(ast: &Ast<E, F, B>) -> Self {
        let mut parts = Parts {
            steps: Vec::new(),
            known: HashMap::new(),
        };
        let root = parts.step_of(ast);
        let steps = parts.steps;
        // A step that nothing reads is done with as soon as it is made
        let mut last: Vec<usize> = (0..steps.len()).collect();
        for (at, step) in steps.iter().enumerate() {
            for read in step.reads().into_iter().flatten() {
                last[read] = at;
            }
        }
        // The tree's own value is read when the steps are through
        last[root] = usize::MAX;
        Program { steps, last, root }
    }

    /// How many steps the tree takes: its different parts
    #[cfg(test)]
    pub(super) fn steps(&self) -> usize {
        self.steps.len()
    }

    /// The tree's polynomial over `polys`, the polynomials its leaves name
    pub(super) fn run<B: BasisOps>(
        &self,
        polys: &[Polynomial<F, B>],
        domain: &EvaluationDomain<F>,
    ) -> Polynomial<F, B> {
        // We're working in a single basis, so all polynomials are the same length.
        let poly_len = polys.first().unwrap().len();
        let rows = ROWS.min(poly_len).max(1);
        let runs = poly_len.div_ceil(rows);
        let runs_a_piece = runs
            .div_ceil(multicore::current_num_threads() * PIECES_A_THREAD)
            .max(1);

        let mut result = B::empty_poly(domain);
        multicore::scope(|scope| {
            for (piece, out) in result.chunks_mut(rows * runs_a_piece).enumerate() {
                scope.spawn(move |_| {
                    let mut work = Work {
                        values: self.steps.iter().map(|_| Vec::new()).collect(),
                        spare: Vec::new(),
                    };
                    for (run, out) in out.chunks_mut(rows).enumerate() {
                        let index = piece * runs_a_piece + run;
                        self.rows(polys, domain, poly_len, rows, index, &mut work, out);
                    }
                });
            }
        });
        result
    }

    /// Works the steps out for one run of rows, the `index`th of `rows` rows each, and writes
    /// the tree's values for them to `out`
    #[allow(clippy::too_many_arguments)]
    fn rows<B: BasisOps>(
        &self,
        polys: &[Polynomial<F, B>],
        domain: &EvaluationDomain<F>,
        poly_len: usize,
        rows: usize,
        index: usize,
        work: &mut Work<F>,
        out: &mut [F],
    ) {
        for (at, step) in self.steps.iter().enumerate() {
            let value = match *step {
                // What the tree's leaves are, from where the walk of the tree takes them
                Step::Poly(poly, rotation) => {
                    B::get_chunk_of_rotated(domain, rows, index, &polys[poly], rotation)
                }
                Step::Linear(scalar) => B::linear_term(domain, poly_len, rows, index, scalar),
                Step::Constant(scalar) => B::constant_term(poly_len, rows, index, scalar),
                Step::Add(a, b) => self.of_two(work, at, a, b, |a, b| a + b),
                Step::Mul(a, b) => self.of_two(work, at, a, b, |a, b| a * b),
                Step::Scale(a, scalar) => self.of_one(work, at, a, |a| a * scalar),
                Step::Neg(a) => self.of_one(work, at, a, |a| -a),
                // Not the same either way round: the sum is what is multiplied
                Step::Horner(sum, term, base) => {
                    if self.last[sum] == at && sum != term {
                        let mut value = std::mem::take(&mut work.values[sum]);
                        for (sum, term) in value.iter_mut().zip(work.values[term].iter()) {
                            *sum = *sum * base + *term;
                        }
                        value
                    } else {
                        let mut value = work.buffer();
                        let (sum, term) = (&work.values[sum], &work.values[term]);
                        value.extend(sum.iter().zip(term.iter()).map(|(sum, term)| *sum * base + *term));
                        value
                    }
                }
            };
            work.values[at] = value;
            // What was read here for the last time gives its buffer to a later step
            for read in step.reads().into_iter().flatten() {
                if self.last[read] == at {
                    work.give_back(read);
                }
            }
            if self.last[at] == at {
                work.give_back(at);
            }
        }
        out.copy_from_slice(&work.values[self.root]);
        work.give_back(self.root);
    }

    /// The value of a step made from one other, written over it where it is read here for the
    /// last time
    fn of_one(&self, work: &mut Work<F>, at: usize, a: usize, op: impl Fn(F) -> F) -> Vec<F> {
        if self.last[a] == at {
            let mut value = std::mem::take(&mut work.values[a]);
            for a in value.iter_mut() {
                *a = op(*a);
            }
            return value;
        }
        let mut value = work.buffer();
        value.extend(work.values[a].iter().map(|a| op(*a)));
        value
    }

    /// The value of a step made from two others, by an operation that gives the same whichever
    /// of the two comes first. It is written over one that is read here for the last time.
    fn of_two(
        &self,
        work: &mut Work<F>,
        at: usize,
        a: usize,
        b: usize,
        op: impl Fn(F, F) -> F,
    ) -> Vec<F> {
        if a == b {
            return self.of_one(work, at, a, |a| op(a, a));
        }
        let (over, other) = if self.last[a] == at {
            (a, b)
        } else if self.last[b] == at {
            (b, a)
        } else {
            let mut value = work.buffer();
            let (a, b) = (&work.values[a], &work.values[b]);
            value.extend(a.iter().zip(b.iter()).map(|(a, b)| op(*a, *b)));
            return value;
        };
        let mut value = std::mem::take(&mut work.values[over]);
        for (over, other) in value.iter_mut().zip(work.values[other].iter()) {
            *over = op(*over, *other);
        }
        value
    }
}
