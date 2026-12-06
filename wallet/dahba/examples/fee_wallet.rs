//! The wallet that the launchpad's part of every market's fees is paid to: makes it, or reads its
//! address again.
//!
//!   FEE_WALLET_PASSWORD=... cargo run -p dahba-wallet --release --example fee_wallet -- new <file>
//!   FEE_WALLET_PASSWORD=... cargo run -p dahba-wallet --release --example fee_wallet -- address <file>
//!
//! `new` makes a wallet of 24 words and writes it to `<file>`, sealed with the password in the
//! wallet's own way (`Vault`), readable by its owner alone. It never writes over a file, and it
//! opens what it wrote before it says anything. Both print the wallet's first public address on
//! the main and on the test network, and that address's script: what `platform_script` in
//! `token.rs` holds. The phrase and the password are never printed. The password comes from the
//! environment, so that it is in no command line.
use dahba_wallet::{State, Vault, Wallet, new_phrase};
use kaspa_consensus_core::network::NetworkType;
use kaspa_txscript::pay_to_address_script;
use std::{env, fs, io::Write, os::unix::fs::OpenOptionsExt, process::exit};

/// The wallet file's contents, as every Dahba wallet keeps them: `{"phrase":"..."}`
fn contents(phrase: &str) -> Vec<u8> {
    format!("{{\"phrase\":\"{phrase}\"}}").into_bytes()
}

fn phrase_in(contents: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(contents).ok()?;
    Some(text.strip_prefix("{\"phrase\":\"")?.strip_suffix("\"}")?.to_owned())
}

fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let (Some(what), Some(file)) = (arguments.first(), arguments.get(1)) else {
        eprintln!("fee_wallet new <file> | fee_wallet address <file>   (the password in FEE_WALLET_PASSWORD)");
        exit(2);
    };
    let password = env::var("FEE_WALLET_PASSWORD").unwrap_or_default();
    if password.chars().count() < 16 {
        eprintln!("FEE_WALLET_PASSWORD must hold a password of at least 16 characters.");
        exit(2);
    }
    if what == "new" {
        let phrase = new_phrase(24).expect("the system's random bytes");
        let sealed = Vault::create(&password).seal(&contents(&phrase));
        let mut made =
            fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(file).expect("a new file: nothing is written over");
        made.write_all(&sealed).expect("the file written");
        made.sync_all().expect("the file on disk");
    } else if what != "address" {
        eprintln!("fee_wallet new <file> | fee_wallet address <file>");
        exit(2);
    }
    // Always from the file: what is said is what a later session will find
    let (_, opened) = Vault::open(&password, &fs::read(file).expect("the wallet file")).expect("the right password");
    let phrase = phrase_in(&opened).expect("a wallet file");
    let address = |network| Wallet::new(&phrase, network, State::default()).expect("a wallet").public_address();
    let (main, test) = (address(NetworkType::Mainnet), address(NetworkType::Testnet));
    let (script, on_test) = (pay_to_address_script(&main), pay_to_address_script(&test));
    assert_eq!(script, on_test, "one script on every network");
    println!("words: {}", phrase.split_whitespace().count());
    println!("main network: {main}");
    println!("test network: {test}");
    println!("script version: {}", script.version());
    println!("script: {}", script.script().iter().map(|byte| format!("{byte:02x}")).collect::<String>());
}
