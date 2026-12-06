//! A node that hides its address reaches its peers through a proxy or Tor and takes no connections
//! from outside. The proxy here is a small SOCKS5 server inside the test, which stands where Tor
//! would: Tor itself does not carry connections to this machine's own addresses.

use crate::{
    common::daemon::Daemon,
    shielded_tests::daemons::{args, connect, mine},
};
use kaspa_addresses::{Address, Version};
use kaspa_rpc_core::api::rpc::RpcApi;
use kaspad_lib::args::Args;
use std::{
    net::SocketAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

/// Carries one connection the way a SOCKS5 proxy does: the caller says where to, and from then on
/// bytes pass both ways. Returns the address the caller asked for.
async fn carry(mut caller: TcpStream) -> std::io::Result<SocketAddr> {
    // The caller offers ways to sign in; none is needed
    let mut offer = [0u8; 2];
    caller.read_exact(&mut offer).await?;
    let mut methods = vec![0u8; offer[1] as usize];
    caller.read_exact(&mut methods).await?;
    caller.write_all(&[5, 0]).await?;
    // Then asks for a connection to an IPv4 address and port
    let mut request = [0u8; 10];
    caller.read_exact(&mut request).await?;
    assert_eq!(request[..4], [5, 1, 0, 1], "a connect request to an IPv4 address");
    let ip: [u8; 4] = request[4..8].try_into().unwrap();
    let target = SocketAddr::from((ip, u16::from_be_bytes([request[8], request[9]])));
    let mut peer = TcpStream::connect(target).await?;
    caller.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    tokio::spawn(async move {
        let _ = tokio::io::copy_bidirectional(&mut caller, &mut peer).await;
    });
    Ok(target)
}

/// Starts the proxy and returns where it listens. `carried` collects where connections were asked to.
async fn socks5_proxy(carried: Arc<parking_lot::Mutex<Vec<SocketAddr>>>, refused: Arc<AtomicUsize>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((caller, _)) = listener.accept().await {
            let (carried, refused) = (carried.clone(), refused.clone());
            tokio::spawn(async move {
                match carry(caller).await {
                    Ok(target) => carried.lock().push(target),
                    Err(_) => {
                        refused.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    address
}

async fn wait_for_sink(client: &impl RpcApi, sink: kaspa_hashes::Hash, message: &str) {
    let mut waited = 0;
    while client.get_block_dag_info().await.unwrap().sink != sink {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
        assert!(waited < 1500, "{message}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_node_behind_a_proxy_syncs_through_it_and_takes_no_connections() {
    kaspa_core::log::try_init_logger("INFO");
    let carried = Arc::new(parking_lot::Mutex::new(vec![]));
    let refused = Arc::new(AtomicUsize::new(0));
    let proxy = socks5_proxy(carried.clone(), refused.clone()).await;

    // An ordinary node, with some blocks
    let mut open = Daemon::new_random_with_args(args(), 10);
    let open_client = open.start().await;
    let blank_address = Address::new(open.network.into(), Version::PubKey, &[0; 32]);
    let tip = mine(&open_client, &[], &blank_address, 5).await;

    // A node told to reach its peers through the proxy
    let hidden_args = Args { proxy: Some(proxy.to_string().parse().unwrap()), ..args() };
    assert!(hidden_args.hides_address() && !args().hides_address());
    let mut hidden = Daemon::new_random_with_args(hidden_args, 10);
    let hidden_client = hidden.start().await;

    // It opens no port for other nodes
    assert!(TcpStream::connect(("127.0.0.1", hidden.p2p_port)).await.is_err(), "the hidden node listens for peers");
    assert!(TcpStream::connect(("127.0.0.1", open.p2p_port)).await.is_ok(), "an ordinary node does");

    // It connects to the ordinary node through the proxy and takes the chain from it that way
    connect(&hidden_client, &open).await;
    wait_for_sink(&hidden_client, tip, "the hidden node did not get the chain through the proxy").await;
    let open_p2p = SocketAddr::from(([127, 0, 0, 1], open.p2p_port));
    assert!(!carried.lock().is_empty() && carried.lock().iter().all(|target| *target == open_p2p), "{:?}", carried.lock());
    assert_eq!(refused.load(Ordering::Relaxed), 0);

    // What the ordinary node sees of its peer is the proxy: a connection in, from a port that is not the hidden node's
    let seen = open_client.get_connected_peer_info().await.unwrap().peer_info;
    assert_eq!(seen.len(), 1);
    assert!(!seen[0].is_outbound);
    assert_ne!(seen[0].address.port, hidden.p2p_port);

    // New blocks go both ways over that one connection: from the ordinary node to the hidden one...
    let tip = mine(&open_client, &[], &blank_address, 3).await;
    wait_for_sink(&hidden_client, tip, "a new block did not reach the hidden node").await;
    // ...and a block the hidden node mines reaches the ordinary one
    let template = hidden_client.get_block_template(blank_address.clone(), vec![]).await.unwrap();
    let mined: kaspa_consensus_core::header::Header = (&template.block.header).try_into().unwrap();
    hidden_client.submit_block(template.block, false).await.unwrap();
    wait_for_sink(&open_client, mined.hash, "a block mined by the hidden node did not reach the other node").await;

    // The ordinary node cannot connect to it, try as it may
    let _ = open_client.add_peer(format!("127.0.0.1:{}", hidden.p2p_port).parse().unwrap(), false).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(open_client.get_connected_peer_info().await.unwrap().peer_info.iter().all(|peer| !peer.is_outbound));

    hidden_client.disconnect().await.unwrap();
    open_client.disconnect().await.unwrap();
    hidden.shutdown();
    open.shutdown();
}
