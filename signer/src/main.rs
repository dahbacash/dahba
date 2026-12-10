//! `dahba-signer`: public addresses by number and signed payments from them (see the library).
//! Everything it says is JSON on standard output; what went wrong is one line on standard
//! error, and the program ends with 1.
//!
//! Without a node, on any machine:
//!
//!   dahba-signer new-phrase <file>         writes a new seed phrase of 24 words to a new file its
//!                                          owner alone reads, and prints address 0
//!   dahba-signer addresses <first> <count> the phrase's public addresses of those numbers, and
//!                                          the one address its change comes back to
//!   dahba-signer check <address>           whether a text is an address of the network, and its kind
//!   dahba-signer sign                      reads a request on standard input:
//!       {"coins":[{"transaction_id":"…","index":0,"amount":"150000000","address_index":7}],
//!        "to":"dahba1q…","amount":"100000000","fee_rate":1}
//!     (a coin at the change address has "address_index":"change")
//!     and prints the signed transactions, each as the node's `submitTransaction` takes it:
//!       {"transactions":[{"id":"…","fee":"…","change":"…","spends":[{"transaction_id":"…","index":0}],
//!                         "transaction":{…}}]}
//!
//! With a node (its wallet port, `ws://host:port`, started with `--utxoindex`):
//!
//!   dahba-signer coins <node> <file>            the coins at the addresses in a file `addresses`
//!                                               wrote, as `sign` takes them, how deep each is,
//!                                               and the fee rate now. It needs no phrase.
//!   dahba-signer submit <node>                  hands the transactions `sign` printed (standard
//!                                               input) to the node, in their order
//!
//! Amounts are in the smallest unit, written as text: one coin is 100000000.
//!
//! Set by the environment:
//!   DAHBA_NETWORK       mainnet or testnet                                   mainnet
//!   DAHBA_PHRASE_FILE   the file that holds the seed phrase (for `addresses` and `sign`)

use dahba_signer::{AddressKind, At, Coin, Signer, check_address};
use dahba_wallet::new_phrase;
use kaspa_addresses::Address;
use kaspa_consensus_core::{
    network::{NetworkId, NetworkType},
    tx::Transaction,
};
use kaspa_hashes::Hash;
use kaspa_rpc_core::{RpcTransaction, api::rpc::RpcApi};
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    env, fs,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    process::exit,
    str::FromStr,
    time::Duration,
};

/// How many addresses one `addresses` makes at the most
const MOST_ADDRESSES: u32 = 100_000;
/// How many addresses the node is asked about in one question
const ASKED_AT_ONCE: usize = 1_000;
/// How long a node is given to answer
const NODE_ANSWERS_WITHIN: Duration = Duration::from_secs(30);

fn stop(why: &str) -> ! {
    eprintln!("{why}");
    exit(1)
}

fn network() -> (NetworkType, NetworkId) {
    match env::var("DAHBA_NETWORK").unwrap_or_else(|_| "mainnet".into()).to_lowercase().as_str() {
        "mainnet" => (NetworkType::Mainnet, NetworkId::new(NetworkType::Mainnet)),
        "testnet" => (NetworkType::Testnet, NetworkId::with_suffix(NetworkType::Testnet, 10)),
        // A network of one machine, for trying it
        "devnet" => (NetworkType::Devnet, NetworkId::new(NetworkType::Devnet)),
        "simnet" => (NetworkType::Simnet, NetworkId::new(NetworkType::Simnet)),
        _ => stop("DAHBA_NETWORK is mainnet or testnet."),
    }
}

fn signer() -> Signer {
    let file = env::var("DAHBA_PHRASE_FILE").unwrap_or_else(|_| stop("DAHBA_PHRASE_FILE must name the file that holds the seed phrase."));
    let phrase = fs::read_to_string(&file).unwrap_or_else(|why| stop(&format!("the phrase file could not be read: {why}")));
    Signer::open(phrase.trim(), network().0).unwrap_or_else(|why| stop(&why))
}

fn number(text: Option<&String>, what: &str) -> u32 {
    text.and_then(|text| text.parse().ok()).unwrap_or_else(|| stop(&format!("{what} must be a whole number.")))
}

/// The numbers `first..first + count`, no more of them than one answer lists
fn range(first: Option<&String>, count: Option<&String>) -> std::ops::Range<u32> {
    let (first, count) = (number(first, "<first>"), number(count, "<count>"));
    if count == 0 || count > MOST_ADDRESSES {
        stop(&format!("<count> is 1 to {MOST_ADDRESSES}."));
    }
    first..first.checked_add(count).unwrap_or_else(|| stop("<first> + <count> is past the last address."))
}

fn standard_input() -> String {
    let mut text = String::new();
    if std::io::stdin().read_to_string(&mut text).is_err() {
        stop("standard input could not be read.");
    }
    text
}

fn print(value: &Value) {
    println!("{}", serde_json::to_string_pretty(value).expect("a JSON value is written as text"));
}

/// An amount in the smallest unit, as text or as a number
fn amount(value: &Value, what: &str) -> u64 {
    let amount = match value {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    };
    amount.unwrap_or_else(|| stop(&format!("{what} must be an amount in the smallest unit, as text.")))
}

#[derive(Deserialize)]
struct CoinAsked {
    transaction_id: String,
    index: u32,
    amount: Value,
    address_index: Value,
}

/// The number of an address, or the word for the change address
const CHANGE: &str = "change";

fn at(value: &Value) -> At {
    match value {
        Value::Number(number) => number.as_u64().and_then(|index| u32::try_from(index).ok()).map(At::Number),
        Value::String(word) if word == CHANGE => Some(At::Change),
        _ => None,
    }
    .unwrap_or_else(|| stop("a coin's address_index is the number of its address, or \"change\"."))
}

fn written(at: At) -> Value {
    match at {
        At::Number(index) => json!(index),
        At::Change => json!(CHANGE),
    }
}

#[derive(Deserialize)]
struct SignAsked {
    coins: Vec<CoinAsked>,
    to: String,
    amount: Value,
    fee_rate: f64,
}

fn sign() {
    let asked: SignAsked = serde_json::from_str(&standard_input()).unwrap_or_else(|why| stop(&format!("the request is not understood: {why}")));
    let coins: Vec<Coin> = asked
        .coins
        .iter()
        .map(|coin| Coin {
            transaction_id: Hash::from_str(&coin.transaction_id).unwrap_or_else(|_| stop(&format!("{} is no transaction id.", coin.transaction_id))),
            index: coin.index,
            amount: amount(&coin.amount, "a coin's amount"),
            at: at(&coin.address_index),
        })
        .collect();
    let signed = signer().pay(&coins, &asked.to, amount(&asked.amount, "amount"), asked.fee_rate).unwrap_or_else(|why| stop(&why));
    let transactions: Vec<Value> = signed
        .iter()
        .map(|signed| {
            let spends: Vec<Value> =
                signed.spends().iter().map(|spent| json!({"transaction_id": spent.transaction_id.to_string(), "index": spent.index})).collect();
            json!({
                "id": signed.transaction.id().to_string(),
                "fee": signed.fee.to_string(),
                "change": signed.change.to_string(),
                "spends": spends,
                "transaction": RpcTransaction::from(&signed.transaction),
            })
        })
        .collect();
    print(&json!({ "transactions": transactions }));
}

async fn node(address: Option<&String>) -> KaspaRpcClient {
    let address = address.unwrap_or_else(|| stop("name the node's wallet port: ws://host:port"));
    let rpc = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(address.as_str()), None, Some(network().1), None)
        .unwrap_or_else(|why| stop(&format!("{address} is not a node's address: {why}")));
    let options = ConnectOptions {
        block_async_connect: true,
        strategy: ConnectStrategy::Fallback,
        connect_timeout: Some(NODE_ANSWERS_WITHIN),
        ..Default::default()
    };
    if let Err(why) = rpc.connect(Some(options)).await {
        stop(&format!("the node could not be reached: {why}"));
    }
    rpc
}

#[derive(Deserialize)]
struct AddressesMade {
    addresses: Vec<AddressMade>,
    change: Option<String>,
}

#[derive(Deserialize)]
struct AddressMade {
    index: u32,
    address: String,
}

async fn coins(arguments: &[String]) {
    let file = arguments.get(2).unwrap_or_else(|| stop("dahba-signer coins <node> <file `addresses` wrote>"));
    let made = fs::read_to_string(file).unwrap_or_else(|why| stop(&format!("the addresses file could not be read: {why}")));
    let made: AddressesMade = serde_json::from_str(&made).unwrap_or_else(|why| stop(&format!("that is not what `addresses` printed: {why}")));
    let network = network().0;
    let public = |text: &str| match (check_address(text, network), Address::try_from(text)) {
        (Ok(AddressKind::Public), Ok(address)) => address,
        _ => stop(&format!("{text} is not a public address of this network.")),
    };
    let addresses: Vec<(At, Address)> = made
        .addresses
        .iter()
        .map(|made| (At::Number(made.index), public(&made.address)))
        .chain(made.change.iter().map(|change| (At::Change, public(change))))
        .collect();
    let numbers: HashMap<&Address, At> = addresses.iter().map(|(at, address)| (address, *at)).collect();
    let rpc = node(arguments.get(1)).await;
    let (info, estimate) = tokio::join!(rpc.get_block_dag_info(), rpc.get_fee_estimate());
    let info = info.unwrap_or_else(|why| stop(&format!("the node did not say where the chain is: {why}")));
    let estimate = estimate.unwrap_or_else(|why| stop(&format!("the node did not say the fee rate: {why}")));
    let (mut coins, mut total) = (vec![], 0u64);
    for asked in addresses.chunks(ASKED_AT_ONCE) {
        let asked: Vec<Address> = asked.iter().map(|(_, address)| address.clone()).collect();
        let entries = rpc
            .get_utxos_by_addresses(asked)
            .await
            .unwrap_or_else(|why| stop(&format!("the node did not list the coins (was it started with --utxoindex?): {why}")));
        for entry in entries {
            let Some((address, at)) = entry.address.as_ref().and_then(|address| Some((address, numbers.get(address)?))) else { continue };
            total = total.saturating_add(entry.utxo_entry.amount);
            coins.push(json!({
                "transaction_id": entry.outpoint.transaction_id.to_string(),
                "index": entry.outpoint.index,
                "amount": entry.utxo_entry.amount.to_string(),
                "address_index": written(*at),
                "address": address.to_string(),
                // How many blocks were made since the one that took it in: what to wait for
                // before a deposit counts
                "depth": info.virtual_daa_score.saturating_sub(entry.utxo_entry.block_daa_score),
            }));
        }
    }
    print(&json!({ "coins": coins, "total": total.to_string(), "fee_rate": estimate.priority_bucket.feerate }));
    let _ = rpc.disconnect().await;
}

#[derive(Deserialize)]
struct SubmitAsked {
    transactions: Vec<SignedAsked>,
}

#[derive(Deserialize)]
struct SignedAsked {
    transaction: RpcTransaction,
}

async fn submit(arguments: &[String]) {
    let asked: SubmitAsked = serde_json::from_str(&standard_input()).unwrap_or_else(|why| stop(&format!("that is not what `sign` printed: {why}")));
    let rpc = node(arguments.get(1)).await;
    let mut ids = vec![];
    for signed in asked.transactions {
        // The id as this program works it out: the same the node will say
        let own = Transaction::try_from(signed.transaction.clone()).map(|transaction| transaction.id().to_string()).unwrap_or_default();
        match rpc.submit_transaction(signed.transaction, false).await {
            Ok(id) => ids.push(id.to_string()),
            Err(why) => {
                // What went before is with the node: said, so that it is not signed again
                print(&json!({ "submitted": ids, "refused": own, "why": why.to_string() }));
                let _ = rpc.disconnect().await;
                exit(1);
            }
        }
    }
    print(&json!({ "submitted": ids }));
    let _ = rpc.disconnect().await;
}

#[tokio::main]
async fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    match arguments.first().map(String::as_str) {
        Some("new-phrase") => {
            let Some(file) = arguments.get(1) else { stop("dahba-signer new-phrase <file>") };
            let phrase = new_phrase(24).unwrap_or_else(|why| stop(&why.to_string()));
            let made = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(file);
            let mut made = made.unwrap_or_else(|why| stop(&format!("a new file, nothing is written over: {why}")));
            if let Err(why) = made.write_all(phrase.as_bytes()).and_then(|()| made.sync_all()) {
                stop(&format!("the file could not be written: {why}"));
            }
            let signer = Signer::open(&phrase, network().0).unwrap_or_else(|why| stop(&why));
            print(&json!({ "addresses": [{ "index": 0, "address": signer.address(0).to_string() }], "change": signer.change_address().to_string() }));
        }
        Some("addresses") => {
            let numbers = range(arguments.get(1), arguments.get(2));
            let signer = signer();
            let made = signer.addresses(numbers.clone());
            let addresses: Vec<Value> =
                numbers.zip(made).map(|(index, address)| json!({ "index": index, "address": address.to_string() })).collect();
            print(&json!({ "addresses": addresses, "change": signer.change_address().to_string() }));
        }
        Some("check") => {
            let Some(address) = arguments.get(1) else { stop("dahba-signer check <address>") };
            match check_address(address, network().0) {
                Ok(kind) => print(&json!({ "valid": true, "kind": if kind == AddressKind::Public { "public" } else { "private" } })),
                Err(why) => print(&json!({ "valid": false, "why": why })),
            }
        }
        Some("sign") => sign(),
        Some("coins") => coins(&arguments).await,
        Some("submit") => submit(&arguments).await,
        _ => stop("dahba-signer new-phrase <file> | addresses <first> <count> | check <address> | sign | coins <node> <addresses file> | submit <node>"),
    }
}
