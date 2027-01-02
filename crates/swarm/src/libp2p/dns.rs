//! Apply DNS authorization to every outbound address, including addresses
//! added by behaviours (Identify, mDNS, DCUtR) after Fungi builds its dial plan.
#[cfg(any(target_os = "android", test))]
mod android;

use super::{
    relay::{CARRIER_TIMEOUT, RelayPeers, RelayTransportKind},
    websocket,
};
use crate::State;
#[cfg(any(not(target_os = "android"), test))]
use libp2p::dns;
use libp2p::{
    Multiaddr, PeerId, Transport,
    core::{
        muxing::StreamMuxerBox,
        transport::{Boxed, DialOpts, ListenerId, TransportError, TransportEvent},
        upgrade::Version,
    },
    identity::Keypair,
    multiaddr::Protocol,
    noise, quic, tcp, yamux,
};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

pub(super) type Direct = Boxed<(PeerId, StreamMuxerBox)>;

pub(super) struct ConfiguredDns {
    inner: Direct,
    ws: Option<Direct>,
    wss: Option<Direct>,
    state: State,
    relays: RelayPeers,
}

impl ConfiguredDns {
    pub(super) fn new(key: &Keypair, state: State, relays: RelayPeers) -> anyhow::Result<Self> {
        #[cfg(target_os = "android")]
        let inner = android::wrap(direct(key)?);
        #[cfg(not(target_os = "android"))]
        let inner = with_dns(key, dns::tokio::Transport::system)?;
        let transport = |kind| {
            relays
                .all_endpoints()
                .any(|ep| ep.transport_kind() == Some(kind))
                .then(|| websocket::client(key, kind == RelayTransportKind::Wss))
                .transpose()
        };
        Ok(Self {
            ws: transport(RelayTransportKind::Ws)?,
            wss: transport(RelayTransportKind::Wss)?,
            inner,
            state,
            relays,
        })
    }

    fn configured(&self, addr: &Multiaddr) -> bool {
        let mut base = addr.clone();
        let Some(Protocol::P2p(peer)) = base.pop() else {
            return false;
        };
        self.relays.all_endpoints().any(|ep| ep.addr() == addr)
            || self.state.is_configured_dns(peer, base)
    }
}

// Preserve the typed cause through Either and the boxed transports. Both
// otherwise forward source() past the underlying socket error.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct DirectError<E>(#[source] E);

// Mirror SwarmBuilder's TCP and QUIC stack so the policy can run immediately
// outside the resolver.
fn direct(key: &Keypair) -> anyhow::Result<Direct> {
    let tcp = tcp::tokio::Transport::new(tcp::Config::default())
        .map_err(DirectError)
        .upgrade(Version::V1Lazy)
        .authenticate(noise::Config::new(key)?)
        .multiplex(yamux::Config::default())
        .map(|(peer, mux), _| (peer, StreamMuxerBox::new(mux)));
    let quic = quic::tokio::Transport::new(quic::Config::new(key))
        .map_err(DirectError)
        .map(|(peer, mux), _| (peer, StreamMuxerBox::new(mux)));
    Ok(tcp
        .or_transport(quic)
        .map(|out, _| out.into_inner())
        .boxed())
}

#[cfg(any(not(target_os = "android"), test))]
fn with_dns(
    key: &Keypair,
    resolver: impl FnOnce(Direct) -> io::Result<dns::tokio::Transport<Direct>>,
) -> anyhow::Result<Direct> {
    match resolver(direct(key)?) {
        Ok(transport) => Ok(transport.boxed()),
        Err(error) => {
            log::warn!("System DNS unavailable ({error}), using IP-only transport");
            direct(key)
        }
    }
}

impl Transport for ConfiguredDns {
    type Output = <Direct as Transport>::Output;
    type Dial = <Direct as Transport>::Dial;
    type ListenerUpgrade = <Direct as Transport>::ListenerUpgrade;
    type Error = io::Error;

    fn dial(
        &mut self,
        addr: Multiaddr,
        opts: DialOpts,
    ) -> Result<Self::Dial, TransportError<Self::Error>> {
        // Keep the original hostname for CONNECT, SNI and HTTP Host. Behaviours
        // cannot add native fallbacks to an explicitly configured WS relay.
        let ws_peer = matches!(addr.iter().last(), Some(Protocol::P2p(peer))
            if self.relays.all_endpoints().any(|ep| ep.peer_id() == Some(peer)
                && websocket::has_websocket(ep.addr())));
        if ws_peer || websocket::has_websocket(&addr) {
            let endpoint = self.relays.all_endpoints().find(|ep| ep.addr() == &addr);
            let transport = match endpoint.and_then(|ep| ep.transport_kind()) {
                Some(RelayTransportKind::Ws) => self.ws.as_mut(),
                Some(RelayTransportKind::Wss) => self.wss.as_mut(),
                Some(RelayTransportKind::Tcp | RelayTransportKind::Udp) => Some(&mut self.inner),
                None => None,
            };
            let dial = transport.ok_or_else(websocket::denied)?.dial(addr, opts)?;
            // A stalled handshake otherwise outlives the reservation manager's
            // deadline and NotDialing prevents the next endpoint from dialing.
            let deadline = tokio::time::Instant::now() + CARRIER_TIMEOUT;
            return Ok(Box::pin(async move {
                tokio::time::timeout_at(deadline, dial).await?
            }));
        }
        if crate::state::has_dns(&addr) && !self.configured(&addr) {
            return Err(TransportError::Other(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "DNS address not configured for peer",
            )));
        }
        self.inner.dial(addr, opts)
    }

    fn listen_on(
        &mut self,
        id: ListenerId,
        addr: Multiaddr,
    ) -> Result<(), TransportError<Self::Error>> {
        self.inner.listen_on(id, addr)
    }

    fn remove_listener(&mut self, id: ListenerId) -> bool {
        self.inner.remove_listener(id)
    }

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<TransportEvent<Self::ListenerUpgrade, Self::Error>> {
        Transport::poll(Pin::new(&mut self.inner), cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PeerAddressSource, libp2p::dial_plan::DialPlan};
    use libp2p::core::Endpoint;

    fn options() -> DialOpts {
        DialOpts {
            role: Endpoint::Dialer,
            port_use: Default::default(),
        }
    }

    fn test_transport(state: &State) -> anyhow::Result<ConfiguredDns> {
        let inner = with_dns(&Keypair::generate_ed25519(), |transport| {
            Ok(dns::tokio::Transport::custom(
                transport,
                dns::ResolverConfig::new(),
                Default::default(),
            ))
        })?;
        Ok(ConfiguredDns {
            ws: None,
            wss: None,
            inner,
            state: state.clone(),
            relays: RelayPeers::new(vec![]),
        })
    }

    #[tokio::test]
    async fn websocket_relays_require_an_exact_configured_route() -> anyhow::Result<()> {
        let key = Keypair::generate_ed25519();
        let peer = PeerId::random();
        let wss: Multiaddr = format!("/dns/relay.test/tcp/443/wss/p2p/{peer}").parse()?;
        let tcp: Multiaddr = format!("/ip4/127.0.0.1/tcp/443/p2p/{peer}").parse()?;
        let make =
            |addresses| ConfiguredDns::new(&key, State::default(), RelayPeers::new(addresses));
        let mut only = make(vec![wss.clone()])?;
        assert!(only.dial(wss.clone(), options()).is_ok());
        for other in [
            tcp.clone(),
            format!("/dns/relay.test/tcp/443/ws/p2p/{peer}").parse()?,
            format!("/dns/other.test/tcp/443/wss/p2p/{peer}").parse()?,
            format!("/ip4/127.0.0.1/udp/443/quic-v1/p2p/{peer}").parse()?,
            format!("/dns/relay.test/tcp/443/wss/p2p/{}", PeerId::random()).parse()?,
        ] {
            assert!(
                matches!(only.dial(other, options()), Err(TransportError::Other(e)) if e.kind() == io::ErrorKind::PermissionDenied)
            );
        }
        let mut mixed = make(vec![tcp.clone(), wss.clone()])?;
        assert!(mixed.dial(tcp.clone(), options()).is_ok());
        // Relay configuration changes take effect on restart.
        let mut removed = make(vec![tcp])?;
        assert!(removed.dial(wss, options()).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn stalled_native_handshake_releases_websocket_fallback() -> anyhow::Result<()> {
        let peer = PeerId::random();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = server.local_addr()?.port();
        let tcp: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{peer}").parse()?;
        let ws = format!("/ip4/127.0.0.1/tcp/{port}/ws/p2p/{peer}").parse()?;
        let mut transport = ConfiguredDns::new(
            &Keypair::generate_ed25519(),
            State::default(),
            RelayPeers::new(vec![tcp.clone(), ws]),
        )?;
        // The TCP listener never replies to Noise. A dial that outlives the
        // carrier budget prevents a second dial to this peer.
        let dial = transport.dial(tcp, options())?;
        let result =
            tokio::time::timeout(CARRIER_TIMEOUT + std::time::Duration::from_secs(1), dial).await?;
        assert!(matches!(result, Err(e) if e.kind() == io::ErrorKind::TimedOut));
        Ok(())
    }

    #[tokio::test]
    async fn dns_requires_configured_address_and_peer() -> anyhow::Result<()> {
        let peer = PeerId::random();
        let state = State::default();
        let mut transport = test_transport(&state)?;
        for host in [
            "dns/relay.test",
            "dns4/localhost.",
            "dns6/localhost.",
            "dnsaddr/relay.test",
        ] {
            let base: Multiaddr = format!("/{host}/tcp/4001").parse()?;
            let addr = base.clone().with(Protocol::P2p(peer));
            for source in [
                PeerAddressSource::Identify,
                PeerAddressSource::Mdns,
                PeerAddressSource::DirectCache,
            ] {
                state.record_peer_address(peer, addr.clone(), source);
            }
            assert!(
                !DialPlan::for_peer(&state, peer)
                    .direct_addresses()
                    .contains(&base)
            );
            // Even a behaviour bypassing the dial plan must fail synchronously,
            // before a DNS query or TCP handshake can start.
            assert!(
                matches!(transport.dial(addr.clone(), options()), Err(TransportError::Other(e)) if e.kind() == io::ErrorKind::PermissionDenied)
            );
            for source in [PeerAddressSource::Manual, PeerAddressSource::DeviceConfig] {
                let id = PeerId::random();
                state.record_peer_address(id, base.clone(), source);
                assert_eq!(
                    DialPlan::for_peer(&state, id).direct_addresses(),
                    [base.clone()]
                );
                assert!(
                    transport
                        .dial(base.clone().with(Protocol::P2p(id)), options())
                        .is_ok()
                );
                assert!(transport.dial(addr.clone(), options()).is_err());
                assert!(
                    transport
                        .dial(format!("/{host}/tcp/4002/p2p/{id}").parse()?, options())
                        .is_err()
                );
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn device_dns_revocation_blocks_stale_plans_and_cache_restore() -> anyhow::Result<()> {
        let peer = PeerId::random();
        let state = State::default();
        let mut transport = test_transport(&state)?;
        let a: Multiaddr = "/dns4/a.test/tcp/4001".parse()?;
        let b: Multiaddr = "/dns6/b.test/udp/4001/quic-v1".parse()?;
        let dial = |addr: &Multiaddr| addr.clone().with(Protocol::P2p(peer));
        state.replace_device_config_addresses(peer, vec![dial(&a)]);
        let stale = DialPlan::for_peer(&state, peer).direct_addresses();
        assert_eq!(stale, [a.clone()]);
        state.replace_device_config_addresses(peer, vec![b.clone()]);
        assert_eq!(
            DialPlan::for_peer(&state, peer).direct_addresses(),
            [b.clone()]
        );
        assert!(transport.dial(dial(&stale[0]), options()).is_err());
        assert!(transport.dial(dial(&b), options()).is_ok());
        state.replace_device_config_addresses(peer, vec![]);
        assert!(transport.dial(dial(&b), options()).is_err());

        let restarted = State::default();
        let mut fresh_transport = test_transport(&restarted)?;
        let now = std::time::SystemTime::now();
        for addr in [a, b] {
            for source in [
                PeerAddressSource::DirectCache,
                PeerAddressSource::DeviceConfig,
            ] {
                restarted.restore_peer_address_record(peer, addr.clone(), source, now, now, 1);
            }
            assert!(fresh_transport.dial(dial(&addr), options()).is_err());
        }
        assert!(
            DialPlan::for_peer(&restarted, peer)
                .direct_addresses()
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn removing_device_preserves_independent_manual_grants() -> anyhow::Result<()> {
        let peer = PeerId::random();
        let state = State::default();
        let mut transport = test_transport(&state)?;
        let a: Multiaddr = "/dns4/a.test/tcp/4001".parse()?;
        let b: Multiaddr = "/dns4/b.test/tcp/4001".parse()?;
        state.record_peer_address(peer, a.clone(), PeerAddressSource::Manual);
        state.replace_device_config_addresses(peer, vec![a.clone(), b.clone()]);
        state.record_peer_address(peer, b.clone(), PeerAddressSource::Manual);
        state.replace_device_config_addresses(peer, vec![]);
        for addr in [a, b] {
            assert!(
                transport
                    .dial(addr.with(Protocol::P2p(peer)), options())
                    .is_ok()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn missing_resolver_preserves_ip_listeners() -> anyhow::Result<()> {
        let mut direct = with_dns(&Keypair::generate_ed25519(), |_| {
            Err(io::ErrorKind::NotFound.into())
        })?;
        for protocol in ["tcp/0", "udp/0/quic-v1"] {
            let id = ListenerId::next();
            direct.listen_on(id, format!("/ip4/127.0.0.1/{protocol}").parse()?)?;
            assert!(direct.remove_listener(id));
        }
        assert!(
            direct
                .dial("/dns4/localhost/tcp/4001".parse()?, options())
                .is_err()
        );
        Ok(())
    }
}
