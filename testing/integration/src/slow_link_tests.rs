//! Blocks over a slow link. A node that hides its address reaches its peers through Tor, where a
//! message takes a good part of a second to cross. Ten blocks a second are made, so a block that
//! needs a question and an answer of its own over such a link comes late, and the later blocks
//! come, the deeper the chain changes under its newest block. The link here is a small SOCKS5
//! proxy inside the test that holds every byte back for a set time, each way.

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, connect, mine},
};
use kaspa_addresses::{Address, Version};
use kaspa_consensus_core::header::Header;
use kaspa_grpc_client::GrpcClient;
use kaspa_hashes::Hash;
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspad_lib::args::Args;
use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::mpsc::unbounded_channel,
};

/// What a message takes to cross the link, one way
const ONE_WAY: Duration = Duration::from_millis(150);

/// Passes bytes on in the order they came, each `ONE_WAY` after it came
fn pass_late(mut from: OwnedReadHalf, mut to: OwnedWriteHalf) {
    let (sender, mut receiver) = unbounded_channel::<(Instant, Vec<u8>)>();
    tokio::spawn(async move {
        let mut bytes = vec![0u8; 64 * 1024];
        while let Ok(read) = from.read(&mut bytes).await {
            if read == 0 || sender.send((Instant::now() + ONE_WAY, bytes[..read].to_vec())).is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some((due, bytes)) = receiver.recv().await {
            tokio::time::sleep_until(due.into()).await;
            if to.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
}

/// Carries one connection the way a SOCKS5 proxy does, slowly
async fn carry(mut caller: TcpStream) -> std::io::Result<()> {
    let mut offer = [0u8; 2];
    caller.read_exact(&mut offer).await?;
    let mut methods = vec![0u8; offer[1] as usize];
    caller.read_exact(&mut methods).await?;
    caller.write_all(&[5, 0]).await?;
    let mut request = [0u8; 10];
    caller.read_exact(&mut request).await?;
    assert_eq!(request[..4], [5, 1, 0, 1], "a connect request to an IPv4 address");
    let ip: [u8; 4] = request[4..8].try_into().unwrap();
    let peer = TcpStream::connect(SocketAddr::from((ip, u16::from_be_bytes([request[8], request[9]])))).await?;
    caller.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    let ((caller_in, caller_out), (peer_in, peer_out)) = (caller.into_split(), peer.into_split());
    pass_late(caller_in, peer_out);
    pass_late(peer_in, caller_out);
    Ok(())
}

async fn slow_proxy() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((caller, _)) = listener.accept().await {
            tokio::spawn(carry(caller));
        }
    });
    address
}

/// Makes `count` blocks on `miner`, ten a second, and tells how late each one was known to `hearer`
async fn lateness(miner: &GrpcClient, hearer: &GrpcClient, pay_address: &Address, count: usize) -> Vec<Duration> {
    let (sender, mut receiver) = unbounded_channel::<(Hash, Instant)>();
    let looks = {
        let hearer = hearer.clone();
        tokio::spawn(async move {
            let mut late = vec![];
            let mut waiting: Vec<(Hash, Instant)> = vec![];
            let mut all_made = false;
            while !all_made || !waiting.is_empty() {
                loop {
                    match receiver.try_recv() {
                        Ok(made) => waiting.push(made),
                        Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                        Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                            all_made = true;
                            break;
                        }
                    }
                }
                let mut still = vec![];
                for (hash, made) in waiting.drain(..) {
                    if hearer.get_block(hash, false).await.is_ok() {
                        late.push(made.elapsed());
                    } else {
                        assert!(made.elapsed() < Duration::from_secs(60), "a block did not come within a minute");
                        still.push((hash, made));
                    }
                }
                waiting = still;
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            late
        })
    };
    let began = Instant::now();
    for made in 0..count {
        let template = miner.get_block_template(pay_address.clone(), vec![]).await.unwrap();
        let header: Header = (&template.block.header).try_into().unwrap();
        miner.submit_block(template.block, false).await.unwrap();
        sender.send((header.hash, Instant::now())).unwrap();
        tokio::time::sleep_until((began + Duration::from_millis(100) * (made as u32 + 1)).into()).await;
    }
    drop(sender);
    let mut late = looks.await.unwrap();
    late.sort();
    late
}

fn told(what: &str, late: &[Duration]) -> (Duration, Duration) {
    let at = |part: f64| late[((late.len() as f64 * part) as usize).min(late.len() - 1)];
    println!("{what}: median {:?}, nine in ten within {:?}, latest {:?}", at(0.5), at(0.9), late[late.len() - 1]);
    (at(0.5), at(0.9))
}

/// Blocks made ten a second cross a slow link in about the time one message takes, both ways:
/// from the network to a node behind the link, and from a miner behind the link to the network.
///
/// `cargo test --release --package kaspa-testing-integration --lib -- slow_link_tests --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocks_made_ten_a_second_cross_a_slow_link_as_they_are_made() {
    kaspa_core::log::try_init_logger("INFO");
    let proxy = slow_proxy().await;

    let mut open = Daemon::new_random_with_args(args(), 10);
    let open_client = open.start().await;
    let pay_address = Address::new(open.network.into(), Version::PubKey, &[0; 32]);
    let tip = mine(&open_client, &[], &pay_address, 5).await;

    let mut hidden = Daemon::new_random_with_args(Args { proxy: Some(proxy.to_string().parse().unwrap()), ..args() }, 10);
    let hidden_client = hidden.start().await;
    connect(&hidden_client, &open).await;
    let mut waited = 0;
    while hidden_client.get_block_dag_info().await.unwrap().sink != tip {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
        assert!(waited < 1500, "the hidden node did not get the chain over the slow link");
    }

    // One message one way and a little for the two nodes' own work
    let in_time = ONE_WAY * 2;

    let late = lateness(&open_client, &hidden_client, &pay_address, 100).await;
    let (median, nine_in_ten) = told("from the network to the node behind the slow link", &late);
    assert!(median < in_time && nine_in_ten < in_time * 2, "blocks reach a node behind a slow link late: {median:?}, {nine_in_ten:?}");

    let late = lateness(&hidden_client, &open_client, &pay_address, 100).await;
    let (median, nine_in_ten) = told("from a miner behind the slow link to the network", &late);
    assert!(
        median < in_time && nine_in_ten < in_time * 2,
        "a hidden miner's blocks reach the network late: {median:?}, {nine_in_ten:?}"
    );

    hidden_client.disconnect().await.unwrap();
    open_client.disconnect().await.unwrap();
    hidden.shutdown();
    open.shutdown();
}
