use std::sync::Arc;

use kaspa_addressmanager::NetAddress;
use kaspa_connectionmanager::ConnectionManager;
use kaspa_core::{
    task::service::{AsyncService, AsyncServiceFuture},
    trace,
};
use kaspa_p2p_lib::{Adaptor, OutboundChoice};
use kaspa_utils::triggers::SingleTrigger;
use kaspa_utils_tower::counters::TowerConnectionCounters;

use crate::flow_context::FlowContext;

const P2P_CORE_SERVICE: &str = "p2p-service";

pub struct P2pService {
    flow_context: Arc<FlowContext>,
    connect_peers: Vec<NetAddress>,
    add_peers: Vec<NetAddress>,
    listen: NetAddress,
    outbound_target: usize,
    inbound_limit: usize,
    dns_seeders: &'static [&'static str],
    default_port: u16,
    shutdown: SingleTrigger,
    counters: Arc<TowerConnectionCounters>,
    /// How peers are reached: directly, or through a proxy or Tor so that they do not see this node's address
    outbound: OutboundChoice,
}

impl P2pService {
    pub fn new(
        flow_context: Arc<FlowContext>,
        connect_peers: Vec<NetAddress>,
        add_peers: Vec<NetAddress>,
        listen: NetAddress,
        outbound_target: usize,
        inbound_limit: usize,
        dns_seeders: &'static [&'static str],
        default_port: u16,
        counters: Arc<TowerConnectionCounters>,
    ) -> Self {
        Self {
            flow_context,
            connect_peers,
            add_peers,
            shutdown: SingleTrigger::default(),
            listen,
            outbound_target,
            inbound_limit,
            dns_seeders,
            default_port,
            counters,
            outbound: OutboundChoice::Direct,
        }
    }

    /// Makes the node reach its peers through a proxy or Tor. It then takes no connections at its
    /// own address, whatever its inbound limit says: a peer connecting in would see that address.
    /// With Tor inside the node and an inbound limit above zero it takes them as a Tor onion
    /// service instead, which shows no address of the machine.
    pub fn with_outbound(mut self, outbound: OutboundChoice) -> Self {
        self.outbound = outbound;
        self
    }
}

/// An address of this machine alone with a port nothing listens on
fn free_local_address() -> Option<std::net::SocketAddr> {
    std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).and_then(|listener| listener.local_addr()).ok()
}

impl AsyncService for P2pService {
    fn ident(self: Arc<Self>) -> &'static str {
        P2P_CORE_SERVICE
    }

    fn start(self: Arc<Self>) -> AsyncServiceFuture {
        trace!("{} starting", P2P_CORE_SERVICE);

        // Prepare a shutdown signal receiver
        let shutdown_signal = self.shutdown.listener.clone();

        // An app starts a node again in the same process when its network is changed: the onion
        // service of the node before is not this node's
        kaspa_utils::onion::set_own(None);

        let p2p_adaptor = if self.outbound.is_private() {
            // Never fall back to plain connections: a node asked to hide its address either does or does not run
            // What arrives at the onion service is handed to a server of the node that only this machine reaches
            let listener = (self.inbound_limit > 0 && self.outbound.runs_tor()).then(free_local_address).flatten();
            let outbound = self
                .outbound
                .start_serving(listener.map(|listener| (self.default_port, listener)))
                .unwrap_or_else(|err| panic!("cannot reach peers through {:?}: {err}", self.outbound));
            match listener {
                Some(listener) => Adaptor::bidirectional_via(
                    listener.into(),
                    self.flow_context.hub().clone(),
                    self.flow_context.clone(),
                    self.counters.clone(),
                    outbound,
                )
                .unwrap(),
                None => {
                    Adaptor::client_only_via(self.flow_context.hub().clone(), self.flow_context.clone(), self.counters.clone(), outbound)
                }
            }
        } else if self.inbound_limit == 0 {
            Adaptor::client_only(self.flow_context.hub().clone(), self.flow_context.clone(), self.counters.clone())
        } else {
            Adaptor::bidirectional(self.listen, self.flow_context.hub().clone(), self.flow_context.clone(), self.counters.clone())
                .unwrap()
        };
        let connection_manager = ConnectionManager::new(
            p2p_adaptor.clone(),
            self.outbound_target,
            self.inbound_limit,
            self.dns_seeders,
            self.default_port,
            self.flow_context.address_manager.clone(),
        );

        self.flow_context.set_connection_manager(connection_manager.clone());
        self.flow_context.start_async_services();

        // Launch the service and wait for a shutdown signal
        Box::pin(async move {
            for peer_address in self.connect_peers.iter().cloned().chain(self.add_peers.iter().cloned()) {
                connection_manager.add_connection_request(peer_address.into(), true).await;
            }

            // Keep the P2P server running until a service shutdown signal is received
            shutdown_signal.await;
            // Important for cleanup of the P2P adaptor since we have a reference cycle:
            // flow ctx -> conn manager -> p2p adaptor -> flow ctx (as ConnectionInitializer)
            self.flow_context.drop_connection_manager();
            p2p_adaptor.terminate_all_peers().await;
            connection_manager.stop().await;
            Ok(())
        })
    }

    fn signal_exit(self: Arc<Self>) {
        trace!("sending an exit signal to {}", P2P_CORE_SERVICE);
        self.shutdown.trigger.trigger();
    }

    fn stop(self: Arc<Self>) -> AsyncServiceFuture {
        Box::pin(async move {
            trace!("{} stopped", P2P_CORE_SERVICE);
            Ok(())
        })
    }
}
