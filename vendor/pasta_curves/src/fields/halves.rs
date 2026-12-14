//! The fields' multiplication on 32-bit halves of their limbs, for targets whose widest product
//! is 64 bits.
//!
//! The portable arithmetic of this crate multiplies two 64-bit limbs into a 128-bit product.
//! A target with no instruction for that calls a library routine in its place: WebAssembly has
//! none, and one field multiplication is 32 such calls there. Here the same multiplication is
//! made of products of two 32-bit halves, each one instruction, each fitting 64 bits together
//! with everything carried into it.
//!
//! What it answers is what the portable multiplication answers, limb for limb: the Montgomery
//! product before its last subtraction of the modulus, which the fields do as they always did.
//!
//! Constant time: no branch and no index depends on a value.
//!
//! This module is not part of `pasta_curves` as published: see `DAHBA.md` at the crate's root.

const LOW: u64 = 0xffff_ffff;

/// The 32-bit halves of four 64-bit limbs, least significant first: each under 2^32
#[inline(always)]
pub(crate) const fn halves(limbs: &[u64; 4]) -> [u64; 8] {
    [
        limbs[0] & LOW,
        limbs[0] >> 32,
        limbs[1] & LOW,
        limbs[1] >> 32,
        limbs[2] & LOW,
        limbs[2] >> 32,
        limbs[3] & LOW,
        limbs[3] >> 32,
    ]
}

/// `a * b / 2^256 mod m`, as a value under `2m`: the Montgomery product, less the last
/// subtraction of the modulus.
///
/// `m` is the modulus in halves, odd and under 2^255, and `inv` is `-m^-1 mod 2^32`. One of `a`
/// and `b` is under `m`; the other may be any 256-bit value (as where a field brings such a value
/// into Montgomery form by multiplying it with `R^2`).
///
/// This is coarsely integrated operand scanning (Koç, Acar, Kaliski: "Analyzing and Comparing
/// Montgomery Multiplication Algorithms", 1996) on eight limbs of 32 bits. With `b_i` the halves
/// of `b`, round `i` leaves `t = (a * (b mod 2^(32 i + 32)) + k * m) / 2^(32 i + 32)` for some
/// `k < 2^(32 i + 32)`, which is under `max(a, b) + m`: under 2^257, so it has a ninth limb of 0
/// or 1 (`top`), and after the last round it is under `min(a, b) + m`, which is under `2m`, so
/// under 2^256, and `top` is 0.
///
/// Every sum below is of a 64-bit product of two halves and two values under 2^32: at most
/// `(2^32 - 1)^2 + 2 (2^32 - 1) = 2^64 - 1`. Nothing overflows, and the wrapping operations are
/// exact: they are spelled out so that a build with overflow checks does not check each of them.
#[inline(always)]
pub(crate) const fn montgomery_mul(a: &[u64; 4], b: &[u64; 4], m: &[u64; 8], inv: u64) -> [u64; 4] {
    let (a, b) = (halves(a), halves(b));
    let mut t = [0u64; 8];
    let mut top = 0u64;
    let mut i = 0;
    while i < 8 {
        // t += a * b_i
        let mut carry = 0u64;
        let mut j = 0;
        while j < 8 {
            let sum = t[j].wrapping_add(a[j].wrapping_mul(b[i])).wrapping_add(carry);
            t[j] = sum & LOW;
            carry = sum >> 32;
            j += 1;
        }
        // At most 2^32: `top` is 0 or 1, and where it is 1 the carry is under 2^32 - 1
        let above = top.wrapping_add(carry);

        // t = (t + k * m) / 2^32, with the k that makes the lowest limb of the sum zero
        let k = t[0].wrapping_mul(inv) & LOW;
        let mut carry = t[0].wrapping_add(k.wrapping_mul(m[0])) >> 32;
        let mut j = 1;
        while j < 8 {
            let sum = t[j].wrapping_add(k.wrapping_mul(m[j])).wrapping_add(carry);
            t[j - 1] = sum & LOW;
            carry = sum >> 32;
            j += 1;
        }
        let sum = above.wrapping_add(carry);
        t[7] = sum & LOW;
        top = sum >> 32;
        i += 1;
    }
    debug_assert!(top == 0);
    [
        t[0] | (t[1] << 32),
        t[2] | (t[3] << 32),
        t[4] | (t[5] << 32),
        t[6] | (t[7] << 32),
    ]
}

#[cfg(test)]
mod tests {
    use rand::{Rng, SeedableRng};
    use rand_xorshift::XorShiftRng;

    use crate::fields::{Fp, Fq, fp, fq};

    /// Limbs that carry in every way a half can: nothing, one, all ones, and the borders between
    /// the halves
    const EDGES: [u64; 20] = [
        0,
        1,
        2,
        0x7fff_ffff,
        0x8000_0000,
        0xffff_fffe,
        0xffff_ffff,
        0x1_0000_0000,
        0x1_0000_0001,
        0x1_ffff_ffff,
        0x7fff_ffff_ffff_ffff,
        0x8000_0000_0000_0000,
        0x8000_0000_8000_0000,
        0xffff_fffe_ffff_ffff,
        0xffff_ffff_0000_0000,
        0xffff_ffff_0000_0001,
        0xffff_ffff_7fff_ffff,
        0xffff_ffff_ffff_fffe,
        0xffff_ffff_ffff_ffff,
        0x0000_0001_ffff_fffe,
    ];

    /// A limb: half the time one of the edges, else any
    fn limb(rng: &mut XorShiftRng) -> u64 {
        let pick = rng.next_u64();
        if pick & 1 == 0 {
            EDGES[(pick >> 1) as usize % EDGES.len()]
        } else {
            rng.next_u64()
        }
    }

    macro_rules! same_as_wide {
        ($name:ident, $field:ident, $module:ident) => {
            #[test]
            fn $name() {
                let modulus = $module::MODULUS.0;
                // The modulus is 2^254 and a part of 126 bits. Under it: any value under 2^254, and
                // 2^254 with a part under 2^124
                let under = |rng: &mut XorShiftRng| -> $field {
                    let limbs = [limb(rng), limb(rng), limb(rng), limb(rng)];
                    if rng.next_u64() & 3 == 0 {
                        $field([limbs[0], limbs[1] & 0x0fff_ffff_ffff_ffff, 0, 0x4000_0000_0000_0000])
                    } else {
                        $field([limbs[0], limbs[1], limbs[2], limbs[3] & 0x3fff_ffff_ffff_ffff])
                    }
                };
                // Any 256 bits, as a value is before it is brought into Montgomery form
                let any = |rng: &mut XorShiftRng| -> $field { $field([limb(rng), limb(rng), limb(rng), limb(rng)]) };
                let same = |a: &$field, b: &$field| {
                    assert_eq!(a.mul_halves(b).0, a.mul_wide(b).0, "{:x?} * {:x?}", a.0, b.0);
                };

                // The values at the borders, each with each
                let mut borders = vec![
                    $field([0, 0, 0, 0]),
                    $field([1, 0, 0, 0]),
                    $field([2, 0, 0, 0]),
                    $field::one(),
                    $module::R2,
                    $module::R3,
                    $field([u64::MAX, u64::MAX, u64::MAX, 0x3fff_ffff_ffff_ffff]),
                    $field([0, 0, 0, 0x4000_0000_0000_0000]),
                    $field([1, 0, 0, 0x4000_0000_0000_0000]),
                    $field([u64::MAX, 0, 0, 0x4000_0000_0000_0000]),
                    $field([0, 0, 0, 0x2000_0000_0000_0000]),
                    $field([0xffff_ffff, 0xffff_ffff, 0xffff_ffff, 0xffff_ffff]),
                    $field([0xffff_ffff_0000_0000, 0xffff_ffff_0000_0000, 0xffff_ffff_0000_0000, 0x3fff_ffff_0000_0000]),
                ];
                // The modulus less 1, 2, 2^32, 2^64 and 2^96: the largest values there are
                for less in [[1u64, 0], [2, 0], [0x1_0000_0000, 0], [0, 1], [0, 0x1_0000_0000]] {
                    let (low, borrow) = modulus[0].overflowing_sub(less[0]);
                    let high = modulus[1] - less[1] - u64::from(borrow);
                    borders.push($field([low, high, modulus[2], modulus[3]]));
                }
                for edge in EDGES {
                    borders.push($field([edge, 0, 0, 0]));
                    borders.push($field([0, edge, 0, 0]));
                    borders.push($field([0, 0, edge, 0]));
                    borders.push($field([edge, edge, edge, edge & 0x3fff_ffff_ffff_ffff]));
                }
                for a in &borders {
                    assert_eq!(a.mul_halves(a).0, a.square_wide().0, "{:x?} squared", a.0);
                    for b in &borders {
                        same(a, b);
                    }
                }

                let mut rng = XorShiftRng::from_seed([0x59, 0x62, 0xbe, 0x5d, 0x76, 0x3d, 0x31, 0x8d, 0x17, 0xdb, 0x37, 0x32, 0x54, 0x06, 0xbc, 0xe5]);
                let rounds = if cfg!(debug_assertions) { 200_000 } else { 4_000_000 };
                for _ in 0..rounds {
                    let (a, b) = (under(&mut rng), under(&mut rng));
                    same(&a, &b);
                    assert_eq!(a.mul_halves(&a).0, a.square_wide().0, "{:x?} squared", a.0);
                    // One of the two is any 256 bits, on either side
                    let wide = any(&mut rng);
                    same(&wide, &b);
                    same(&a, &wide);
                    // And against the borders
                    let border = &borders[rng.next_u64() as usize % borders.len()];
                    same(&a, border);
                    same(border, &b);
                    same(&wide, border);
                }
            }
        };
    }

    same_as_wide!(fp_halves_multiply_as_wide_limbs_do, Fp, fp);
    same_as_wide!(fq_halves_multiply_as_wide_limbs_do, Fq, fq);
}
