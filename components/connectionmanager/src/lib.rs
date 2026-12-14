use std::{
    cmp::min,
    collections::{HashMap, HashSet},
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use duration_string::DurationString;
use futures_util::future::join_all;
use itertools::Itertools;
use kaspa_addressmanager::{AddressManager, NetAddress};
use kaspa_core::{debug, info, warn};
use kaspa_p2p_lib::{ConnectionError, Peer, common::ProtocolError};
use kaspa_utils::{onion, triggers::SingleTrigger};
use parking_lot::Mutex as ParkingLotMutex;
use rand::{seq::SliceRandom, thread_rng};
use tokio::{
    select,
    sync::{
        Mutex as TokioMutex,
        mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    },
    time::{MissedTickBehavior, interval},
};

/// How long a node that has a peer waits before it asks for the seed names again
const DNS_SEED_AGAIN_WHEN_CONNECTED: Duration = Duration::from_secs(10 * 60);

/// How long a node waits before it tries a node to stay with again when that node is at an
/// address of this machine: the end of a tunnel, or a node beside this one. A try there costs
/// nothing and reaches nobody else, and the other end is back within seconds of a computer
/// waking up or a tunnel being made again. The waits for other addresses grow to eight minutes,
/// which a node with this one peer would spend without the network.
const ON_THIS_MACHINE_AGAIN_AFTER: Duration = Duration::from_secs(3);

pub struct ConnectionManager {
    p2p_adaptor: Arc<kaspa_p2p_lib::Adaptor>,
    outbound_target: usize,
    inbound_limit: usize,
    dns_seeders: &'static [&'static str],
    /// When the seed names were last asked
    last_dns_seed: ParkingLotMutex<Option<Instant>>,
    default_port: u16,
    address_manager: Arc<ParkingLotMutex<AddressManager>>,
    connection_requests: TokioMutex<HashMap<SocketAddr, ConnectionRequest>>,
    force_next_iteration: UnboundedSender<()>,
    /// Whether a look at the connections is already due in `ON_THIS_MACHINE_AGAIN_AFTER`
    looks_again_soon: AtomicBool,
    shutdown_signal: SingleTrigger,
}

#[derive(Clone, Debug)]
struct ConnectionRequest {
    next_attempt: SystemTime,
    is_permanent: bool,
    attempts: u32,
}

impl ConnectionRequest {
    fn new(is_permanent: bool) -> Self {
        Self { next_attempt: SystemTime::now(), is_permanent, attempts: 0 }
    }
}

impl ConnectionManager {
    pub fn new(
        p2p_adaptor: Arc<kaspa_p2p_lib::Adaptor>,
        outbound_target: usize,
        inbound_limit: usize,
        dns_seeders: &'static [&'static str],
        default_port: u16,
        address_manager: Arc<ParkingLotMutex<AddressManager>>,
    ) -> Arc<Self> {
        let (tx, rx) = unbounded_channel::<()>();
        let manager = Arc::new(Self {
            p2p_adaptor,
            outbound_target,
            inbound_limit,
            address_manager,
            connection_requests: Default::default(),
            force_next_iteration: tx,
            looks_again_soon: AtomicBool::new(false),
            shutdown_signal: SingleTrigger::new(),
            dns_seeders,
            last_dns_seed: Default::default(),
            default_port,
        });
        manager.clone().start_event_loop(rx);
        // Fire-and-forget wakeup: if the event loop is already gone the wakeup is moot, so ignore
        // a send error rather than panicking (the receiver is dropped on shutdown).
        let _ = manager.force_next_iteration.send(());
        manager
    }

    fn start_event_loop(self: Arc<Self>, mut rx: UnboundedReceiver<()>) {
        let mut ticker = interval(Duration::from_secs(30));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tokio::spawn(async move {
            loop {
                if self.shutdown_signal.trigger.is_triggered() {
                    break;
                }
                select! {
                    _ = rx.recv() => self.clone().handle_event().await,
                    _ = ticker.tick() => self.clone().handle_event().await,
                    _ = self.shutdown_signal.listener.clone() => break,
                }
            }
            debug!("Connection manager event loop exiting");
        });
    }

    async fn handle_event(self: Arc<Self>) {
        debug!("Starting connection loop iteration");
        let peers = self.p2p_adaptor.active_peers();
        let peer_by_address: HashMap<SocketAddr, Peer> = peers.into_iter().map(|peer| (peer.net_address(), peer)).collect();

        self.end_second_onion_connections(&peer_by_address).await;
        self.handle_connection_requests(&peer_by_address).await;
        self.handle_outbound_connections(&peer_by_address).await;
        self.handle_inbound_connections(&peer_by_address).await;
    }

    pub async fn add_connection_request(&self, address: SocketAddr, is_permanent: bool) {
        // If the request already exists, it resets the attempts count and overrides the `is_permanent` setting.
        self.connection_requests.lock().await.insert(address, ConnectionRequest::new(is_permanent));
        // Force the next iteration of the connection loop. This is a fire-and-forget wakeup, so if
        // the event loop receiver was already dropped (e.g. during shutdown) the send is a no-op
        // rather than a panic. add_connection_request is reachable from the AddPeer RPC handler,
        // which can race with shutdown.
        let _ = self.force_next_iteration.send(());
    }

    pub async fn stop(&self) {
        self.shutdown_signal.trigger.trigger()
    }

    async fn handle_connection_requests(self: &Arc<Self>, peer_by_address: &HashMap<SocketAddr, Peer>) {
        let mut requests = self.connection_requests.lock().await;
        let mut new_requests = HashMap::with_capacity(requests.len());
        for (address, request) in requests.iter() {
            let address = *address;
            let request = request.clone();
            let is_connected = peer_by_address.contains_key(&address);
            if is_connected && !request.is_permanent {
                // The peer is connected and the request is not permanent - no need to keep the request
                continue;
            }

            if !is_connected && request.next_attempt <= SystemTime::now() {
                debug!("Connecting to peer request {}", address);
                match self.p2p_adaptor.connect_peer(address.to_string()).await {
                    Err(err) => {
                        debug!("Failed connecting to peer request: {}, {}", address, err);
                        if request.is_permanent {
                            const MAX_ACCOUNTABLE_ATTEMPTS: u32 = 4;

                            #[allow(clippy::arithmetic_side_effects, reason = "`retry_duration <= 30 * 2^4 = 480 seconds`.")]
                            let retry_duration = if address.ip().is_loopback() {
                                ON_THIS_MACHINE_AGAIN_AFTER
                            } else {
                                Duration::from_secs(30u64 * 2u64.pow(min(request.attempts, MAX_ACCOUNTABLE_ATTEMPTS)))
                            };
                            debug!("Will retry peer request {} in {}", address, DurationString::from(retry_duration));
                            #[allow(clippy::arithmetic_side_effects, reason = "`retry_duration` is small enough.")]
                            let next_attempt = SystemTime::now() + retry_duration;
                            let attempts = request.attempts.saturating_add(1);
                            new_requests.insert(address, ConnectionRequest { next_attempt, attempts, is_permanent: true });
                        }
                    }
                    Ok(_) if request.is_permanent => {
                        // Permanent requests are kept forever
                        new_requests.insert(address, ConnectionRequest::new(true));
                    }
                    Ok(_) => {}
                }
            } else {
                new_requests.insert(address, request);
            }
        }

        // A node to stay with at an address of this machine is looked at every few seconds, not
        // at the loop's own half minute: a connection that broke is then noticed and made again
        // within seconds
        let on_this_machine = new_requests.iter().any(|(address, request)| request.is_permanent && address.ip().is_loopback());
        *requests = new_requests;
        drop(requests);
        if on_this_machine {
            self.look_again_soon();
        }
    }

    /// Has the loop look at the connections once more in `ON_THIS_MACHINE_AGAIN_AFTER`. One such
    /// look is due at a time, however often this is asked.
    fn look_again_soon(self: &Arc<Self>) {
        if self.looks_again_soon.swap(true, Ordering::AcqRel) {
            return;
        }
        let manager = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ON_THIS_MACHINE_AGAIN_AFTER).await;
            manager.looks_again_soon.store(false, Ordering::Release);
            // The loop is gone when the node stops: nobody is left to look
            let _ = manager.force_next_iteration.send(());
        });
    }

    async fn handle_outbound_connections(self: &Arc<Self>, peer_by_address: &HashMap<SocketAddr, Peer>) {
        let active_outbound: HashSet<kaspa_addressmanager::NetAddress> =
            peer_by_address.values().filter(|peer| peer.is_outbound()).map(|peer| peer.net_address().into()).collect();

        let Some(mut missing_connections) = self.outbound_target.checked_sub(active_outbound.len()) else {
            return;
        };

        if missing_connections == 0 {
            return;
        }

        // Peers that are Tor onion services: a node on the open internet keeps their addresses to
        // pass on and connects to none. A node behind Tor gives them half of its connections at
        // most: the rest stays for the open nodes, which are many times faster.
        let reaches_onions = self.p2p_adaptor.reaches_onions();
        let onions_at_most = self.outbound_target / 2;
        let mut onions = active_outbound.iter().filter(|address| onion::is_stand_in(address.ip.0)).count();

        // A peer that connected to this node through Tor and told of its own onion service is a
        // peer already: no second connection is made to it
        let connected_onions: HashSet<IpAddr> = peer_by_address.values().filter_map(|peer| peer.properties().onion).collect();

        let mut addr_iter = self.address_manager.lock().iterate_prioritized_random_addresses(active_outbound);
        let mut progressing = true;
        let mut connecting = true;
        while connecting && missing_connections > 0 {
            if self.shutdown_signal.trigger.is_triggered() {
                return;
            }
            let mut addrs_to_connect = Vec::with_capacity(missing_connections);
            let mut jobs = Vec::with_capacity(missing_connections);
            for _ in 0..missing_connections {
                let Some(net_addr) =
                    addr_iter.find(|address| {
                        !onion::is_stand_in(address.ip.0)
                            || (reaches_onions && onions < onions_at_most && !connected_onions.contains(&address.ip.0))
                    })
                else {
                    connecting = false;
                    break;
                };
                if onion::is_stand_in(net_addr.ip.0) {
                    onions = onions.saturating_add(1);
                }
                let socket_addr = SocketAddr::new(net_addr.ip.into(), net_addr.port).to_string();
                debug!("Connecting to {}", &socket_addr);
                addrs_to_connect.push(net_addr);
                jobs.push(self.p2p_adaptor.connect_peer(socket_addr.clone()));
            }

            #[allow(clippy::arithmetic_side_effects, reason = "`missing_connections <= self.outbound_target`")]
            let outgoing = self.outbound_target - missing_connections;
            if progressing && !jobs.is_empty() {
                // Log only if progress was made
                info!(
                    "Connection manager: has {}/{} outgoing P2P connections, trying to obtain {} additional connection(s)...",
                    outgoing,
                    self.outbound_target,
                    jobs.len(),
                );
                progressing = false;
            } else {
                debug!(
                    "Connection manager: outgoing: {}/{} , connecting: {}, iterator: {}",
                    outgoing,
                    self.outbound_target,
                    jobs.len(),
                    addr_iter.len(),
                );
            }
            for (res, net_addr) in (join_all(jobs).await).into_iter().zip(addrs_to_connect) {
                match res {
                    Ok(_) => {
                        self.address_manager.lock().mark_connection_success(net_addr);
                        #[allow(clippy::arithmetic_side_effects, reason = "We checked above that `missing_connections > 0`.")]
                        {
                            missing_connections -= 1;
                        }
                        progressing = true;
                    }
                    Err(ConnectionError::ProtocolError(ProtocolError::PeerAlreadyExists(_))) => {
                        // We avoid marking the existing connection as connection failure
                        debug!("Failed connecting to {:?}, peer already exists", net_addr);
                        if onion::is_stand_in(net_addr.ip.0) {
                            onions = onions.saturating_sub(1);
                        }
                    }
                    Err(err) => {
                        debug!("Failed connecting to {:?}, err: {}", net_addr, err);
                        self.address_manager.lock().mark_connection_failure(net_addr);
                        if onion::is_stand_in(net_addr.ip.0) {
                            onions = onions.saturating_sub(1);
                        }
                    }
                }
            }
        }

        // A young network has fewer nodes that take connections than a node wants peers, so a node
        // stays short of peers for good. While it has one, the names are asked again only now and
        // then: the addresses behind them change rarely, and each asking is a question to the
        // outside (through Tor, for a node that hides).
        let connected = self.outbound_target.saturating_sub(missing_connections) > 0;
        let asked_lately = connected && self.last_dns_seed.lock().is_some_and(|asked| asked.elapsed() < DNS_SEED_AGAIN_WHEN_CONNECTED);
        if missing_connections > 0 && !self.dns_seeders.is_empty() && !asked_lately {
            *self.last_dns_seed.lock() = Some(Instant::now());
            if missing_connections > self.outbound_target / 2 {
                // If we are missing more than half of our target, query all in parallel.
                // This will always be the case on new node start-up and is the most resilient strategy in such a case.
                self.dns_seed_many(self.dns_seeders.len()).await;
            } else {
                // Try to obtain at least twice the number of missing connections
                #[allow(clippy::arithmetic_side_effects, reason = "`missing_connections <= self.outbound_target / 2`")]
                self.dns_seed_with_address_target(2 * missing_connections).await;
            }
        }
    }

    /// Two nodes behind Tor that connected to each other's onion service at the same moment have
    /// two connections. One is ended, the same one on both sides (`onion::own_dial_is_kept`).
    async fn end_second_onion_connections(self: &Arc<Self>, peer_by_address: &HashMap<SocketAddr, Peer>) {
        let through_tor = |peer: &&Peer| onion::is_link(peer.net_address().ip(), peer.is_outbound());
        for made in peer_by_address.values().filter(|peer| peer.is_outbound()).filter(through_tor) {
            for taken in peer_by_address.values().filter(|peer| !peer.is_outbound()).filter(through_tor) {
                if taken.identity() == made.identity() {
                    let ends = if onion::own_dial_is_kept(made.net_address().ip()) { taken } else { made };
                    debug!("Disconnecting from {} because the peer is connected through Tor twice", ends.net_address());
                    self.p2p_adaptor.terminate(ends.key()).await;
                }
            }
        }
    }

    async fn handle_inbound_connections(self: &Arc<Self>, peer_by_address: &HashMap<SocketAddr, Peer>) {
        let active_inbound = peer_by_address.values().filter(|peer| !peer.is_outbound()).collect_vec();
        let active_inbound_len = active_inbound.len();
        let Some(inbounds_to_terminate) = active_inbound_len.checked_sub(self.inbound_limit) else {
            return;
        };
        if inbounds_to_terminate == 0 {
            return;
        }

        let mut futures = Vec::with_capacity(inbounds_to_terminate);
        for peer in active_inbound.choose_multiple(&mut thread_rng(), inbounds_to_terminate) {
            debug!("Disconnecting from {} because we're above the inbound limit", peer.net_address());
            futures.push(self.p2p_adaptor.terminate(peer.key()));
        }
        join_all(futures).await;
    }

    /// Queries DNS seeders in random order, one after the other, until obtaining `min_addresses_to_fetch` addresses
    async fn dns_seed_with_address_target(self: &Arc<Self>, mut min_addresses_to_fetch: usize) {
        let shuffled_dns_seeders = self.dns_seeders.choose_multiple(&mut thread_rng(), self.dns_seeders.len()).copied().collect_vec();
        for seeder in shuffled_dns_seeders {
            // Query seeders sequentially until reaching the desired number of addresses
            let addrs_len = self.dns_seed_single(seeder).await;
            let Some(new_min) = min_addresses_to_fetch.checked_sub(addrs_len) else {
                break;
            };
            if new_min == 0 {
                break;
            }
            min_addresses_to_fetch = new_min;
        }
    }

    /// Queries `num_seeders_to_query` random DNS seeders in parallel
    async fn dns_seed_many(self: &Arc<Self>, num_seeders_to_query: usize) -> usize {
        info!("Querying {} DNS seeders", num_seeders_to_query);
        let shuffled_dns_seeders = self.dns_seeders.choose_multiple(&mut thread_rng(), num_seeders_to_query).copied().collect_vec();
        join_all(shuffled_dns_seeders.into_iter().map(|seeder| self.dns_seed_single(seeder))).await.into_iter().sum()
    }

    /// Query a single DNS seeder and add the obtained addresses to the address manager.
    ///
    /// The name is asked the way the node reaches its peers: a node that hides its address asks
    /// through Tor, and its own machine looks nothing up.
    async fn dns_seed_single(self: &Arc<Self>, seeder: &str) -> usize {
        info!("Querying DNS seeder {}", seeder);
        // Since the DNS lookup protocol doesn't come with a port, we must assume that the default port is used.
        let addrs = match self.p2p_adaptor.lookup(seeder, self.default_port).await {
            Ok(addrs) => addrs,
            Err(e) => {
                warn!("Error connecting to DNS seeder {}: {}", seeder, e);
                return 0;
            }
        };

        let addrs_len = addrs.len();
        info!("Retrieved {} addresses from DNS seeder {}", addrs_len, seeder);
        let mut amgr_lock = self.address_manager.lock();
        for addr in addrs {
            amgr_lock.add_address(NetAddress::new(addr.ip().into(), addr.port()));
        }

        addrs_len
    }

    /// Bans the given IP and disconnects from all the peers with that IP.
    ///
    /// _GO-KASPAD: BanByIP_
    pub async fn ban(&self, ip: IpAddr) {
        if self.ip_has_permanent_connection(ip).await {
            return;
        }
        for peer in self.p2p_adaptor.active_peers() {
            if peer.net_address().ip() == ip {
                self.p2p_adaptor.terminate(peer.key()).await;
            }
        }
        self.address_manager.lock().ban(ip.into());
    }

    /// Returns whether the given address is banned.
    pub async fn is_banned(&self, address: &SocketAddr) -> bool {
        !self.is_permanent(address).await && self.address_manager.lock().is_banned(address.ip().into())
    }

    /// Returns whether the given address is a permanent request.
    pub async fn is_permanent(&self, address: &SocketAddr) -> bool {
        self.connection_requests.lock().await.contains_key(address)
    }

    /// Returns whether the given IP has some permanent request.
    pub async fn ip_has_permanent_connection(&self, ip: IpAddr) -> bool {
        self.connection_requests.lock().await.iter().any(|(address, request)| request.is_permanent && address.ip() == ip)
    }
}
