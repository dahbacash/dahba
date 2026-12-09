//! The network's always-on node, asked over its wallet port for what the app cannot do by itself
//! until its own node has the chain: a block to work on, and how long the chain is.
//!
//! A node that has just joined spends minutes fetching the chain, more with every day the chain
//! grows, and until then it has nothing to build a block on. A node that has the chain can hand out
//! the block to work on and take the finished one in, so the app mines through it meanwhile.
//!
//! The connection goes the way the app's node reaches its peers: through Tor when the node hides
//! its address. The server sees the blocks a miner finds, as the first peer a miner announces them
//! to would. It does not see where the miner is.

use kaspa_consensus_core::network::{NetworkId, NetworkType};
use kaspa_core::debug;
use kaspa_wrpc_client::{
    KaspaRpcClient, WrpcEncoding,
    client::{ConnectOptions, ConnectStrategy},
};
use std::{io, sync::Arc, time::Duration};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, pki_types::ServerName},
};

/// Where a server answers
#[derive(Clone, Debug)]
pub enum Address {
    /// A server on the internet: TLS on the outside, the wallet port of a node behind it
    Public { host: &'static str, port: u16 },
    /// A node's wallet port as it is (`ws://…`), which the tests have on their own machine
    #[cfg_attr(not(test), allow(dead_code))]
    Plain(String),
}

/// The main network's always-on node, which web wallets are built with too
pub const MAIN_NETWORK: Address = Address::Public { host: "node.dahba.cash", port: 443 };
/// The public test network's server
pub const TEST_NETWORK: Address = Address::Public { host: "testnet-node.dahba.cash", port: 443 };

/// Through Tor a connection is three relays and an exit away, and the first one of a session
/// waits for Tor itself
const CONNECTS_WITHIN: Duration = Duration::from_secs(60);

pub struct Server {
    client: KaspaRpcClient,
    /// Carries the client's connection to a public server; ends with this
    carrier: Option<tokio::task::JoinHandle<()>>,
}

impl Server {
    pub async fn connect(address: &Address, network: NetworkType) -> Result<Self, String> {
        let (url, carrier) = match address {
            Address::Plain(url) => (url.clone(), None),
            Address::Public { host, port } => {
                // The client opens its own connections and knows nothing of Tor. So it is given an
                // address on this machine, and what arrives there is carried to the server the way
                // the node's own connections go.
                let listener = TcpListener::bind("127.0.0.1:0").await.map_err(text)?;
                let url = format!("ws://{}", listener.local_addr().map_err(text)?);
                (url, Some(tokio::spawn(carry(listener, host, *port))))
            }
        };
        // The test network is one of several by number, and has to be named with its own
        let network = match network {
            NetworkType::Testnet => NetworkId::with_suffix(network, 10),
            _ => NetworkId::new(network),
        };
        let client = KaspaRpcClient::new(WrpcEncoding::Borsh, Some(url.as_str()), None, Some(network), None).map_err(text)?;
        let options = ConnectOptions {
            block_async_connect: true,
            connect_timeout: Some(CONNECTS_WITHIN),
            strategy: ConnectStrategy::Fallback,
            ..Default::default()
        };
        let server = Self { client, carrier };
        // Dropped on a failure, which ends the carrier too
        server.client.connect(Some(options)).await.map_err(text)?;
        Ok(server)
    }

    /// The node's answers. A call fails while the connection is down.
    pub fn rpc(&self) -> &KaspaRpcClient {
        &self.client
    }

    /// Whether the connection stands. One that went down is not made again by the client once
    /// its first try at that fails, which is what a server that is starting again does to it:
    /// whoever holds a connection that is down lets go of it and makes a new one (`standing`).
    pub fn is_up(&self) -> bool {
        self.client.is_connected()
    }

    /// The connection in `held` if it stands. One that is down is let go of, so that whoever
    /// asked makes a new one.
    pub fn standing(held: &mut Option<std::sync::Arc<Self>>) -> Option<std::sync::Arc<Self>> {
        if held.as_ref().is_some_and(|server| !server.is_up()) {
            *held = None;
        }
        held.clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let client = self.client.clone();
        let carrier = self.carrier.take();
        // Closing takes a word with the server, which a drop cannot wait for
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = client.disconnect().await;
                if let Some(carrier) = carrier {
                    carrier.abort();
                }
            });
        } else if let Some(carrier) = carrier {
            carrier.abort();
        }
    }
}

/// Takes the connections made to `listener` and carries each to `host`, inside TLS, opened the way
/// the node reaches its peers
async fn carry(listener: TcpListener, host: &'static str, port: u16) {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = match ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions() {
        Ok(config) => config.with_root_certificates(roots).with_no_client_auth(),
        Err(err) => return debug!("No TLS for the connection to {host}: {err}"),
    };
    let tls = TlsConnector::from(Arc::new(config));
    loop {
        let Ok((inside, _)) = listener.accept().await else { return };
        let tls = tls.clone();
        tokio::spawn(async move {
            if let Err(err) = carry_one(inside, tls, host, port).await {
                debug!("The connection to {host} ended: {err}");
            }
        });
    }
}

async fn carry_one(mut inside: TcpStream, tls: TlsConnector, host: &'static str, port: u16) -> io::Result<()> {
    let outside = kaspa_p2p_lib::connect_like_peers(host, port).await?;
    let name = ServerName::try_from(host).map_err(io::Error::other)?;
    let mut outside = tls.connect(name, outside).await?;
    tokio::io::copy_bidirectional(&mut inside, &mut outside).await.map(|_| ())
}

fn text(err: impl std::fmt::Display) -> String {
    err.to_string()
}
