//! A holder of the keeper's token, for trying the whole way on a network of this machine alone:
//! it says its address, what it holds, swaps the token for coins, and sends the token back to
//! the keeper with a note. Not a wallet for anyone: the keeper's end-to-end run drives it
//! (`keeper/dollars/test/e2e.local.ts`).
//!
//!   HOLDER_PHRASE   its seed phrase
//!   HOLDER_NODE     the node's wallet port
//!   HOLDER_TOKEN    the token's id (for `held`, `swap`, `send`)
//!
//!   holder address | mining-key | coins | move <sompi> | held | swap <units> | send <address> <units> <note>

use dahba_wallet::{Destination, Error, Source, State, TokenPlan, Wallet};
use kaspa_consensus_core::network::{NetworkId, NetworkType};
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use std::{env, process::exit, time::Duration};

fn stop(why: &str) -> ! {
    eprintln!("{why}");
    exit(2)
}

fn setting(name: &str) -> String {
    env::var(name).ok().filter(|value| !value.trim().is_empty()).unwrap_or_else(|| stop(&format!("{name} is not set.")))
}

async fn read(wallet: &mut Wallet, rpc: &KaspaRpcClient) {
    while let Err(why) = wallet.sync(rpc).await {
        eprintln!("the node does not answer: {why}");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Sends what `plan` works out, the coins it needs moved first, and waits until a block has it
async fn pay(wallet: &mut Wallet, rpc: &KaspaRpcClient, plan: impl Fn(&Wallet, f64) -> Result<TokenPlan, Error>) -> String {
    loop {
        let feerate = rpc.get_fee_estimate().await.unwrap_or_else(|why| stop(&why.to_string())).priority_bucket.feerate;
        let planned = plan(wallet, feerate).unwrap_or_else(|why| stop(&why.to_string()));
        let sent = match &planned.first {
            Some(first) => wallet.send(rpc, first).await,
            None => wallet.send_token(rpc, &planned).await,
        };
        let sent = sent.unwrap_or_else(|why| stop(&format!("the node did not take it: {why}")));
        let landed = |wallet: &Wallet| match &planned.first {
            Some(first) => wallet.has_landed(first),
            None => wallet.has_landed_token(&planned),
        };
        while !landed(wallet) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            read(wallet, rpc).await;
        }
        if planned.first.is_none() {
            return sent.to_string();
        }
    }
}

#[tokio::main]
async fn main() {
    let arguments: Vec<String> = env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let mut wallet =
        Wallet::new(&setting("HOLDER_PHRASE"), NetworkType::Devnet, State::default()).unwrap_or_else(|why| stop(&why.to_string()));
    match words.as_slice() {
        ["address"] => return println!("{}", wallet.public_address()),
        ["mining-key"] => return println!("{}", wallet.mining_key()),
        _ => {}
    }
    let rpc = KaspaRpcClient::new(
        WrpcEncoding::Borsh,
        Some(setting("HOLDER_NODE").as_str()),
        None,
        Some(NetworkId::new(NetworkType::Devnet)),
        None,
    )
    .unwrap_or_else(|why| stop(&why.to_string()));
    let options = ConnectOptions { block_async_connect: true, strategy: ConnectStrategy::Retry, ..Default::default() };
    rpc.connect(Some(options)).await.unwrap_or_else(|why| stop(&why.to_string()));
    read(&mut wallet, &rpc).await;
    let token = || setting("HOLDER_TOKEN").parse::<Hash>().unwrap_or_else(|_| stop("HOLDER_TOKEN is the token's id."));
    let units = |text: &str| text.parse::<u64>().unwrap_or_else(|_| stop("<units> is a whole number of the token's smallest unit."));
    match words.as_slice() {
        ["coins"] => {
            let balance = wallet.balance();
            println!(
                "{}",
                serde_json::json!({
                    "coins": balance.public.to_string(), "spendable": balance.public_spendable.to_string(),
                    "private": balance.private.to_string(), "private_spendable": balance.private_spendable.to_string(),
                })
            );
        }
        // What a miner is paid is private coins; a launch and a hand-out spend public ones
        ["move", amount] => {
            let (amount, own) = (units(amount), wallet.public_address());
            let feerate = rpc.get_fee_estimate().await.unwrap_or_else(|why| stop(&why.to_string())).priority_bucket.feerate;
            let plan =
                wallet.plan(Source::Private, Destination::Public(own), amount, feerate).unwrap_or_else(|why| stop(&why.to_string()));
            let sent = wallet.send(&rpc, &plan).await.unwrap_or_else(|why| stop(&format!("the node did not take it: {why}")));
            while !wallet.has_landed(&plan) {
                tokio::time::sleep(Duration::from_millis(500)).await;
                read(&mut wallet, &rpc).await;
            }
            println!("{sent}");
        }
        ["held"] => {
            let id = token();
            let held = wallet.token_balances().into_iter().find(|balance| balance.id == id);
            let balance = wallet.balance();
            println!(
                "{}",
                serde_json::json!({
                    "coins": balance.public.to_string(),
                    "tokens": held.as_ref().map_or(0, |held| held.public).to_string(),
                    "pieces": wallet.state.tokens.holdings.values().filter(|holding| holding.token == id && holding.path.is_some()).count(),
                })
            );
        }
        ["swap", amount] => {
            let (id, amount) = (token(), units(amount));
            println!("{}", pay(&mut wallet, &rpc, |wallet, feerate| wallet.plan_sell(id, amount, None, feerate)).await);
        }
        ["send", to, amount, note] => {
            let (id, amount) = (token(), units(amount));
            let Ok(Destination::Public(to)) = wallet.parse_destination(to) else {
                stop("<address> is a public address of this network.")
            };
            println!(
                "{}",
                pay(&mut wallet, &rpc, |wallet, feerate| wallet.plan_token_noted(id, to.clone(), amount, note.as_bytes(), feerate))
                    .await
            );
        }
        _ => stop("holder address | mining-key | coins | move <sompi> | held | swap <units> | send <address> <units> <note>"),
    }
    exit(0)
}
