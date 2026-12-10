//! What a program that holds Dahba for others needs and no wallet app gives it: public addresses
//! by number, one for each customer, and signed payments out of the coins at them.
//!
//! A public address of Dahba is the hash of a script that asks for two signatures, a Schnorr one
//! and a hash-based one (SLH-DSA), so that a quantum computer that breaks the first still cannot
//! spend. Kaspa's tools make neither the address nor the second signature. This does, from a seed
//! phrase, the way every Dahba wallet does: address `n` here is the address a wallet app of the
//! same phrase shows as its `n`th.
//!
//! Nothing here asks a node anything. Which coins an address holds is the node's to say
//! (`getUtxosByAddresses`, on a node started with `--utxoindex`); the program that calls this
//! hands them in, with the number of the address each is at, and gets back transactions that
//! are signed and ready for the node's `submitTransaction`. So the phrase can live on a machine
//! that has no network at all.

use dahba_wallet::{Destination, KeyPath, Source, State, Utxo, Wallet};
use kaspa_addresses::{Address, Prefix, Version};
use kaspa_consensus_core::{
    network::NetworkType,
    tx::{ScriptPublicKey, Transaction, TransactionOutpoint},
};
use kaspa_hashes::Hash;
use kaspa_txscript::pay_to_address_script;
use rayon::prelude::*;
use std::ops::Range;

/// Which of the phrase's public addresses
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum At {
    /// One handed out by its number
    Number(u32),
    /// The one address the change of every payment comes back to
    Change,
}

impl At {
    fn path(self) -> KeyPath {
        match self {
            At::Number(index) => KeyPath { change: false, index },
            At::Change => KeyPath { change: true, index: 0 },
        }
    }
}

/// A coin at one of the phrase's public addresses, as the node lists it
#[derive(Clone, Debug)]
pub struct Coin {
    pub transaction_id: Hash,
    pub index: u32,
    /// In the smallest unit: a coin is 100,000,000 of them
    pub amount: u64,
    /// The address it is at
    pub at: At,
}

/// A transaction that pays, signed: ready for a node
#[derive(Clone, Debug)]
pub struct Signed {
    pub transaction: Transaction,
    pub fee: u64,
    /// What comes back, as a new coin at the phrase's change address
    pub change: u64,
}

impl Signed {
    /// The coins it spends: not to be handed in again before it is in the chain or given up
    pub fn spends(&self) -> Vec<TransactionOutpoint> {
        self.transaction.inputs.iter().map(|input| input.previous_outpoint).collect()
    }
}

/// What kind of address a text is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressKind {
    /// Starts with `q`: coins at it are seen by everyone
    Public,
    /// Starts with `z`: what is paid to it is seen by its owner alone
    Private,
}

/// Whether a text is an address of this network, and of which kind. For the box a customer
/// types a withdrawal address into.
pub fn check_address(text: &str, network: NetworkType) -> Result<AddressKind, String> {
    let address = Address::try_from(text.trim()).map_err(|_| "That is not a Dahba address.".to_owned())?;
    if address.prefix != Prefix::from(network) {
        return Err("That address is of another network.".to_owned());
    }
    Ok(if address.version == Version::Shielded { AddressKind::Private } else { AddressKind::Public })
}

/// The keys of one seed phrase, and nothing read from any chain
pub struct Signer {
    wallet: Wallet,
}

impl Signer {
    pub fn open(phrase: &str, network: NetworkType) -> Result<Self, String> {
        // Tokens are no part of this: coins in, coins out
        let wallet = Wallet::new_without_tokens(phrase, network, State::default()).map_err(|why| why.to_string())?;
        Ok(Self { wallet })
    }

    /// The phrase's public address of that number. Making one takes some milliseconds: its
    /// hash-based key is made from the phrase each time this program starts.
    pub fn address(&self, index: u32) -> Address {
        self.wallet.public_address_at(index)
    }

    /// The addresses of those numbers, in their order, made on every core of the machine
    pub fn addresses(&self, numbers: Range<u32>) -> Vec<Address> {
        numbers.into_par_iter().map(|index| self.address(index)).collect()
    }

    /// The address the change of every payment comes back to: one for the whole phrase, and
    /// not one of the numbered ones. The node is asked for its coins like for any other.
    pub fn change_address(&self) -> Address {
        self.wallet.change_address()
    }

    fn address_at(&self, at: At) -> Address {
        match at {
            At::Number(index) => self.address(index),
            At::Change => self.change_address(),
        }
    }

    /// The script every coin at an address carries
    pub fn script(&self, at: At) -> ScriptPublicKey {
        pay_to_address_script(&self.address_at(at))
    }

    /// Pays `amount` to an address out of `coins`; what is left comes back to the change
    /// address. `feerate` is in the smallest unit for each gram of the transaction's mass, as
    /// the node's `getFeeEstimate` gives it. The largest coins are spent first.
    ///
    /// One transaction, or several where the coins are too many for one: each is whole by
    /// itself, and all of them together pay the amount. A payment to a private address takes
    /// a proof, which is a second or two of work.
    ///
    /// Nothing is remembered between two calls: a coin spent by a transaction that was handed
    /// to a node must not be handed in again, and the change is a new coin the node lists once
    /// the transaction is in a block.
    pub fn pay(&mut self, coins: &[Coin], to: &str, amount: u64, feerate: f64) -> Result<Vec<Signed>, String> {
        if !(feerate.is_finite() && feerate > 0.0) {
            return Err("The fee rate must be more than zero.".to_owned());
        }
        let destination = self.wallet.parse_destination(to).map_err(|why| why.to_string())?;
        self.wallet.state.utxos.clear();
        for coin in coins {
            let utxo =
                Utxo { amount: coin.amount, script_public_key: self.script(coin.at), daa_score: 0, is_coinbase: false, path: coin.at.path() };
            if self.wallet.state.utxos.insert(TransactionOutpoint::new(coin.transaction_id, coin.index), utxo).is_some() {
                return Err(format!("The coin {}:{} is listed twice.", coin.transaction_id, coin.index));
            }
        }
        let plans = self.wallet.plan_all(Source::Public, destination, amount, feerate).map_err(|why| why.to_string())?;
        let mut signed = Vec::with_capacity(plans.len());
        for plan in plans {
            debug_assert!(matches!(plan.destination, Destination::Public(_) | Destination::Private(_)));
            let transaction = self.wallet.build(&plan).map_err(|why| why.to_string())?;
            signed.push(Signed { transaction, fee: plan.fee, change: plan.change });
        }
        Ok(signed)
    }
}
