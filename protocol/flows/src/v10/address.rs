use crate::{flow_context::FlowContext, flow_trait::Flow};
use itertools::Itertools;
use kaspa_addressmanager::NetAddress;
use kaspa_p2p_lib::{
    IncomingRoute, Router,
    common::ProtocolError,
    dequeue, dequeue_with_timeout, make_message,
    pb::{AddressesMessage, RequestAddressesMessage, kaspad_message::Payload},
};
use kaspa_utils::networking::IpAddress;
use rand::seq::SliceRandom;
use std::sync::Arc;

/// The maximum number of addresses that are sent in a single kaspa Addresses message.
const MAX_ADDRESSES_SEND: usize = 1000;

/// The maximum number of addresses that can be received in a single kaspa Addresses response.
/// If a peer exceeds this value we consider it a protocol error.
const MAX_ADDRESSES_RECEIVE: usize = 2500;

pub struct ReceiveAddressesFlow {
    ctx: FlowContext,
    router: Arc<Router>,
    incoming_route: IncomingRoute,
}

#[async_trait::async_trait]
impl Flow for ReceiveAddressesFlow {
    fn router(&self) -> Option<Arc<Router>> {
        Some(self.router.clone())
    }

    async fn start(&mut self) -> Result<(), ProtocolError> {
        self.start_impl().await
    }
}

impl ReceiveAddressesFlow {
    pub fn new(ctx: FlowContext, router: Arc<Router>, incoming_route: IncomingRoute) -> Self {
        Self { ctx, router, incoming_route }
    }

    async fn start_impl(&mut self) -> Result<(), ProtocolError> {
        self.router
            .enqueue(make_message!(
                Payload::RequestAddresses,
                RequestAddressesMessage { include_all_subnetworks: false, subnetwork_id: None }
            ))
            .await?;

        let mut msg = dequeue_with_timeout!(self.incoming_route, Payload::Addresses)?;
        // Peers reached as Tor onion services come in a list of their own
        let onion_list = std::mem::take(&mut msg.onion_list);
        let address_list: Vec<(IpAddress, u16)> = msg.try_into()?;
        let count = address_list.len().saturating_add(onion_list.len());
        if count > MAX_ADDRESSES_RECEIVE {
            return Err(ProtocolError::OtherOwned(format!("address count {} exceeded {}", count, MAX_ADDRESSES_RECEIVE)));
        }
        let mut amgr_lock = self.ctx.address_manager.lock();
        for (ip, port) in address_list {
            amgr_lock.add_address(NetAddress::new(ip, port))
        }
        for (key, port) in onion_list.into_iter().filter_map(kaspa_p2p_lib::convert::messages::onion_address) {
            amgr_lock.add_onion_address(key, port)
        }

        Ok(())
    }
}

pub struct SendAddressesFlow {
    ctx: FlowContext,
    router: Arc<Router>,
    incoming_route: IncomingRoute,
}

#[async_trait::async_trait]
impl Flow for SendAddressesFlow {
    fn router(&self) -> Option<Arc<Router>> {
        Some(self.router.clone())
    }

    async fn start(&mut self) -> Result<(), ProtocolError> {
        self.start_impl().await
    }
}

impl SendAddressesFlow {
    pub fn new(ctx: FlowContext, router: Arc<Router>, incoming_route: IncomingRoute) -> Self {
        Self { ctx, router, incoming_route }
    }

    async fn start_impl(&mut self) -> Result<(), ProtocolError> {
        loop {
            dequeue!(self.incoming_route, Payload::RequestAddresses)?;
            let addresses = self.ctx.address_manager.lock().iterate_addresses().collect_vec();
            let (address_list, onion_list) = addresses_to_send(addresses.choose_multiple(&mut rand::thread_rng(), MAX_ADDRESSES_SEND).copied());
            self.router.enqueue(make_message!(Payload::Addresses, AddressesMessage { address_list, onion_list })).await?;
        }
    }
}

/// The addresses picked for a peer, as they go over the wire: plain ones in one list, and the
/// peers reached as Tor onion services in another, each as its key (the address an onion peer
/// stands in under means nothing outside this node). This node's own onion service goes with
/// them, so that whoever asks can pass it on.
fn addresses_to_send(
    picked: impl Iterator<Item = NetAddress>,
) -> (Vec<kaspa_p2p_lib::pb::NetAddress>, Vec<kaspa_p2p_lib::pb::OnionAddress>) {
    use kaspa_utils::onion;
    let wire = |key: onion::OnionKey, port: u16| kaspa_p2p_lib::pb::OnionAddress { key: key.0.to_vec(), port: port as u32 };
    let (mut plain, mut onions) = (Vec::new(), Vec::new());
    for address in picked {
        if onion::is_stand_in(address.ip.0) {
            if let Some(key) = onion::key_of(address.ip.0) {
                onions.push(wire(key, address.port));
            }
        } else {
            plain.push((address.ip, address.port).into());
        }
    }
    if let Some((key, port)) = onion::own() {
        onions.push(wire(key, port));
    }
    (plain, onions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kaspa_utils::onion::{self, OnionKey};

    /// An onion peer goes over the wire as its key, never as the address it stands in under, and
    /// an address in that range whose key is not known does not go at all
    #[test]
    fn onion_peers_are_sent_as_keys() {
        let key = OnionKey([0x51; 32]);
        let stand_in = onion::remember(key).unwrap();
        let plain: NetAddress = "203.0.113.9:26111".parse().unwrap();
        let unknown = NetAddress::new(OnionKey([0x52; 32]).stand_in(), 26111);
        let (address_list, onion_list) = addresses_to_send([plain, NetAddress::new(stand_in, 26111), unknown].into_iter());
        assert_eq!(address_list.len(), 1);
        assert_eq!(address_list[0].ip, vec![203, 0, 113, 9]);
        assert!(onion_list.iter().any(|sent| sent.key == key.0.to_vec() && sent.port == 26111));
        assert!(!onion_list.iter().any(|sent| sent.key == vec![0x52; 32]));
        // What arrives is read back the same, and one that is not a key or has no port is skipped
        let read = kaspa_p2p_lib::convert::messages::onion_address;
        assert_eq!(read(kaspa_p2p_lib::pb::OnionAddress { key: key.0.to_vec(), port: 26111 }), Some((key, 26111)));
        assert_eq!(read(kaspa_p2p_lib::pb::OnionAddress { key: vec![1; 31], port: 26111 }), None);
        assert_eq!(read(kaspa_p2p_lib::pb::OnionAddress { key: key.0.to_vec(), port: 0 }), None);
        assert_eq!(read(kaspa_p2p_lib::pb::OnionAddress { key: key.0.to_vec(), port: 70_000 }), None);
    }
}
