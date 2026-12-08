//! How the node reaches the peers it connects to.
//!
//! Whoever a node connects to sees the address it connects from, and sees it announce the blocks it
//! mined before anyone else does. A node that reaches its peers through Tor shows them a Tor relay's
//! address instead. Such a node takes no connections from outside, since those would show it again.
//!
//! Most peers are plain addresses on the open internet: Tor carries the connection to them and
//! out through one of its exits.
//!
//! A node behind Tor can take connections all the same, as a Tor onion service: whoever knows the
//! service's key reaches it through Tor, and neither side learns where the other is. What arrives
//! at the service is handed to the node's own listener on this machine. Such a peer is kept under
//! an address that stands in for it (`kaspa_utils::onion`), and is dialed by its onion name.

use hyper_util::rt::TokioIo;
use std::{
    io,
    net::SocketAddr,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio_socks::tcp::Socks5Stream;
use tonic::transport::{Channel, Endpoint, Error as TonicError, Uri};
use tower::service_fn;

/// Whether this process reaches its peers through a proxy or Tor. For telling a miner that it does not.
static PRIVATE: AtomicBool = AtomicBool::new(false);

/// Whether the node's connections to its peers hide its address
pub fn outbound_is_private() -> bool {
    PRIVATE.load(Ordering::Relaxed)
}

/// How this process reaches its peers, for the other connections it opens (`connect_like_peers`)
static CURRENT: std::sync::RwLock<Option<Outbound>> = std::sync::RwLock::new(None);

/// A connection that bytes go in and out of
pub trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

/// Opens a plain connection to a server by name, the way this process reaches its peers: through Tor
/// or the proxy when the node hides its address, so that nothing the program opens beside its node's
/// own connections shows the address either. Through Tor the name is looked up by the relay the
/// connection leaves Tor through. Before the node's network service has started in this process it is
/// not known which way that is, and nothing is opened: a direct connection in that moment would show
/// the address of a node that is about to hide it.
pub async fn connect_like_peers(host: &str, port: u16) -> io::Result<Box<dyn Stream>> {
    let Some(outbound) = CURRENT.read().unwrap().clone() else {
        return Err(io::Error::other("the node has not started its connections yet"));
    };
    match outbound {
        Outbound::Direct => Ok(Box::new(tokio::net::TcpStream::connect((host, port)).await?)),
        Outbound::Socks5(proxy) => Ok(Box::new(Socks5Stream::connect(proxy, (host, port)).await.map_err(io::Error::other)?)),
        #[cfg(feature = "tor")]
        Outbound::Tor(tor) => Ok(Box::new(tor.connect_by_name(host, port).await?)),
    }
}

#[derive(Clone, Default)]
pub enum Outbound {
    /// Straight to the peer
    #[default]
    Direct,
    /// Through a SOCKS5 proxy at this address, such as a Tor program running beside the node
    Socks5(SocketAddr),
    /// Through Tor inside this process
    #[cfg(feature = "tor")]
    Tor(tor::Tor),
}

/// What a node was asked to reach its peers through. Tor itself is started when the node's network
/// service starts, on its runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OutboundChoice {
    #[default]
    Direct,
    /// A SOCKS5 proxy at this address
    Socks5(SocketAddr),
    /// Tor inside the node, keeping its files in this folder
    Tor(std::path::PathBuf),
}

impl OutboundChoice {
    pub fn is_private(&self) -> bool {
        *self != OutboundChoice::Direct
    }

    /// Whether Tor runs inside the node, where it can run an onion service as well
    pub fn runs_tor(&self) -> bool {
        cfg!(feature = "tor") && matches!(self, OutboundChoice::Tor(_))
    }

    pub fn start(&self) -> io::Result<Outbound> {
        self.start_serving(None)
    }

    /// The same, and with Tor inside the node an onion service is run as well when `serve` names
    /// one: the port it answers on, and the node's listener on this machine that takes what arrives
    pub fn start_serving(&self, serve: Option<(u16, SocketAddr)>) -> io::Result<Outbound> {
        #[cfg(not(feature = "tor"))]
        let _ = serve;
        match self {
            OutboundChoice::Direct => Ok(Outbound::Direct),
            OutboundChoice::Socks5(proxy) => Ok(Outbound::Socks5(*proxy)),
            #[cfg(feature = "tor")]
            OutboundChoice::Tor(dir) => tor::Tor::start(dir, serve).map(Outbound::Tor),
            #[cfg(not(feature = "tor"))]
            OutboundChoice::Tor(_) => Err(io::Error::other("this program was built without Tor")),
        }
    }
}

impl Outbound {
    pub fn is_private(&self) -> bool {
        !matches!(self, Outbound::Direct)
    }

    /// Whether peers that are Tor onion services can be reached: through Tor inside the node, or
    /// through a proxy, which is taken to be a Tor program
    pub fn reaches_onions(&self) -> bool {
        self.is_private()
    }

    pub(crate) fn announce(&self) {
        PRIVATE.store(self.is_private(), Ordering::Relaxed);
        *CURRENT.write().unwrap() = Some(self.clone());
    }

    /// The addresses a name stands for, asked the way peers are reached. A node that hides its
    /// address asks through Tor: a lookup of its own would go out from the address it hides, and
    /// would tell whoever answers names that a Dahba node runs there. Through a plain proxy
    /// nothing is asked, since the proxy may not look names up for it.
    pub(crate) async fn lookup(&self, name: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        match self {
            Outbound::Direct => Ok(tokio::net::lookup_host((name, port)).await?.collect()),
            Outbound::Socks5(_) => Err(io::Error::other("names are not looked up through a proxy")),
            #[cfg(feature = "tor")]
            Outbound::Tor(tor) => Ok(tor.lookup(name).await?.into_iter().map(|address| SocketAddr::new(address, port)).collect()),
        }
    }

    /// Opens the connection `endpoint` describes, to the peer at `peer`
    pub(crate) async fn connect(&self, endpoint: Endpoint, peer: SocketAddr) -> Result<Channel, TonicError> {
        match self.clone() {
            Outbound::Direct => endpoint.connect().await,
            Outbound::Socks5(proxy) => {
                let through_proxy = service_fn(move |_: Uri| async move {
                    // An onion peer is asked for by its name, which the Tor program behind the proxy knows what to do with
                    let stream = match kaspa_utils::onion::key_of(peer.ip()) {
                        Some(key) => Socks5Stream::connect(proxy, (key.name(), peer.port())).await,
                        None => Socks5Stream::connect(proxy, peer).await,
                    }
                    .map_err(io::Error::other)?;
                    Ok::<_, io::Error>(TokioIo::new(stream))
                });
                endpoint.connect_with_connector(through_proxy).await
            }
            #[cfg(feature = "tor")]
            Outbound::Tor(tor) => {
                let through_tor = service_fn(move |_: Uri| {
                    let tor = tor.clone();
                    async move { Ok::<_, io::Error>(TokioIo::new(tor.connect(peer).await?)) }
                });
                endpoint.connect_with_connector(through_tor).await
            }
        }
    }
}

#[cfg(feature = "tor")]
pub mod tor {
    use arti_client::{DataStream, TorClient, config::TorClientConfigBuilder};
    use futures::StreamExt;
    use kaspa_core::{info, warn};
    use kaspa_utils::onion::{self, OnionKey};
    use std::{
        io,
        net::{IpAddr, SocketAddr},
        path::Path,
        sync::Arc,
        time::Duration,
    };
    use tokio::sync::{Semaphore, watch};
    use tor_cell::relaycell::msg::Connected;
    use tor_hsservice::{RunningOnionService, config::OnionServiceConfigBuilder, handle_rend_requests};
    use tor_proto::stream::IncomingStreamRequest;

    type Client = TorClient<tor_rtcompat::PreferredRuntime>;

    /// The name the onion service's key is kept under in Tor's files, so that the node has the
    /// same onion address every time it starts
    const SERVICE_NAME: &str = "dahba";
    /// The most connections through the onion service that are carried at once. The node's own
    /// limit on peers that connect to it is lower; this bounds what a flood can open before the
    /// node has looked at it.
    const CARRIED_AT_MOST: usize = 64;
    /// How long a connection to a peer waits for Tor to have joined its network and the onion
    /// service to have been started, so that the first peers are told the service's address
    const WAITS_FOR_START: Duration = Duration::from_secs(25);

    /// Tor inside this process (the Tor Project's own library, Arti). Nothing has to be installed
    /// beside the node. It keeps its files under the node's data folder.
    #[derive(Clone)]
    pub struct Tor {
        client: Arc<Client>,
        /// Told once Tor has joined its network and the onion service, if one was asked for, was started
        started: watch::Receiver<bool>,
        /// Keeps the onion service running for as long as this is held
        _service: Arc<std::sync::Mutex<Option<Arc<RunningOnionService>>>>,
    }

    impl Tor {
        /// Starts Tor, with its state under `dir`. Has to be called on the tokio runtime. Joining the
        /// Tor network takes from a few seconds to a minute the first time; it goes on in the
        /// background, and connections wait for it.
        ///
        /// With `serve` an onion service is run as well: it answers on the port named, and what
        /// arrives is carried to the address named, the node's own listener on this machine.
        pub fn start(dir: &Path, serve: Option<(u16, SocketAddr)>) -> io::Result<Self> {
            // Tor's TLS wants to be told which cryptography to use, once per process
            let _ = rustls::crypto::ring::default_provider().install_default();
            let config =
                TorClientConfigBuilder::from_directories(dir.join("state"), dir.join("cache")).build().map_err(io::Error::other)?;
            let client = TorClient::builder().config(config).create_unbootstrapped().map_err(io::Error::other)?;
            info!("Tor: joining the Tor network. Connections to peers go through it and wait until it is ready.");
            let (tell, started) = watch::channel(false);
            let service = Arc::new(std::sync::Mutex::new(None));
            let (joining, held) = (client.clone(), service.clone());
            tokio::spawn(async move {
                match joining.bootstrap().await {
                    Ok(()) => info!("Tor: ready"),
                    Err(err) => warn!("Tor: could not join the Tor network yet ({err}). It keeps trying as connections are made."),
                }
                if let Some((port, listener)) = serve {
                    match serve_onion(&joining, port, listener) {
                        Ok(running) => *held.lock().unwrap() = Some(running),
                        Err(err) => warn!("Tor: no onion service, so this node takes no connections ({err})"),
                    }
                }
                let _ = tell.send(true);
            });
            Ok(Self { client, started, _service: service })
        }

        async fn wait_for_start(&self) {
            let mut started = self.started.clone();
            let _ = tokio::time::timeout(WAITS_FOR_START, started.wait_for(|started| *started)).await;
        }

        /// Opens a connection to `peer` through the Tor network. A peer that is an onion service
        /// is reached by the name its key gives, and never leaves Tor.
        pub async fn connect(&self, peer: SocketAddr) -> io::Result<DataStream> {
            self.wait_for_start().await;
            if let Some(key) = onion::key_of(peer.ip()) {
                return self.client.connect((key.name().as_str(), peer.port())).await.map_err(io::Error::other);
            }
            if onion::is_stand_in(peer.ip()) {
                return Err(io::Error::other("an onion peer whose key is not known"));
            }
            self.client.connect((peer.ip().to_string(), peer.port())).await.map_err(io::Error::other)
        }

        /// Opens a connection to a server by name through the Tor network. The relay the connection
        /// leaves Tor through looks the name up.
        pub async fn connect_by_name(&self, host: &str, port: u16) -> io::Result<DataStream> {
            self.client.connect((host, port)).await.map_err(io::Error::other)
        }

        /// The addresses of `name`, asked through the Tor network: the relay the question leaves
        /// Tor through looks the name up
        pub async fn lookup(&self, name: &str) -> io::Result<Vec<IpAddr>> {
            self.client.resolve(name).await.map_err(io::Error::other)
        }
    }

    /// Runs the node's onion service: makes it known to the process (`onion::own`, which the
    /// node tells its peers), and carries every connection that arrives for `port` to `listener`
    fn serve_onion(client: &Client, port: u16, listener: SocketAddr) -> io::Result<Arc<RunningOnionService>> {
        let nickname = SERVICE_NAME.parse().map_err(io::Error::other)?;
        let config = OnionServiceConfigBuilder::default().nickname(nickname).build().map_err(io::Error::other)?;
        let (service, requests) =
            client.launch_onion_service(config).map_err(io::Error::other)?.ok_or_else(|| io::Error::other("the service is turned off"))?;
        let address = service.onion_address().ok_or_else(|| io::Error::other("the service has no key"))?;
        let key = OnionKey(address.into());
        onion::set_own(Some((key, port)));
        info!("Tor: this node takes connections as the onion service {}. Its peers are told that name, not the machine's address.", key.name());
        let carried = Arc::new(Semaphore::new(CARRIED_AT_MOST));
        tokio::spawn(async move {
            let mut streams = Box::pin(handle_rend_requests(requests));
            while let Some(request) = streams.next().await {
                // Only the node's port is answered
                let wanted = matches!(request.request(), IncomingStreamRequest::Begin(begin) if begin.port() == port);
                let Ok(permit) = carried.clone().try_acquire_owned() else {
                    let _ = request.shutdown_circuit();
                    continue;
                };
                if !wanted {
                    let _ = request.shutdown_circuit();
                    continue;
                }
                tokio::spawn(async move {
                    let _permit = permit;
                    let Ok(mut outside) = request.accept(Connected::new_empty()).await else { return };
                    let Ok(mut inside) = tokio::net::TcpStream::connect(listener).await else { return };
                    let _ = inside.set_nodelay(true);
                    let _ = tokio::io::copy_bidirectional(&mut outside, &mut inside).await;
                });
            }
        });
        Ok(service)
    }
}

#[cfg(all(test, feature = "tor"))]
mod tor_tests {
    use super::tor::Tor;
    use std::{net::ToSocketAddrs, time::Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Joins the real Tor network and talks to a public web server through it, and prints how long
    /// each step takes. It needs the internet, so it is run by name:
    /// `cargo test --release -p kaspa-p2p-lib --features tor through_the_real_tor_network -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs the internet"]
    async fn through_the_real_tor_network() {
        const HOST: &str = "example.com";
        let dir = std::env::temp_dir().join(format!("dahba-tor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // Peers are plain addresses, so the name is looked up here and Tor is given the address
        let target = (HOST, 80).to_socket_addrs().unwrap().find(|address| address.is_ipv4()).expect("an address for the test server");

        let started = Instant::now();
        let tor = Tor::start(&dir, None).unwrap();
        let mut stream = tor.connect(target).await.expect("a connection through Tor");
        println!("joining Tor from nothing and opening the first connection: {:.1} s", started.elapsed().as_secs_f64());

        // Questions and answers over the open connection, as two nodes exchange messages
        let request = format!("HEAD / HTTP/1.1\r\nHost: {HOST}\r\nConnection: keep-alive\r\n\r\n");
        let mut round_trips = vec![];
        for _ in 0..8 {
            let asked = Instant::now();
            stream.write_all(request.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
            let mut answer = Vec::new();
            let mut buffer = [0u8; 2048];
            while !answer.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = stream.read(&mut buffer).await.unwrap();
                assert!(read > 0, "the server closed the connection");
                answer.extend_from_slice(&buffer[..read]);
            }
            assert!(answer.starts_with(b"HTTP/1.1 "), "{}", String::from_utf8_lossy(&answer));
            round_trips.push(asked.elapsed().as_secs_f64());
        }
        round_trips.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "a question and its answer over the open connection: {:.0} ms at best, {:.0} ms in the middle, {:.0} ms at worst",
            round_trips[0] * 1000.0,
            round_trips[round_trips.len() / 2] * 1000.0,
            round_trips[round_trips.len() - 1] * 1000.0
        );

        // New connections once Tor is running, as a node opens them to further peers
        let mut opens = vec![];
        for _ in 0..4 {
            let asked = Instant::now();
            tor.connect(target).await.expect("another connection through Tor");
            opens.push(asked.elapsed().as_secs_f64());
        }
        println!(
            "opening another connection: {:?} s",
            opens.iter().map(|seconds| (seconds * 100.0).round() / 100.0).collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A node behind Tor takes a connection as an onion service: one Tor runs the service and hands
    /// what arrives to a listener on this machine, another reaches it by the address that stands
    /// in for it. It needs the internet, so it is run by name:
    /// `cargo test --release -p kaspa-p2p-lib --features tor an_onion_service_is_reached -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs the internet"]
    async fn an_onion_service_is_reached_through_the_real_tor_network() {
        use kaspa_utils::onion;
        use std::{net::SocketAddr, time::Duration};
        const PORT: u16 = 26111;
        let dir = std::env::temp_dir().join(format!("dahba-onion-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // The node's own listener, which sends back what it is sent
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let local = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (mut from, mut to) = stream.split();
                    let _ = tokio::io::copy(&mut from, &mut to).await;
                });
            }
        });

        let started = Instant::now();
        let _serving = Tor::start(&dir.join("serving"), Some((PORT, local))).unwrap();
        let dialing = Tor::start(&dir.join("dialing"), None).unwrap();
        let (key, port) = loop {
            if let Some(own) = onion::own() {
                break own;
            }
            assert!(started.elapsed() < Duration::from_secs(120), "no onion service was started");
            tokio::time::sleep(Duration::from_millis(200)).await;
        };
        assert_eq!(port, PORT);
        println!("the onion service {} was started after {:.1} s", key.name(), started.elapsed().as_secs_f64());

        // The service is found by others some seconds after it starts
        let peer = SocketAddr::new(onion::remember(key).unwrap().0, port);
        let mut stream = loop {
            match dialing.connect(peer).await {
                Ok(stream) => break stream,
                Err(err) => {
                    assert!(started.elapsed() < Duration::from_secs(180), "the service was not reached: {err}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        };
        println!("reached {:.1} s after the start", started.elapsed().as_secs_f64());
        let asked = Instant::now();
        stream.write_all(b"dahba").await.unwrap();
        stream.flush().await.unwrap();
        let mut answer = [0u8; 5];
        stream.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"dahba");
        println!("a question and its answer: {:.0} ms", asked.elapsed().as_secs_f64() * 1000.0);

        // Only the node's port is answered
        let other = match dialing.connect(SocketAddr::new(peer.ip(), 80)).await {
            Err(_) => true,
            Ok(mut stream) => {
                let _ = stream.write_all(b"dahba").await;
                let _ = stream.flush().await;
                !matches!(tokio::time::timeout(Duration::from_secs(20), stream.read_exact(&mut answer)).await, Ok(Ok(_)))
            }
        };
        assert!(other, "another port was answered");

        // An address in the onion range whose key is not known is nobody's
        let nobody = SocketAddr::new(onion::OnionKey([9; 32]).stand_in().0, port);
        assert!(dialing.connect(nobody).await.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A seed name is asked through Tor: the answer comes back from the relay the question left
    /// Tor through, and this machine looks nothing up. Needs the internet, so it is run by name:
    /// `cargo test --release -p kaspa-p2p-lib --features tor a_name_is_looked_up_through_tor -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "needs the internet"]
    async fn a_name_is_looked_up_through_tor() {
        let name = std::env::var("DAHBA_SEED_NAME").unwrap_or_else(|_| "example.com".to_string());
        let dir = std::env::temp_dir().join(format!("dahba-tor-lookup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let outbound = super::Outbound::Tor(Tor::start(&dir, None).unwrap());
        let started = Instant::now();
        let addresses = outbound.lookup(&name, 26111).await.expect("an answer through Tor");
        println!("{name} through Tor in {:.1} s: {addresses:?}", started.elapsed().as_secs_f64());
        assert!(!addresses.is_empty());
        assert!(addresses.iter().all(|address| address.port() == 26111));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::Outbound;

    #[tokio::test]
    async fn a_name_gives_addresses_on_the_asked_port() {
        let addresses = Outbound::Direct.lookup("localhost", 26111).await.unwrap();
        assert!(!addresses.is_empty());
        assert!(addresses.iter().all(|address| address.ip().is_loopback() && address.port() == 26111));
    }

    /// A plain proxy is not asked: the question would have to go out from this machine instead
    #[tokio::test]
    async fn nothing_is_looked_up_through_a_plain_proxy() {
        assert!(Outbound::Socks5("127.0.0.1:9".parse().unwrap()).lookup("localhost", 26111).await.is_err());
    }
}
