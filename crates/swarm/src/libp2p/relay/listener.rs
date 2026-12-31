// Swarm::listeners() flattens all listeners and loses their IDs. Track only events
// from the listener we opened, including all its valid, unexpired addresses.
use super::{ListenerId, Protocol, RelayEndpoint, State, SwarmControl};
use crate::{ConnectionDirection, SwarmAsyncCall};
use anyhow::{Result, ensure};
use libp2p::{Multiaddr, PeerId, swarm::ConnectionId};
use std::collections::HashSet;

pub(super) struct RelayListener {
    pub(super) id: ListenerId,
    carrier: ConnectionId,
    pub(super) addresses: HashSet<Multiaddr>,
}

impl RelayEndpoint {
    fn accepts(&self, address: &Multiaddr, local: PeerId) -> bool {
        let mut expected = self.addr.iter();
        let mut actual = address.iter();
        // Only the initial DNS host may be replaced. Keep the port, transport,
        // relay identity, circuit boundary and destination exactly as requested.
        let host_matches = match (expected.next(), actual.next()) {
            (Some(Protocol::Dns(_) | Protocol::Dns4(_)), Some(Protocol::Ip4(_)))
            | (Some(Protocol::Dns(_) | Protocol::Dns6(_)), Some(Protocol::Ip6(_))) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        };
        if !host_matches {
            return false;
        }
        // /wss and /tls/ws are equivalent on the wire. Consume the exact
        // TCP port and secure suffix on both sides, never a bare /ws.
        if self.transport_kind() == Some(super::RelayTransportKind::Wss) {
            fn secure<'a>(parts: &mut impl Iterator<Item = Protocol<'a>>) -> bool {
                match parts.next() {
                    Some(Protocol::Wss(path)) => path == "/",
                    Some(Protocol::Tls) => {
                        matches!(parts.next(), Some(Protocol::Ws(path)) if path == "/")
                    }
                    _ => false,
                }
            }
            if actual.next() != expected.next() || !secure(&mut expected) || !secure(&mut actual) {
                return false;
            }
        }
        actual.eq(expected.chain([Protocol::P2pCircuit, Protocol::P2p(local)]))
    }

    pub(super) fn add_address(
        &self,
        state: &State,
        id: ListenerId,
        address: &Multiaddr,
        local: PeerId,
    ) {
        let mut slot = self.listener.lock();
        let Some(listener) = slot.as_mut().filter(|l| l.id == id) else {
            return;
        };
        if self.accepts(address, local) && listener.addresses.insert(address.clone()) {
            state.record_relay_listener_check(self.addr(), true);
        }
    }

    pub(super) fn expire_address(
        &self,
        state: &State,
        id: ListenerId,
        address: &Multiaddr,
    ) -> bool {
        let mut slot = self.listener.lock();
        let Some(listener) = slot.as_mut().filter(|l| l.id == id) else {
            return false;
        };
        if listener.addresses.remove(address) && listener.addresses.is_empty() {
            state.record_relay_listener_check(self.addr(), false);
            return true;
        }
        false
    }

    pub(super) fn owns_carrier(&self, carrier: ConnectionId) -> bool {
        self.listener
            .lock()
            .as_ref()
            .is_some_and(|l| l.carrier == carrier)
    }

    pub(super) fn has_listener(&self) -> bool {
        self.listener
            .lock()
            .as_ref()
            .is_some_and(|l| !l.addresses.is_empty())
    }

    pub(super) fn forget_listener(&self, state: &State, id: ListenerId) -> bool {
        let mut slot = self.listener.lock();
        if slot.as_ref().is_some_and(|l| l.id == id) {
            *slot = None;
            state.record_relay_listener_check(self.addr(), false);
            return true;
        }
        false
    }

    pub(super) fn cancel_carrier_listener(&self, control: &SwarmControl, carrier: ConnectionId) {
        let id = self
            .listener
            .lock()
            .as_ref()
            .filter(|l| l.carrier == carrier)
            .map(|l| l.id);
        if let Some(id) = id {
            self.cancel_listener(control, id);
        }
    }

    pub(super) fn cancel_listener(&self, control: &SwarmControl, id: ListenerId) {
        if self.forget_listener(control.state(), id) {
            // Cleanup must also work from Drop, without a runtime or another task.
            let (response, _) = async_result::AsyncResult::new_split();
            let _ = control.send(SwarmAsyncCall::new(
                Box::new(move |swarm| Box::new(swarm.remove_listener(id))),
                response,
            ));
        }
    }
}

// Construct inside the swarm command: cancellation before the caller receives
// the result must still remove the just-created listener.
pub(super) struct PendingListener {
    control: SwarmControl,
    endpoint: RelayEndpoint,
    id: ListenerId,
    committed: bool,
}

impl PendingListener {
    pub(super) async fn start(control: &SwarmControl, endpoint: &RelayEndpoint) -> Result<Self> {
        let owner = control.clone();
        let endpoint = endpoint.clone();
        control
            .invoke_swarm(move |swarm| {
                let peer = endpoint
                    .peer_id()
                    .ok_or_else(|| anyhow::anyhow!("Missing relay peer"))?;
                let mut slot = endpoint.listener.lock();
                ensure!(slot.is_none(), "Relay listener already exists");
                // libp2p-relay 0.21 uses the first direct connection for this peer.
                // A parallel connection on another transport cannot prove readiness.
                let carrier = owner
                    .state()
                    .first_direct_connection(peer)
                    .ok_or_else(|| anyhow::anyhow!("Relay disconnected before reservation"))?;
                ensure!(
                    matches!(carrier.direction, ConnectionDirection::Outbound)
                        && carrier.multiaddr() == endpoint.addr()
                        && endpoint.matches_transport(carrier.multiaddr()),
                    "Relay carrier does not match {}",
                    endpoint.addr()
                );
                let id = swarm.listen_on(endpoint.addr.clone().with(Protocol::P2pCircuit))?;
                *slot = Some(RelayListener {
                    id,
                    carrier: carrier.connection_id,
                    addresses: HashSet::new(),
                });
                drop(slot);
                Ok(Self {
                    control: owner,
                    endpoint,
                    id,
                    committed: false,
                })
            })
            .await?
    }

    pub(super) fn ready(&self) -> Result<bool> {
        let slot = self.endpoint.listener.lock();
        ensure!(
            slot.as_ref().is_some_and(|l| l.id == self.id),
            "Relay listener closed"
        );
        Ok(self
            .control
            .state()
            .relay_endpoint_ready(self.endpoint.addr()))
    }

    pub(super) fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for PendingListener {
    fn drop(&mut self) {
        if !self.committed {
            self.endpoint.cancel_listener(&self.control, self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_host_can_change_and_only_within_the_dns_family() {
        let relay = PeerId::random();
        let local = PeerId::random();
        let endpoint = |host: &str| {
            RelayEndpoint::new(
                format!("/{host}/udp/4001/quic-v1/p2p/{relay}")
                    .parse()
                    .unwrap(),
            )
        };
        let advertised = |addr: &str, peer: PeerId| -> Multiaddr {
            format!("/{addr}/p2p/{peer}/p2p-circuit/p2p/{local}")
                .parse()
                .unwrap()
        };
        let ipv4 = "ip4/192.0.2.1/udp/4001/quic-v1";
        let a = advertised(ipv4, relay);
        let b = advertised("ip6/::1/udp/4001/quic-v1", relay);
        let dns = endpoint("dns4/relay.test");
        assert!(dns.accepts(&a, local));
        assert!(!dns.accepts(&b, local));
        assert!(endpoint("dns6/relay.test").accepts(&b, local));
        assert!(endpoint("dns/relay.test").accepts(&a, local));
        assert!(endpoint("dns/relay.test").accepts(&b, local));
        assert!(endpoint("ip4/192.0.2.1").accepts(&a, local));
        assert!(!endpoint("ip4/192.0.2.2").accepts(&a, local));
        assert!(!dns.accepts(&a, PeerId::random()));
        assert!(!dns.accepts(&advertised(ipv4, PeerId::random()), local));
        assert!(!dns.accepts(&a.with(Protocol::P2pCircuit), local));
        for wrong in [
            "ip4/192.0.2.1/tcp/4001",
            "ip4/192.0.2.1/udp/4002/quic-v1",
            "ip4/192.0.2.1/udp/4001",
            "dns4/other.test/udp/4001/quic-v1",
        ] {
            assert!(!dns.accepts(&advertised(wrong, relay), local));
        }
    }

    #[test]
    fn secure_listener_never_adopts_a_plain_or_different_relay() {
        let relay = PeerId::random();
        let local = PeerId::random();
        let addr = |host: &str, suffix: &str, peer| -> Multiaddr {
            format!("/dns/{host}/tcp/443{suffix}/p2p/{peer}")
                .parse()
                .unwrap()
        };
        let circuit = |host, suffix, peer| {
            addr(host, suffix, peer)
                .with(Protocol::P2pCircuit)
                .with(Protocol::P2p(local))
        };
        for suffix in ["/wss", "/tls/ws"] {
            let ep = RelayEndpoint::new(addr("relay.test", suffix, relay));
            for secure in ["/wss", "/tls/ws"] {
                assert!(ep.accepts(&circuit("relay.test", secure, relay), local));
            }
            for plain in ["", "/ws"] {
                assert!(!ep.accepts(&circuit("relay.test", plain, relay), local));
            }
            assert!(!ep.accepts(&circuit("other.test", suffix, relay), local));
            assert!(!ep.accepts(&circuit("relay.test", suffix, PeerId::random()), local));
        }
    }

    #[test]
    fn listener_events_are_scoped_to_the_owner_and_last_live_address() {
        let relay = PeerId::random();
        let local = PeerId::random();
        let endpoint = RelayEndpoint::new(
            format!("/dns4/relay.test/tcp/1234/p2p/{relay}")
                .parse()
                .unwrap(),
        );
        let state = State::default();
        let carrier = ConnectionId::new_unchecked(1);
        state.register_relay_endpoint(endpoint.addr.clone());
        state.record_relay_connection_established(relay, carrier, endpoint.addr());
        let id = ListenerId::next();
        let stale = ListenerId::next();
        *endpoint.listener.lock() = Some(RelayListener {
            id,
            carrier,
            addresses: HashSet::new(),
        });
        let addr = |n: u8| -> Multiaddr {
            format!("/ip4/192.0.2.{n}/tcp/1234/p2p/{relay}/p2p-circuit/p2p/{local}")
                .parse()
                .unwrap()
        };
        endpoint.add_address(&state, stale, &addr(1), local);
        assert!(!state.relay_peer_ready(relay));
        for n in [1, 2, 2] {
            endpoint.add_address(&state, id, &addr(n), local);
        }
        assert!(!endpoint.expire_address(&state, stale, &addr(1)));
        assert!(!endpoint.forget_listener(&state, stale));
        assert!(!endpoint.expire_address(&state, id, &addr(2)));
        assert!(state.relay_peer_ready(relay));
        assert!(endpoint.expire_address(&state, id, &addr(1)));
        assert!(!state.relay_peer_ready(relay));
        assert!(endpoint.forget_listener(&state, id));
        endpoint.add_address(&state, id, &addr(1), local);
        assert!(!state.relay_peer_ready(relay));
    }
}
