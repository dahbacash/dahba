//! Payments: from the public or the private balance, to a public or a private address.

use dahba_shielded::{
    BundleToSeal, PoolBundleToSeal,
    address::decode_address,
    empty_anchor,
    orchard::{
        self, Anchor,
        builder::{Builder, BundleType, UnauthorizedBundle},
        bundle::Flags,
        keys::{Scope, SpendAuthorizingKey},
        value::NoteValue,
    },
    pool_version, rng, seal_pools_transaction, seal_transaction,
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus_core::{
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    },
    mass::{Mass, MassCalculator},
    shielded::payload_size,
    sign::sign_input,
    subnets::{SUBNETWORK_ID_NATIVE, SUBNETWORK_ID_SHIELDED},
    tx::{
        MutableTransaction, PopulatedTransaction, Transaction, TransactionId, TransactionInput, TransactionOutpoint,
        TransactionOutput, UtxoEntry,
    },
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_txscript::{
    pay_to_address_script, pay_to_script_hash_script,
    quantum::{Scheme, quantum_safe_signature_script, quantum_safe_signature_script_len},
};
use web_time::Instant;
use zeroize::Zeroizing;

use crate::{
    Error, OwnedNote, Reserved, Utxo, Wallet, format_amount,
    keys::second_key,
    memo::{self, Memo},
};

/// A Schnorr signature script: one push of a 64-byte signature and the sighash type
const SIGNATURE_SCRIPT_LEN: usize = 66;

/// How many pieces of private funds one transaction can spend: as many shielded actions as fit in a
/// block (a test holds this to the network's limits). A block reward is one piece, so a miner's
/// funds come in many.
pub const MAX_SPENDS: usize = 11;

/// How many transactions one payment may be sent as. Past that the pieces are better combined first.
pub const MAX_TRANSACTIONS: usize = 50;

/// What the wallet's other side brings over beyond what a payment lacks, where it has that much: a
/// coin, so that a fee that went up while it came is still paid
const SPARE: u64 = kaspa_consensus_core::constants::SOMPI_PER_KASPA;

/// How a bundle is built, and the fewest actions that gives it. A bundle has an action for every
/// note it spends or makes, whichever is more. A payment out of a private balance to a private
/// address has two at least: nearly every one makes two notes, the payment and its change, and one
/// that leaves no change is filled up to look like the rest. Any other bundle has as many as it
/// needs and no more: its transaction says in public what it moves into or out of the private
/// side, so a second action would hide only that one note was enough, and the proof of two takes
/// about twice as long as the proof of one.
pub(crate) fn bundle_of(between_private: bool) -> (BundleType, usize) {
    if between_private { (BundleType::DEFAULT, 2) } else { (BundleType::UNPADDED, 1) }
}

/// Said where the whole of a payment would cost more than the fee its form showed
pub const FEE_WENT_UP: &str = "The network fee went up. Check the new fee and send again.";

/// Said where the node stopped answering right as a transaction was handed to it: whether it has
/// it is then not known
pub const NO_ANSWER: &str = "The node stopped answering as the payment was handed to it. Look at Transactions in a minute before you send again.";

fn sentence(why: &str) -> String {
    let mut letters = why.trim().chars();
    letters.next().map(|first| first.to_uppercase().chain(letters).collect()).unwrap_or_default()
}

/// What is said where a payment or a trade stopped after the wallet moved coins between its own
/// balances for it, and before any of it went to the receiver or the market
pub fn only_brought(why: &str) -> String {
    format!("Nothing left your wallet. Coins only moved between your own balances. {}", sentence(why))
}

/// What is said where a payment that goes as several transactions stopped part of the way: how
/// much of it is with the receiver (`paid` of `amount`, in sompi) and how much is not, so that what
/// is sent again is the rest and not all of it. `own`: it is a move to the wallet's other balance.
pub fn sent_in_part(own: bool, paid: u64, amount: u64, why: &str) -> String {
    let (paid, left, amount) = (format_amount(paid), format_amount(amount.saturating_sub(paid)), format_amount(amount));
    let done = if own { "moved" } else { "sent" };
    format!("{paid} DAH of {amount} DAH was {done}. {left} DAH was not {done}: {}", sentence(why))
}

/// A payment out of the side picked and, where that side is short, what the wallet's other side
/// sends over to it first ([`Wallet::plan_from_both`])
#[derive(Clone, Debug)]
pub struct FromBoth {
    /// The payments of the wallet to itself that bring the rest over. Empty where the side picked
    /// holds all of it.
    pub brings: Vec<Plan>,
    /// The payment itself. Empty while something is to be brought: it is worked out once that has
    /// come.
    pub pays: Vec<Plan>,
    /// The most the payment itself costs once what is brought has come. Nothing where nothing is
    /// brought: the fees of `pays` say it.
    pub fee_then: u64,
    /// How many transactions the payment itself is once what is brought has come: more than one
    /// where the private funds for it are in more pieces than one transaction spends
    pub pays_then: usize,
}

impl FromBoth {
    /// How many transactions all of it is
    pub fn transactions(&self) -> usize {
        self.brings.len().saturating_add(if self.brings.is_empty() { self.pays.len() } else { self.pays_then })
    }

    /// The fees of all of it
    pub fn fee(&self) -> u64 {
        self.brings.iter().chain(&self.pays).fold(self.fee_then, |fee, plan| fee.saturating_add(plan.fee))
    }

    /// The fees of all of it once the payment itself was worked out (`pays`), after what was
    /// brought came: held against the fee the form showed before any of the payment goes out
    pub fn fee_with(&self, pays: &[Plan]) -> u64 {
        self.brings.iter().chain(pays).fold(0u64, |fee, plan| fee.saturating_add(plan.fee))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Public,
    Private,
}

#[derive(Clone, Debug)]
pub enum Destination {
    Public(Address),
    Private(PrivateTo),
}

/// A private address to pay, and the note that goes with the payment: a part of where the payment
/// goes, so that it stays with every transaction the payment is made of
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateTo {
    pub address: orchard::Address,
    pub memo: Option<Memo>,
}

impl From<orchard::Address> for PrivateTo {
    fn from(address: orchard::Address) -> Self {
        Self { address, memo: None }
    }
}

impl Destination {
    /// The same with a note that says `words`, for a payment to a private address. Words to a
    /// public address are refused: whoever looks at the chain would read them, forever. No words,
    /// or only spaces, leave it as it is.
    pub fn saying(self, words: &str) -> Result<Self, Error> {
        let Some(memo) = Memo::new(words)? else { return Ok(self) };
        match self {
            Self::Private(to) => Ok(Self::Private(PrivateTo { memo: Some(memo), ..to })),
            Self::Public(_) => Err(Error::MemoInPublic),
        }
    }

    /// The note that goes with it
    pub fn memo(&self) -> Option<&Memo> {
        match self {
            Self::Private(PrivateTo { memo, .. }) => memo.as_ref(),
            Self::Public(_) => None,
        }
    }
}

/// A payment worked out but not yet built: what it spends and what it costs
#[derive(Clone, Debug)]
pub struct Plan {
    pub source: Source,
    pub destination: Destination,
    pub amount: u64,
    pub fee: u64,
    /// What comes back to the wallet, on the side it was paid from
    pub change: u64,
    utxos: Vec<(TransactionOutpoint, Utxo)>,
    notes: Vec<OwnedNote>,
}

impl Plan {
    /// Whether `other` is the same payment out of the same coins and pieces: a transaction built
    /// from the one is the transaction the other would build
    pub fn same_as(&self, other: &Plan) -> bool {
        let same_destination = match (&self.destination, &other.destination) {
            (Destination::Public(one), Destination::Public(two)) => one == two,
            (Destination::Private(one), Destination::Private(two)) => one == two,
            _ => false,
        };
        same_destination
            && (self.source, self.amount, self.fee, self.change) == (other.source, other.amount, other.fee, other.change)
            && self.utxos.iter().map(|(outpoint, _)| outpoint).eq(other.utxos.iter().map(|(outpoint, _)| outpoint))
            && self.notes.iter().map(|note| note.nullifier).eq(other.notes.iter().map(|note| note.nullifier))
    }
}

pub(crate) fn build_error(err: impl std::fmt::Debug) -> Error {
    Error::Build(format!("{err:?}"))
}

impl Wallet {
    /// Reads an address of either kind
    pub fn parse_destination(&self, text: &str) -> Result<Destination, Error> {
        let text = text.trim();
        if let Ok(address) = decode_address(self.keys.network, text) {
            return Ok(Destination::Private(address.into()));
        }
        match Address::try_from(text) {
            // A text of the private kind which is no private address is no address at all
            Ok(address) if address.prefix == self.keys.network.into() && address.version != Version::Shielded => {
                Ok(Destination::Public(address))
            }
            _ => Err(Error::BadAddress),
        }
    }

    /// The wallet's own address on the other side, for moving funds between its two balances
    pub fn own_destination(&self, source: Source) -> Destination {
        match source {
            Source::Public => Destination::Private(self.keys.private_address().into()),
            Source::Private => Destination::Public(self.public_address()),
        }
    }

    /// Works out a payment: which funds it spends and the fee at `feerate` sompi per gram of mass
    pub fn plan(&self, source: Source, destination: Destination, amount: u64, feerate: f64) -> Result<Plan, Error> {
        if amount == 0 {
            return Err(Error::ZeroAmount);
        }
        let mut plan = Plan { source, destination, amount, fee: 0, change: 0, utxos: vec![], notes: vec![] };
        // The fee depends on the size, which depends on what is spent, which depends on the fee.
        // The fee only ever goes up here, so this settles in a few rounds.
        let mut change_to_fee = None;
        for _ in 0..16 {
            let needed = amount.checked_add(plan.fee).ok_or(Error::TooLarge)?;
            let selected = match self.select(&mut plan, needed) {
                // Everything the wallet has pays for the payment, and not for carrying the small
                // change as well: the change goes to the miners with the fee
                Err(Error::InsufficientFunds { .. }) if change_to_fee.is_some() => return Ok(change_to_fee.expect("checked")),
                // Say how much one payment can carry: the largest pieces, less the fee of spending them
                Err(Error::TooManyPieces { pieces, .. }) => {
                    let total = plan.notes.iter().fold(0u64, |total, note| total.saturating_add(note.value));
                    let fee = (self.fee_mass(&plan)? as f64 * feerate).ceil() as u64;
                    return Err(Error::TooManyPieces { pieces, most: format_amount(total.saturating_sub(fee)) });
                }
                selected => selected?,
            };
            plan.change = selected.checked_sub(needed).expect("select covers what is needed");
            let mass = match self.fee_mass(&plan) {
                // The network turns very small public outputs away. When it is the change that is
                // too small, it goes to the miners with the fee instead.
                Err(Error::TooSmall) if plan.source == Source::Public && self.is_dust(plan.change) => {
                    plan.fee = plan.fee.saturating_add(std::mem::take(&mut plan.change));
                    self.fee_mass(&plan)?
                }
                mass => mass?,
            };
            let fee = (mass as f64 * feerate).ceil() as u64;
            if fee <= plan.fee {
                return Ok(plan);
            }
            change_to_fee = self.without_change(&plan, feerate);
            plan.fee = fee;
        }
        Err(Error::TooLarge)
    }

    /// The same payment with its public change left to the miners, if the change is too small to be
    /// worth an output (a small output is charged for the room it takes in every node, more the
    /// smaller it is) and the funds picked pay the fee without it. For a payment of nearly
    /// everything from addresses whose fee is above the smallest output the network carries.
    fn without_change(&self, plan: &Plan, feerate: f64) -> Option<Plan> {
        let carrying = self.params.storage_mass_parameter.checked_div(plan.change)? as f64 * feerate;
        if plan.source != Source::Public || carrying < plan.change as f64 {
            return None;
        }
        let mut without = plan.clone();
        without.fee = without.fee.saturating_add(std::mem::take(&mut without.change));
        let fee = (self.fee_mass(&without).ok()? as f64 * feerate).ceil() as u64;
        (fee <= without.fee).then_some(without)
    }

    /// Whether a public output of this amount is too small for any transaction to carry
    pub(crate) fn is_dust(&self, amount: u64) -> bool {
        let limit = self.params.block_mass_limits.storage;
        self.params.storage_mass_parameter.checked_div(amount).is_some_and(|storage_mass| storage_mass > limit)
    }

    /// Picks funds worth at least `needed`, largest first, and returns their total
    fn select(&self, plan: &mut Plan, needed: u64) -> Result<u64, Error> {
        let (mut total, mut available) = (0u64, 0u64);
        plan.utxos.clear();
        plan.notes.clear();
        match plan.source {
            Source::Public => {
                let mut utxos: Vec<_> = self
                    .state
                    .utxos
                    .iter()
                    .filter(|(outpoint, utxo)| self.is_mature(utxo) && !self.is_reserved(Reserved::Utxo(**outpoint)))
                    .map(|(outpoint, utxo)| (*outpoint, utxo.clone()))
                    .collect();
                utxos.sort_by_key(|(outpoint, utxo)| {
                    (std::cmp::Reverse(utxo.amount), outpoint.transaction_id.as_bytes(), outpoint.index)
                });
                for (outpoint, utxo) in utxos {
                    available = available.saturating_add(utxo.amount);
                    if total < needed {
                        total = total.saturating_add(utxo.amount);
                        plan.utxos.push((outpoint, utxo));
                    }
                }
            }
            Source::Private => {
                let mut notes: Vec<_> = self.spendable_notes().collect();
                notes.sort_by_key(|note| (std::cmp::Reverse(note.value), note.position));
                for note in &notes {
                    available = available.saturating_add(note.value);
                    if total < needed {
                        total = total.saturating_add(note.value);
                        plan.notes.push((*note).clone());
                    }
                }
                // The funds are there, in more pieces than one transaction can spend. The plan is left
                // holding the largest ones, for the caller to say what they come to.
                if total >= needed && plan.notes.len() > MAX_SPENDS {
                    plan.notes.truncate(MAX_SPENDS);
                    return Err(Error::TooManyPieces { pieces: notes.len(), most: String::new() });
                }
            }
        }
        if total < needed {
            return Err(Error::InsufficientFunds { needed: format_amount(needed), available: format_amount(available) });
        }
        Ok(total)
    }

    /// Works out a payment of the wallet to itself that turns up to [`MAX_SPENDS`] pieces of private
    /// funds into one, smallest first. A wallet that mines does this to be able to send more at once.
    pub fn plan_combine(&self, feerate: f64) -> Result<Plan, Error> {
        // A wallet that mines can hold a great many pieces: only the few that are
        // combined are copied out
        let mut notes: Vec<&OwnedNote> = self.spendable_notes().collect();
        if notes.len() < 2 {
            return Err(Error::NothingToCombine);
        }
        let smallest_first = |note: &&OwnedNote| (note.value, note.position);
        if notes.len() > MAX_SPENDS {
            notes.select_nth_unstable_by_key(MAX_SPENDS.saturating_sub(1), smallest_first);
            notes.truncate(MAX_SPENDS);
        }
        notes.sort_by_key(smallest_first);
        let notes: Vec<OwnedNote> = notes.into_iter().cloned().collect();
        let total = notes.iter().fold(0u64, |total, note| total.saturating_add(note.value));
        let destination = Destination::Private(self.keys.private_address().into());
        let mut plan = Plan { source: Source::Private, destination, amount: total, fee: 0, change: 0, utxos: vec![], notes };
        // The size, and so the fee, depends on the number of pieces alone
        plan.fee = (self.fee_mass(&plan)? as f64 * feerate).ceil() as u64;
        plan.amount = total.checked_sub(plan.fee).filter(|amount| *amount > 0).ok_or(Error::NothingToCombine)?;
        Ok(plan)
    }

    /// Whether the plan pays out of the private balance to a private address
    fn between_private(plan: &Plan) -> bool {
        plan.source == Source::Private && matches!(plan.destination, Destination::Private(_))
    }

    /// How many shielded actions the plan's bundle has (zero if it has no bundle): one for every
    /// note it spends, and no fewer than a bundle of its kind has ([`bundle_of`]). The notes it
    /// makes, the payment and its change, fit in those.
    fn actions(plan: &Plan) -> usize {
        match (plan.source, &plan.destination) {
            (Source::Public, Destination::Public(_)) => 0,
            _ => plan.notes.len().max(bundle_of(Self::between_private(plan)).1),
        }
    }

    /// What spending a piece of public funds takes: how long its signature script is, and how many
    /// signature operations it declares. A quantum-safe address takes two signatures and its script,
    /// an earlier one a Schnorr signature.
    pub(crate) fn signature_cost(&self, utxo: &Utxo) -> (usize, u8) {
        match self.keys.scheme_of(utxo.path, &utxo.script_public_key) {
            Some(scheme) => (quantum_safe_signature_script_len(scheme), scheme.sig_ops()),
            None => (SIGNATURE_SCRIPT_LEN, 1),
        }
    }

    /// The transparent parts of the plan's transaction. With `stand_in` every input carries zeroes
    /// as long as its signatures will be; without, nothing yet.
    fn transparent_parts(&self, plan: &Plan, stand_in: bool) -> (Vec<TransactionInput>, Vec<TransactionOutput>) {
        let inputs = plan
            .utxos
            .iter()
            .map(|(outpoint, utxo)| {
                let (length, signature_operations) = self.signature_cost(utxo);
                TransactionInput::new(*outpoint, vec![0; if stand_in { length } else { 0 }], 0, signature_operations)
            })
            .collect();
        let mut outputs = vec![];
        if let Destination::Public(address) = &plan.destination {
            outputs.push(TransactionOutput::new(plan.amount, pay_to_address_script(address)));
        }
        if plan.source == Source::Public && plan.change > 0 {
            outputs.push(TransactionOutput::new(plan.change, pay_to_address_script(&self.keys.public_address(Self::CHANGE))));
        }
        (inputs, outputs)
    }

    fn entries(plan: &Plan) -> Vec<UtxoEntry> {
        plan.utxos
            .iter()
            .map(|(_, utxo)| UtxoEntry::new(utxo.amount, utxo.script_public_key.clone(), utxo.daa_score, utxo.is_coinbase, None))
            .collect()
    }

    /// The net amount the plan's bundle takes out of the pool. A plan only holds amounts the wallet
    /// has, which are far below `i64::MAX`.
    fn value_balance(plan: &Plan) -> i64 {
        match (plan.source, &plan.destination) {
            (Source::Public, Destination::Private(_)) => 0i64.saturating_sub_unsigned(plan.amount),
            (Source::Private, Destination::Private(_)) => 0i64.saturating_add_unsigned(plan.fee),
            (Source::Private, Destination::Public(_)) => 0i64.saturating_add_unsigned(plan.amount.saturating_add(plan.fee)),
            (Source::Public, Destination::Public(_)) => 0,
        }
    }

    /// The mass the fee is charged on. Measured on a stand-in of the final transaction: same size,
    /// same inputs and outputs, zeroes where signatures and proof will be.
    fn fee_mass(&self, plan: &Plan) -> Result<u64, Error> {
        let (inputs, outputs) = self.transparent_parts(plan, true);
        let actions = Self::actions(plan);
        let stand_in = if actions == 0 {
            Transaction::new(0, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![])
        } else {
            let mut payload = vec![0; payload_size(actions)];
            payload[0] = u8::try_from(actions).map_err(|_| Error::TooLarge)?;
            payload[2..10].copy_from_slice(&Self::value_balance(plan).to_le_bytes());
            Transaction::new(0, inputs, outputs, 0, SUBNETWORK_ID_SHIELDED, 0, payload)
        };
        self.mass_of(&stand_in, Self::entries(plan))
    }

    /// The mass a fee is charged on, of a stand-in of a transaction and what it spends in public
    pub(crate) fn mass_of(&self, stand_in: &Transaction, entries: Vec<UtxoEntry>) -> Result<u64, Error> {
        let calculator = MassCalculator::new_with_consensus_params(&self.params);
        let non_contextual = calculator.calc_non_contextual_masses(stand_in);
        let contextual = calculator.calc_contextual_masses(&PopulatedTransaction::new(stand_in, entries)).ok_or(Error::TooLarge)?;
        let limits = &self.params.block_mass_limits;
        // Storage mass is what a small output costs, and no block takes a transaction over a limit
        if contextual.storage_mass > limits.storage {
            return Err(Error::TooSmall);
        }
        if non_contextual.compute_mass > limits.compute || non_contextual.transient_mass > limits.transient {
            return Err(Error::TooLarge);
        }
        // The three kinds of mass weigh against each other as the block limits do, which is how nodes
        // price a transaction
        Ok(Mass::new(non_contextual, contextual).normalized_max(&limits.cofactors()))
    }

    /// Builds the plan's transaction up to the slow part: what is left is the privacy proof and the
    /// signatures, which [`Unsealed::seal`] does without the wallet.
    pub fn prepare(&self, plan: &Plan) -> Result<Unsealed, Error> {
        let (inputs, outputs) = self.transparent_parts(plan, false);
        let transaction = Transaction::new(0, inputs, outputs, 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
        let mut unsealed = Unsealed { transaction, bundle: None, pools: vec![], signing: None };

        if Self::actions(plan) > 0 {
            let viewing_key = &self.keys.viewing_key;
            // The tree as of the newest anchor. A plan only holds notes it covers.
            let paths = plan
                .notes
                .iter()
                .map(|note| self.state.tree.witness(note.position))
                .collect::<Option<Vec<_>>>()
                .ok_or(Error::Build("the tree has no path for a note".into()))?;
            // Every path leads to the same root: that anchor's
            let (flags, anchor) = match (plan.notes.first(), paths.first()) {
                (Some(note), Some(path)) => {
                    let note = note.to_note().ok_or(Error::Build("a stored note is damaged".into()))?;
                    (pool_version().default_flags(), path.root(note.commitment().into()))
                }
                _ => (Flags::SPENDS_DISABLED, Option::from(Anchor::from_bytes(empty_anchor())).expect("the empty root is valid")),
            };

            let (kind, _) = bundle_of(Self::between_private(plan));
            let mut builder = Builder::new(kind, pool_version(), flags, anchor).map_err(build_error)?;
            for (note, path) in plan.notes.iter().zip(paths) {
                let note = note.to_note().ok_or(Error::Build("a stored note is damaged".into()))?;
                builder.add_spend(viewing_key.clone(), note, path).map_err(build_error)?;
            }
            // With the outgoing viewing key the seed phrase can decrypt what was sent: the wallet
            // that paid reads the note on it too
            if let Destination::Private(to) = &plan.destination {
                let ovk = viewing_key.to_ovk(Scope::External);
                let memo = memo::of_coins(to.memo.as_ref());
                builder.add_output(Some(ovk), to.address, NoteValue::from_raw(plan.amount), memo).map_err(build_error)?;
            }
            if plan.source == Source::Private && plan.change > 0 {
                let ovk = viewing_key.to_ovk(Scope::Internal);
                let change = NoteValue::from_raw(plan.change);
                builder.add_output(Some(ovk), self.keys.private_change_address(), change, memo::of_coins(None)).map_err(build_error)?;
            }
            let (bundle, _) = builder.build::<i64>(rng()).map_err(build_error)?.ok_or(Error::Build("empty bundle".into()))?;
            debug_assert_eq!(*bundle.value_balance(), Self::value_balance(plan));
            // The fee was worked out on a bundle of this many actions
            if bundle.actions().len() != Self::actions(plan) {
                return Err(Error::Build("a bundle is not the size its fee was worked out on".into()));
            }

            // One key signs for every note of this wallet
            let spend_keys = plan.notes.first().map(|_| SpendAuthorizingKey::from(&self.keys.spending_key)).into_iter().collect();
            unsealed.bundle = Some((bundle, spend_keys));
        }

        if !plan.utxos.is_empty() {
            let keys = plan.utxos.iter().map(|(_, utxo)| Some(self.input_keys(utxo))).collect();
            unsealed.signing = Some((keys, Self::entries(plan)));
        }
        Ok(unsealed)
    }

    /// What signs for one piece of the wallet's public funds
    pub(crate) fn input_keys(&self, utxo: &Utxo) -> InputKeys {
        InputKeys {
            schnorr: Zeroizing::new(self.keys.secret_key(utxo.path).secret_bytes()),
            quantum_safe: self
                .keys
                .scheme_of(utxo.path, &utxo.script_public_key)
                .map(|scheme| (scheme, self.keys.quantum_safe_seed(scheme, utxo.path), self.keys.public_script(scheme, utxo.path))),
        }
    }

    /// Builds, proves and signs the plan's transaction. A plan with a private side takes about a second.
    pub fn build(&self, plan: &Plan) -> Result<Transaction, Error> {
        self.prepare(plan)?.seal(None)
    }

    /// Sets the funds a plan uses aside, as a payment that was handed to the node does, until it
    /// shows up on the chain
    pub fn reserve(&mut self, plan: &Plan) {
        let now = Instant::now();
        self.reserved.extend(plan.utxos.iter().map(|(outpoint, _)| (Reserved::Utxo(*outpoint), now)));
        self.reserved.extend(plan.notes.iter().map(|note| (Reserved::Note(note.nullifier), now)));
    }

    /// Whether the plan's payment is on the chain: the funds it spends are gone from the wallet
    pub fn has_landed(&self, plan: &Plan) -> bool {
        plan.utxos.iter().all(|(outpoint, _)| !self.state.utxos.contains_key(outpoint))
            && plan.notes.iter().all(|note| !self.state.notes.contains_key(&note.nullifier))
    }

    /// Frees the funds of a plan whose payment did not go out after all
    pub fn release(&mut self, plan: &Plan) {
        for (outpoint, _) in &plan.utxos {
            self.reserved.remove(&Reserved::Utxo(*outpoint));
        }
        for note in &plan.notes {
            self.reserved.remove(&Reserved::Note(note.nullifier));
        }
    }

    /// Works out a payment as [`Self::plan`] does and, where the private funds for it are in more
    /// pieces than one transaction can spend, as several transactions that add up to the amount.
    /// The receiver is paid in as many parts.
    pub fn plan_all(&self, source: Source, destination: Destination, amount: u64, feerate: f64) -> Result<Vec<Plan>, Error> {
        let too_many = match self.plan(source, destination.clone(), amount, feerate) {
            Err(too_many @ Error::TooManyPieces { .. }) => too_many,
            plan => return plan.map(|plan| vec![plan]),
        };
        let notes: Vec<_> = self.spendable_notes().cloned().collect();
        self.in_parts(notes, source, destination, amount, feerate, too_many)
    }

    /// A payment out of these private pieces as several transactions that add up to the amount:
    /// the largest pieces first, a full transaction's worth at a time. `too_many` is what is said
    /// where even the most transactions a payment may be do not carry it.
    fn in_parts(
        &self,
        mut notes: Vec<OwnedNote>,
        source: Source,
        destination: Destination,
        amount: u64,
        feerate: f64,
        too_many: Error,
    ) -> Result<Vec<Plan>, Error> {
        notes.sort_by_key(|note| (std::cmp::Reverse(note.value), note.position));
        let (mut plans, mut remaining) = (vec![], amount);
        for notes in notes.chunks(MAX_SPENDS) {
            if remaining == 0 {
                break;
            }
            if plans.len() == MAX_TRANSACTIONS {
                return Err(too_many);
            }
            // The fewest of these pieces that cover what is left to pay and the fee of spending them.
            // Only the last transaction comes to less than all of them.
            let mut plan = None;
            for count in 1..=notes.len() {
                let destination = destination.clone();
                let mut trial =
                    Plan { source, destination, amount: 1, fee: 0, change: 1, utxos: vec![], notes: notes[..count].to_vec() };
                trial.fee = (self.fee_mass(&trial)? as f64 * feerate).ceil() as u64;
                let total = trial.notes.iter().fold(0u64, |total, note| total.saturating_add(note.value));
                let covers = total >= remaining.saturating_add(trial.fee);
                plan = Some((trial, total));
                if covers {
                    break;
                }
            }
            let Some((mut plan, total)) = plan else { break };
            // A piece too small to pay for its own spending ends the payment's funds
            let Some(carried) = total.checked_sub(plan.fee).filter(|carried| *carried > 0) else { break };
            plan.amount = carried.min(remaining);
            plan.change = carried.saturating_sub(plan.amount);
            remaining = remaining.saturating_sub(plan.amount);
            plans.push(plan);
        }
        if remaining > 0 {
            let fees = plans.iter().fold(0u64, |fees, plan| fees.saturating_add(plan.fee));
            let available = notes.iter().fold(0u64, |total, note| total.saturating_add(note.value));
            return Err(Error::InsufficientFunds {
                needed: format_amount(amount.saturating_add(fees)),
                available: format_amount(available),
            });
        }
        Ok(plans)
    }

    /// Works out a payment as [`Self::plan_all`] does and, where the side picked does not hold it,
    /// what the wallet's other side sends over first: as much as the payment lacks, and a coin more
    /// where it has that. The payment still leaves from the side picked, with what came: in one
    /// transaction, or in several where its private funds are in many pieces. It is worked out
    /// anew once that is spendable.
    pub fn plan_from_both(&self, source: Source, destination: Destination, amount: u64, feerate: f64) -> Result<FromBoth, Error> {
        let short = match self.plan_all(source, destination.clone(), amount, feerate) {
            Err(short @ Error::InsufficientFunds { .. }) => short,
            pays => return Ok(FromBoth { brings: vec![], pays: pays?, fee_then: 0, pays_then: 0 }),
        };
        // The payment as it will be, for the most it can cost. Its fee is asked with change beside
        // it: a payment costs no more without, and `plan` asks a private one's that way even when
        // nothing is left over.
        let mut then = Plan { source, destination: destination.clone(), amount, fee: 0, change: SPARE, utxos: vec![], notes: vec![] };
        // What the payment comes to with its fee, for saying that the two sides together lack it
        let mut needs = amount;
        // The private piece that comes, before it is known how much it is
        let coming = |value| OwnedNote { recipient: vec![], value, rho: [0; 32], rseed: [0; 32], position: u64::MAX, nullifier: [0xff; 32] };
        match source {
            // Everything the public side can spend, and the pieces that come, in one transaction.
            // Private funds in many pieces come over as several, and each is one more to spend:
            // asked again with as many as it turned out to be.
            Source::Public => {
                let script = pay_to_address_script(&self.public_address());
                let path = *self.scripts.get(&script).ok_or(Error::Build("the wallet does not watch its own address".into()))?;
                // What comes is no more than this, and a fee is no lower for a larger piece spent
                let most = amount.saturating_add(SPARE.saturating_mul(2));
                let piece = Utxo { amount: most, script_public_key: script, daa_score: 0, is_coinbase: false, path };
                let own: Vec<_> = self
                    .state
                    .utxos
                    .iter()
                    .filter(|(outpoint, utxo)| self.is_mature(utxo) && !self.is_reserved(Reserved::Utxo(**outpoint)))
                    .map(|(outpoint, utxo)| (*outpoint, utxo.clone()))
                    .collect();
                let have = own.iter().fold(0u64, |total, (_, utxo)| total.saturating_add(utxo.amount));
                let mut pieces = 1u32;
                for _ in 0..4 {
                    then.utxos = own.clone();
                    then.utxos.extend((0..pieces).map(|index| (TransactionOutpoint::new(TransactionId::from_bytes([0xff; 32]), u32::MAX - index), piece.clone())));
                    let fee_then = (self.fee_mass(&then)? as f64 * feerate).ceil() as u64;
                    let needed = amount.checked_add(fee_then).ok_or(Error::TooLarge)?;
                    needs = needed;
                    let Some(lacks) = needed.checked_sub(have).filter(|lacks| *lacks > 0) else { return Err(short) };
                    let mut brings = None;
                    for spare in [SPARE, 0] {
                        match self.plan_all(Source::Private, self.own_destination(Source::Private), lacks.saturating_add(spare), feerate) {
                            Err(Error::InsufficientFunds { .. }) => continue,
                            planned => {
                                brings = Some(planned?);
                                break;
                            }
                        }
                    }
                    let Some(brings) = brings else { break };
                    if brings.len() <= pieces as usize {
                        return Ok(FromBoth { brings, pays: vec![], fee_then, pays_then: 1 });
                    }
                    pieces = u32::try_from(brings.len()).map_err(|_| Error::TooLarge)?;
                }
            }
            // Every private piece and the one that comes: a full transaction's worth at a time, and
            // no transaction costs more than a full one
            Source::Private => {
                let mut notes: Vec<_> = self.spendable_notes().cloned().collect();
                let have = notes.iter().fold(0u64, |total, note| total.saturating_add(note.value));
                let pieces = notes.len().saturating_add(1);
                then.notes = (0..pieces.min(MAX_SPENDS)).map(|_| coming(0)).collect();
                let full = (self.fee_mass(&then)? as f64 * feerate).ceil() as u64;
                let fee_then = full.saturating_mul(pieces.div_ceil(MAX_SPENDS).min(MAX_TRANSACTIONS) as u64);
                let needed = amount.checked_add(fee_then).ok_or(Error::TooLarge)?;
                needs = needed;
                // (It holds it after all, in pieces too small to pay for their own spending)
                let Some(lacks) = needed.checked_sub(have).filter(|lacks| *lacks > 0) else { return Err(short) };
                // How many transactions the payment is once that came
                notes.push(coming(lacks));
                let too_many = Error::TooManyPieces { pieces, most: String::new() };
                let pays_then = self.in_parts(notes, source, destination, amount, feerate, too_many)?.len();
                for spare in [SPARE, 0] {
                    match self.plan_all(Source::Public, self.own_destination(Source::Public), lacks.saturating_add(spare), feerate) {
                        Err(Error::InsufficientFunds { .. }) => continue,
                        brings => return Ok(FromBoth { brings: brings?, pays: vec![], fee_then, pays_then }),
                    }
                }
            }
        }
        // Not in the two together
        let balance = self.balance();
        let available = balance.public_spendable.saturating_add(balance.private_spendable);
        Err(Error::InsufficientFunds { needed: format_amount(needs), available: format_amount(available) })
    }

    /// Builds the plan's transaction and hands it to the node. The funds it uses are set aside until
    /// the payment shows up on the chain.
    pub async fn send(&mut self, rpc: &impl RpcApi, plan: &Plan) -> Result<TransactionId, Error> {
        let transaction = self.build(plan)?;
        let id = rpc.submit_transaction((&transaction).into(), false).await?;
        self.reserve(plan);
        Ok(id)
    }
}

/// A payment built up to the slow part (see [`Wallet::prepare`]). Sealing it takes no wallet, so a
/// wallet can go on following the chain, and showing its balances, while a proof is made.
pub struct Unsealed {
    pub(crate) transaction: Transaction,
    /// The private side of a payment of coins, and the key that authorizes spending the wallet's notes
    pub(crate) bundle: Option<(UnauthorizedBundle<i64>, Vec<SpendAuthorizingKey>)>,
    /// The private side of a payment of a token: a bundle, with that key, for each pool it moves
    /// One of them may come proven already: see [`crate::token_send::ProvenCoins`].
    pub(crate) pools: Vec<(Hash, BundleToSeal, Vec<SpendAuthorizingKey>)>,
    /// The entries of everything it spends in public and, for each input, the secret keys that sign
    /// for it. An input that spends a token has none: its script is written already, and the coins
    /// spent beside it sign for the whole transaction.
    pub(crate) signing: Option<(Vec<Option<InputKeys>>, Vec<UtxoEntry>)>,
}

/// What signs for one piece of public funds
pub(crate) struct InputKeys {
    schnorr: Zeroizing<[u8; 32]>,
    /// For funds at a quantum-safe address: which second signature it asks for, the seed of
    /// that key, and the address's script
    quantum_safe: Option<(Scheme, Zeroizing<Vec<u8>>, Vec<u8>)>,
}

impl Unsealed {
    /// Whether it has a private side: sealing it then takes the proving key
    pub fn has_private_side(&self) -> bool {
        self.bundle.is_some() || !self.pools.is_empty()
    }

    /// Proves and signs. `threads` is how many processor cores the proof may use, for a wallet that
    /// works in the background; `None` uses all of them, which takes about a third of a second for
    /// every piece of private funds spent.
    pub fn seal(self, threads: Option<usize>) -> Result<Transaction, Error> {
        let private = self.has_private_side();
        let Self { mut transaction, bundle, pools, signing } = self;
        if private {
            let prove = || match bundle {
                Some((bundle, spend_keys)) => {
                    seal_transaction(&mut transaction, bundle, crate::proving_key(), &spend_keys).map_err(build_error)
                }
                None => {
                    let (keys, bundles): (Vec<_>, Vec<_>) =
                        pools.into_iter().map(|(pool, bundle, keys)| (keys, (pool, bundle))).unzip();
                    let bundles = bundles
                        .into_iter()
                        .zip(&keys)
                        .map(|((pool, bundle), keys)| PoolBundleToSeal { pool, bundle, spend_keys: keys })
                        .collect();
                    seal_pools_transaction(&mut transaction, bundles, crate::proving_key()).map_err(build_error)
                }
            };
            match threads {
                Some(threads) => {
                    rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).build().map_err(build_error)?.install(prove)?
                }
                None => prove()?,
            }
        }
        // Transparent signatures cover the sealed payload, so they come last
        if let Some((keys, entries)) = signing {
            let mut signable = MutableTransaction::with_entries(transaction, entries);
            let reused_values = SigHashReusedValuesUnsync::new();
            for (index, keys) in keys.iter().enumerate() {
                let Some(keys) = keys else { continue };
                let hash = calc_schnorr_signature_hash(&signable.as_verifiable(), index, SIG_HASH_ALL, &reused_values);
                // One push of the Schnorr signature and its hash type
                let schnorr = sign_input(&signable.as_verifiable(), index, &keys.schnorr, SIG_HASH_ALL);
                let signature_script = match &keys.quantum_safe {
                    None => schnorr,
                    // The second signature is over the same hash
                    Some((scheme, seed, script)) => {
                        let mut second = scheme.sign(seed, &hash.as_bytes());
                        let entry = signable.entries[index].as_ref().ok_or(Error::Build("funds without their record".into()))?;
                        check_signature(entry, hash, *scheme, script, &second)?;
                        second.push(SIG_HASH_ALL.to_u8());
                        quantum_safe_signature_script(script, &schnorr[1..], &second).map_err(build_error)?
                    }
                };
                signable.tx.inputs[index].signature_script = signature_script;
            }
            transaction = signable.tx;
        }
        Ok(transaction)
    }
}

/// Checks the quantum-safe signature just made for one piece of public funds, before the
/// transaction leaves the wallet, against the key the chain has for those funds: the one in the
/// script the address is the hash of. A signature that came out damaged (a bit flipped in memory
/// while it was made) fails here. That matters for a signature made without a random number, as
/// both quantum-safe ones are: a damaged one, seen beside a good one of the same key, tells a
/// forger more than either alone.
///
/// The Schnorr signature is not checked here. It is made with fresh random bytes every time, so a
/// damaged one gives nothing away, and a node refuses it. Checking it would also put the tables
/// Schnorr verification needs, 1 MB, into the wallet a browser downloads.
fn check_signature(entry: &UtxoEntry, hash: Hash, scheme: Scheme, script: &[u8], signature: &[u8]) -> Result<(), Error> {
    let good = pay_to_script_hash_script(script) == entry.script_public_key
        && second_key(scheme, script).is_some_and(|key| matches!(scheme.verify(key, signature, &hash.as_bytes()), Ok(true)));
    if good { Ok(()) } else { Err(Error::Build("a signature of this payment did not pass its own check".into())) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::State;
    use kaspa_consensus_core::network::NetworkType;
    use kaspa_txscript::quantum::quantum_safe_script;

    const PHRASE: &str = "legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth useful legal winner thank year wave sausage worth title";

    #[test]
    fn a_payment_that_stopped_part_of_the_way_says_how_much_went_and_how_much_did_not() {
        const COIN: u64 = kaspa_consensus_core::constants::SOMPI_PER_KASPA;
        assert_eq!(
            sent_in_part(false, 30 * COIN, 100 * COIN, "the node did not take it."),
            "30 DAH of 100 DAH was sent. 70 DAH was not sent: The node did not take it."
        );
        assert_eq!(sent_in_part(true, COIN / 2, COIN, NO_ANSWER), format!("0.5 DAH of 1 DAH was moved. 0.5 DAH was not moved: {NO_ANSWER}"));
        assert_eq!(only_brought(FEE_WENT_UP), format!("Nothing left your wallet. Coins only moved between your own balances. {FEE_WENT_UP}"));
    }

    /// A wallet holding `count` pieces of private funds worth 100 each, all of them anchored
    fn wallet_with_pieces(count: u64) -> Wallet {
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        for position in 0..count {
            let mut leaf = [0; 32];
            leaf[..8].copy_from_slice(&position.to_le_bytes());
            assert_eq!(wallet.state.tree.append(&leaf, true), Some(position));
            let mut nullifier = [1; 32];
            nullifier[..8].copy_from_slice(&position.to_le_bytes());
            let note = OwnedNote { recipient: vec![], value: 100, rho: [0; 32], rseed: [0; 32], position, nullifier };
            wallet.state.notes.insert(nullifier, note);
        }
        wallet.state.tree.set_anchor();
        wallet
    }

    /// One more piece of private funds, anchored
    fn add_piece(wallet: &mut Wallet, value: u64) {
        let mut leaf = [0; 32];
        leaf[..8].copy_from_slice(&(wallet.state.notes.len() as u64).wrapping_add(1_000).to_le_bytes());
        leaf[8] = 1;
        let position = wallet.state.tree.append(&leaf, true).unwrap();
        let mut nullifier = [2; 32];
        nullifier[..8].copy_from_slice(&position.to_le_bytes());
        wallet.state.notes.insert(nullifier, OwnedNote { recipient: vec![], value, rho: [0; 32], rseed: [0; 32], position, nullifier });
        wallet.state.tree.set_anchor();
    }

    /// One more piece of public funds, at the wallet's address or at the one its change goes to
    fn add_coin(wallet: &mut Wallet, amount: u64, change: bool, word: u64) {
        let address = if change { wallet.change_address() } else { wallet.public_address() };
        let script_public_key = pay_to_address_script(&address);
        let path = wallet.scripts[&script_public_key];
        let utxo = Utxo { amount, script_public_key, daa_score: 0, is_coinbase: false, path };
        wallet.state.utxos.insert(TransactionOutpoint::new(Hash::from_u64_word(word), 0), utxo);
    }

    /// A payment for more than the side picked holds is paid all the same: the wallet's other side
    /// sends the rest over first, and the payment then leaves from the side picked as one
    /// transaction. Whichever side is picked, wherever it goes, with a coin to spare or with none.
    #[test]
    fn what_the_side_picked_lacks_is_brought_over_from_the_other() {
        const COIN: u64 = 100_000_000;
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        // 150 coins private in three pieces, 70 public in two
        for value in [100 * COIN, 30 * COIN, 20 * COIN] {
            add_piece(&mut wallet, value);
        }
        add_coin(&mut wallet, 50 * COIN, false, 1);
        add_coin(&mut wallet, 20 * COIN, true, 2);
        let balance = wallet.balance();
        assert_eq!((balance.public_spendable, balance.private_spendable), (70 * COIN, 150 * COIN));
        let elsewhere = Wallet::new(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art",
            NetworkType::Simnet,
            State::default(),
        )
        .unwrap();
        let destinations = [Destination::Public(elsewhere.public_address()), Destination::Private(elsewhere.keys.private_address().into())];

        for (source, other, held) in [(Source::Private, Source::Public, 150 * COIN), (Source::Public, Source::Private, 70 * COIN)] {
            for destination in &destinations {
                // What the side picked holds, it pays alone
                let alone = wallet.plan_from_both(source, destination.clone(), 40 * COIN, 1.0).unwrap();
                assert!(alone.brings.is_empty() && alone.fee_then == 0);
                assert_eq!((alone.pays.len(), alone.transactions(), alone.fee()), (1, 1, alone.pays[0].fee));

                // More than it holds: with a coin to spare, and nearly all the wallet has
                for (amount, spare) in [(200 * COIN, SPARE), (220 * COIN - COIN / 100, 0)] {
                    let both = wallet
                        .plan_from_both(source, destination.clone(), amount, 1.0)
                        .unwrap_or_else(|err| panic!("{amount} from {source:?}: {err}"));
                    assert!(both.pays.is_empty() && both.fee_then > 0);
                    assert_eq!((both.brings.len(), both.transactions()), (1, 2));
                    let bring = &both.brings[0];
                    assert_eq!(bring.source, other);
                    assert!(match (&bring.destination, source) {
                        (Destination::Private(to), Source::Private) => to.address == wallet.keys.private_address(),
                        (Destination::Public(address), Source::Public) => *address == wallet.public_address(),
                        _ => false,
                    });
                    assert_eq!(bring.amount, amount + both.fee_then - held + spare, "what it lacks, and the spare coin");
                    assert_eq!(both.fee(), bring.fee + both.fee_then);

                    // Once that came, the payment leaves from the side picked, for no more than was said
                    let mut after = Wallet::new(PHRASE, NetworkType::Simnet, wallet.state.clone()).unwrap();
                    match source {
                        Source::Private => {
                            after.state.utxos.clear();
                            add_piece(&mut after, bring.amount);
                        }
                        Source::Public => {
                            after.state.notes.clear();
                            add_coin(&mut after, bring.amount, false, 3);
                        }
                    }
                    let pays = after.plan_all(source, destination.clone(), amount, 1.0).unwrap_or_else(|err| panic!("then: {err}"));
                    assert_eq!(pays.len(), 1);
                    assert_eq!((pays[0].source, pays[0].amount), (source, amount));
                    assert!(pays[0].fee <= both.fee_then, "{} against {}", pays[0].fee, both.fee_then);
                }

                // More than the two hold says what they hold together
                let short = wallet.plan_from_both(source, destination.clone(), 220 * COIN, 1.0).unwrap_err();
                assert!(matches!(&short, Error::InsufficientFunds { available, .. } if available == "220"), "{short}");
            }
        }
    }

    /// Private funds in more pieces than one transaction spends: what the public side sends over
    /// makes one more, and the payment then leaves as the several transactions that were said,
    /// for no more than was said
    #[test]
    fn a_private_payment_in_many_pieces_takes_what_it_lacks_from_public() {
        const COIN: u64 = 100_000_000;
        let mut wallet = Wallet::new(PHRASE, NetworkType::Simnet, State::default()).unwrap();
        // 150 coins private in thirty pieces, 70 public in two
        for _ in 0..30 {
            add_piece(&mut wallet, 5 * COIN);
        }
        add_coin(&mut wallet, 50 * COIN, false, 1);
        add_coin(&mut wallet, 20 * COIN, true, 2);
        let balance = wallet.balance();
        assert_eq!((balance.public_spendable, balance.private_spendable), (70 * COIN, 150 * COIN));
        let elsewhere = Wallet::new(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art",
            NetworkType::Simnet,
            State::default(),
        )
        .unwrap();
        for destination in [Destination::Public(elsewhere.public_address()), Destination::Private(elsewhere.keys.private_address().into())] {
            // What the private side holds, it pays alone, in parts
            let alone = wallet.plan_from_both(Source::Private, destination.clone(), 140 * COIN, 1.0).unwrap();
            assert!(alone.brings.is_empty() && alone.pays.len() > 1);

            for (amount, spare) in [(151 * COIN, SPARE), (200 * COIN, SPARE), (220 * COIN - COIN / 20, 0)] {
                let both = wallet.plan_from_both(Source::Private, destination.clone(), amount, 1.0).unwrap_or_else(|err| panic!("{amount}: {err}"));
                assert_eq!(both.brings.len(), 1);
                let bring = &both.brings[0];
                assert_eq!(bring.source, Source::Public);
                assert_eq!(bring.amount, amount + both.fee_then - 150 * COIN + spare, "what it lacks, and the spare coin");
                assert!(both.pays_then > 1 && both.transactions() == 1 + both.pays_then, "{both:?}");

                let mut after = Wallet::new(PHRASE, NetworkType::Simnet, wallet.state.clone()).unwrap();
                after.state.utxos.clear();
                add_piece(&mut after, bring.amount);
                let pays = after.plan_all(Source::Private, destination.clone(), amount, 1.0).unwrap_or_else(|err| panic!("then, {amount}: {err}"));
                assert_eq!(pays.len(), both.pays_then, "as many transactions as were said, for {amount}");
                assert_eq!(pays.iter().map(|plan| plan.amount).sum::<u64>(), amount);
                let fees = pays.iter().map(|plan| plan.fee).sum::<u64>();
                assert!(fees <= both.fee_then, "{fees} against {}", both.fee_then);
                // The fee the form showed holds for all of it once the payment is worked out again
                assert!(both.fee_with(&pays) <= both.fee(), "{} against {}", both.fee_with(&pays), both.fee());
                // and a payment worked out at a fee that went up meanwhile is over it, and is not sent
                // (where what came does not cover the higher fee, the wallet refuses it by itself)
                match after.plan_all(Source::Private, destination.clone(), amount, 3.0) {
                    Ok(dearer) => assert!(both.fee_with(&dearer) > both.fee(), "{} against {}", both.fee_with(&dearer), both.fee()),
                    Err(Error::InsufficientFunds { .. }) => {}
                    Err(err) => panic!("dearer, {amount}: {err}"),
                }
            }

            let short = wallet.plan_from_both(Source::Private, destination.clone(), 220 * COIN, 1.0).unwrap_err();
            assert!(matches!(&short, Error::InsufficientFunds { available, .. } if available == "220"), "{short}");

            // The public way: the private pieces come over as several payments, each one more piece
            // for the payment to spend, and its fee was said with all of them
            for (amount, spare) in [(100 * COIN, SPARE), (200 * COIN, SPARE), (220 * COIN - COIN / 20, 0)] {
                let both = wallet.plan_from_both(Source::Public, destination.clone(), amount, 1.0).unwrap_or_else(|err| panic!("{amount} publicly: {err}"));
                assert_eq!((both.pays_then, both.transactions()), (1, both.brings.len() + 1));
                assert!(both.brings.iter().all(|bring| bring.source == Source::Private));
                let brought = both.brings.iter().map(|bring| bring.amount).sum::<u64>();
                assert_eq!(brought, amount + both.fee_then - 70 * COIN + spare, "what it lacks, and the spare coin");
                assert_eq!(both.brings.len() > 1, amount > 100 * COIN, "{} payments bring {brought}", both.brings.len());

                let mut after = Wallet::new(PHRASE, NetworkType::Simnet, wallet.state.clone()).unwrap();
                after.state.notes.clear();
                for (word, bring) in (3..).zip(&both.brings) {
                    add_coin(&mut after, bring.amount, false, word);
                }
                let pays = after.plan_all(Source::Public, destination.clone(), amount, 1.0).unwrap_or_else(|err| panic!("then, {amount} publicly: {err}"));
                assert_eq!((pays.len(), pays[0].amount), (1, amount));
                assert!(pays[0].fee <= both.fee_then, "{} against {}", pays[0].fee, both.fee_then);
            }
        }
    }

    #[test]
    fn a_damaged_signature_does_not_leave_the_wallet() {
        const SCHNORR: [u8; 32] = [9; 32];
        let keypair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &SCHNORR).unwrap();
        let schnorr_key = keypair.x_only_public_key().0.serialize();
        let flipped = |bytes: &[u8], at: usize| {
            let mut bytes = bytes.to_vec();
            bytes[at] ^= 0b100;
            bytes
        };

        for scheme in Scheme::ALL {
            // Funds at a quantum-safe address, a transaction that spends them, and the hash to sign
            let seed = vec![7; scheme.seed_len()];
            let script = quantum_safe_script(scheme, &schnorr_key, &scheme.public_key(&seed)).unwrap();
            let entry = UtxoEntry::new(1000, pay_to_script_hash_script(&script), 0, false, None);
            let outpoint = TransactionOutpoint::new(TransactionId::from_bytes([3; 32]), 0);
            let input = TransactionInput::new(outpoint, vec![], 0, scheme.sig_ops());
            let output = TransactionOutput::new(900, entry.script_public_key.clone());
            let transaction = Transaction::new(0, vec![input], vec![output], 0, SUBNETWORK_ID_NATIVE, 0, vec![]);
            let populated = PopulatedTransaction::new(&transaction, vec![entry.clone()]);
            let hash = calc_schnorr_signature_hash(&populated, 0, SIG_HASH_ALL, &SigHashReusedValuesUnsync::new());

            let signature = scheme.sign(&seed, &hash.as_bytes());
            let check = |entry: &UtxoEntry, script: &[u8], signature: &[u8]| check_signature(entry, hash, scheme, script, signature);
            assert!(check(&entry, &script, &signature).is_ok());

            // One bit changed anywhere in the signature or in the script
            for at in (0..signature.len()).step_by(signature.len() / 150) {
                assert!(matches!(check(&entry, &script, &flipped(&signature, at)), Err(Error::Build(_))), "{scheme:?} {at}");
            }
            for at in (0..script.len()).step_by(script.len().div_ceil(70)) {
                assert!(matches!(check(&entry, &flipped(&script, at), &signature), Err(Error::Build(_))), "{scheme:?} {at}");
            }
            // A signature of another key, one of another kind, and a good one held against other funds
            let of_another_key = scheme.sign(&vec![8; scheme.seed_len()], &hash.as_bytes());
            assert!(check(&entry, &script, &of_another_key).is_err());
            assert!(check(&entry, &script, &[]).is_err());
            let elsewhere = UtxoEntry::new(1000, pay_to_script_hash_script(&[1, 2, 3]), 0, false, None);
            assert!(check(&elsewhere, &script, &signature).is_err());
            assert!(check_signature(&entry, hash, scheme, &[], &signature).is_err());

            // Signed the way every payment is, the transaction passes on its way out and carries both
            let keys = InputKeys { schnorr: Zeroizing::new(SCHNORR), quantum_safe: Some((scheme, Zeroizing::new(seed), script)) };
            let unsealed = Unsealed { transaction, bundle: None, pools: vec![], signing: Some((vec![Some(keys)], vec![entry])) };
            let signed = unsealed.seal(None).expect("both signatures are good");
            assert_eq!(signed.inputs[0].signature_script.len(), quantum_safe_signature_script_len(scheme));
        }
    }

    #[test]
    fn a_payment_out_of_many_pieces_is_split_over_transactions() {
        let wallet = wallet_with_pieces(30);
        let to = || Destination::Private(wallet.keys.private_address().into());
        // Eleven pieces fit in one transaction
        let plans = wallet.plan_all(Source::Private, to(), 1100, 0.0).unwrap();
        assert_eq!(plans.len(), 1);
        // Twenty need two: a full one, and one for the rest with its change
        let plans = wallet.plan_all(Source::Private, to(), 1950, 0.0).unwrap();
        let parts: Vec<_> = plans.iter().map(|plan| (plan.notes.len(), plan.amount, plan.change)).collect();
        assert_eq!(parts, [(11, 1100, 0), (9, 850, 50)]);
        // No piece is used twice
        let used: std::collections::HashSet<_> = plans.iter().flat_map(|plan| &plan.notes).map(|note| note.nullifier).collect();
        assert_eq!(used.len(), 20);
        // Every transaction pays its own fee out of its own pieces
        let plans = wallet.plan_all(Source::Private, to(), 1950, 0.0001).unwrap();
        assert!(plans.iter().all(|plan| plan.fee > 0 && plan.amount + plan.fee + plan.change == 100 * plan.notes.len() as u64));
        assert_eq!(plans.iter().map(|plan| plan.amount).sum::<u64>(), 1950);
        // More than the wallet has
        assert!(matches!(wallet.plan_all(Source::Private, to(), 3001, 0.0), Err(Error::InsufficientFunds { .. })));

        // Past fifty transactions the wallet asks for the pieces to be combined first
        let wallet = wallet_with_pieces(600);
        assert_eq!(wallet.plan_all(Source::Private, to(), 100 * 550, 0.0).unwrap().len(), MAX_TRANSACTIONS);
        assert!(matches!(wallet.plan_all(Source::Private, to(), 100 * 551, 0.0), Err(Error::TooManyPieces { pieces: 600, .. })));

        // Combining takes the smallest eleven, and has landed once they are gone from the wallet
        let mut wallet = wallet_with_pieces(30);
        let combine = wallet.plan_combine(0.0).unwrap();
        assert_eq!((combine.notes.len(), combine.amount, combine.change), (MAX_SPENDS, 1100, 0));
        assert!(!wallet.has_landed(&combine));
        wallet.reserve(&combine);
        assert_eq!(wallet.private_pieces(), 19);
        wallet.release(&combine);
        assert_eq!(wallet.private_pieces(), 30);
        for note in &combine.notes {
            wallet.state.notes.remove(&note.nullifier);
        }
        assert!(wallet.has_landed(&combine));
    }

    /// `MAX_SPENDS` is what the network's limits come to, on every network
    #[test]
    fn one_transaction_spends_as_many_pieces_as_a_block_has_room_for() {
        for network in [NetworkType::Mainnet, NetworkType::Testnet, NetworkType::Simnet, NetworkType::Devnet] {
            let wallet = Wallet::new(PHRASE, network, State::default()).unwrap();
            let note = OwnedNote { recipient: vec![], value: 5, rho: [0; 32], rseed: [0; 32], position: 0, nullifier: [0; 32] };
            let plan = |pieces: usize, destination: Destination| Plan {
                source: Source::Private,
                destination,
                amount: 1,
                fee: 0,
                change: 1,
                utxos: vec![],
                notes: vec![note.clone(); pieces],
            };
            // The heaviest payment of its kind: to a public address, with private change
            let to_public = || wallet.own_destination(Source::Private);
            let to_private = || Destination::Private(wallet.keys.private_address().into());
            assert!(wallet.fee_mass(&plan(MAX_SPENDS, to_public())).is_ok());
            assert!(wallet.fee_mass(&plan(MAX_SPENDS, to_private())).is_ok());
            assert!(matches!(wallet.fee_mass(&plan(MAX_SPENDS + 1, to_private())), Err(Error::TooLarge)));
        }
    }
}
