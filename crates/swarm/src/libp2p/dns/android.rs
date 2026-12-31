//! Both the CLI and Android app run the daemon as a native process.
//! Use Android system lookups on each authorized dial. Hickory 0.25 reads
//! /etc/resolv.conf, which is typically absent on Android.
use super::{
    DialOpts, Direct, ListenerId, Multiaddr, Protocol, Transport, TransportError, TransportEvent,
};
use libp2p::futures::{StreamExt, stream::FuturesUnordered};
use parking_lot::Mutex;
use std::{
    io,
    net::IpAddr,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

pub(super) fn wrap(inner: Direct) -> Direct {
    AndroidDns(Arc::new(Mutex::new(inner))).boxed()
}

struct AndroidDns(Arc<Mutex<Direct>>);

impl Transport for AndroidDns {
    type Output = <Direct as Transport>::Output;
    type Dial = <Direct as Transport>::Dial;
    type ListenerUpgrade = <Direct as Transport>::ListenerUpgrade;
    type Error = io::Error;

    fn dial(
        &mut self,
        addr: Multiaddr,
        opts: DialOpts,
    ) -> Result<Self::Dial, TransportError<io::Error>> {
        if !crate::state::has_dns(&addr) {
            return self.0.lock().dial(addr, opts);
        }
        let transport = self.0.clone();
        Ok(Box::pin(async move {
            let host = match addr.iter().next() {
                Some(Protocol::Dns(name) | Protocol::Dns4(name) | Protocol::Dns6(name)) => name,
                // getaddrinfo does not resolve DNSADDR TXT records.
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "Android requires a leading DNS, DNS4 or DNS6 name; DNSADDR TXT is unsupported",
                    ));
                }
            };
            let answers = tokio::net::lookup_host((host.as_ref(), 0)).await?;
            let mut last =
                io::Error::new(io::ErrorKind::AddrNotAvailable, "no matching DNS address");
            // A single unreachable QUIC address can consume the entire relay
            // deadline. Stagger attempts in system order, with two in flight
            // and the same total attempt limit as libp2p-dns.
            let mut addresses = candidates(&addr, answers.map(|a| a.ip()))
                .take(16)
                .peekable();
            let mut pending = FuturesUnordered::new();
            loop {
                if !pending.is_empty() {
                    tokio::select! {
                        biased;
                        Some(result) = pending.next() => match result {
                            Ok(connection) => return Ok(connection),
                            Err(error) => last = error,
                        },
                        _ = tokio::time::sleep(Duration::from_millis(250)),
                            if pending.len() < 2 && addresses.peek().is_some() => {}
                    }
                }
                if let Some(literal) = addresses.next() {
                    // Never hold the transport lock while polling a handshake.
                    match transport.lock().dial(literal, opts) {
                        Ok(dial) => pending.push(dial),
                        Err(error) => last = io::Error::other(error),
                    }
                } else if pending.is_empty() {
                    break;
                }
            }
            Err(last)
        }))
    }

    fn listen_on(
        &mut self,
        id: ListenerId,
        addr: Multiaddr,
    ) -> Result<(), TransportError<io::Error>> {
        self.0.lock().listen_on(id, addr)
    }

    fn remove_listener(&mut self, id: ListenerId) -> bool {
        self.0.lock().remove_listener(id)
    }

    fn poll(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<TransportEvent<Self::ListenerUpgrade, Self::Error>> {
        Transport::poll(Pin::new(&mut *self.0.lock()), cx)
    }
}

fn candidates(
    addr: &Multiaddr,
    ips: impl Iterator<Item = IpAddr>,
) -> impl Iterator<Item = Multiaddr> {
    ips.filter_map(move |ip| {
        addr.replace(0, |host| match (host, ip) {
            (Protocol::Dns(_) | Protocol::Dns4(_), IpAddr::V4(ip)) => Some(Protocol::Ip4(ip)),
            (Protocol::Dns(_) | Protocol::Dns6(_), IpAddr::V6(ip)) => Some(Protocol::Ip6(ip)),
            _ => None,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::{
        PeerId, SwarmBuilder,
        identity::Keypair,
        swarm::{SwarmEvent, dummy},
    };

    #[test]
    fn typed_answers_keep_transport_port_and_peer() {
        let peer = PeerId::random();
        let suffix = format!("/udp/4001/quic-v1/p2p/{peer}");
        let ips = ["::1".parse().unwrap(), "127.0.0.1".parse().unwrap()];
        let resolve = |host| {
            let addr = format!("/{host}/relay.test{suffix}").parse().unwrap();
            candidates(&addr, ips.into_iter())
                .map(|a| a.to_string())
                .collect::<Vec<_>>()
        };
        let v4 = format!("/ip4/127.0.0.1{suffix}");
        let v6 = format!("/ip6/::1{suffix}");
        assert_eq!(resolve("dns"), [v6.clone(), v4.clone()]);
        assert_eq!(resolve("dns4"), [v4]);
        assert_eq!(resolve("dns6"), [v6]);
        assert!(resolve("dnsaddr").is_empty());
    }

    #[tokio::test]
    async fn txt_is_unsupported_and_timeout_releases_pending_tcp() -> anyhow::Result<()> {
        use libp2p::core::Endpoint;
        use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

        let mut transport = wrap(super::super::direct(&Keypair::generate_ed25519())?);
        let opts = DialOpts {
            role: Endpoint::Dialer,
            port_use: Default::default(),
        };
        let txt = transport.dial("/dnsaddr/relay.test".parse()?, opts)?;
        assert!(
            txt.await
                .err()
                .unwrap()
                .to_string()
                .contains("DNSADDR TXT is unsupported")
        );

        // Leave the Noise handshake unanswered. Timing out the dial must
        // close the socket without leaving a detached connection attempt.
        let server = TcpListener::bind(("127.0.0.1", 0)).await?;
        let addr = format!("/dns4/localhost/tcp/{}", server.local_addr()?.port()).parse()?;
        let mut dial = transport.dial(addr, opts)?;
        let mut socket = tokio::select! {
            accepted = timeout(Duration::from_secs(5), server.accept()) => accepted??.0,
            _ = &mut dial => panic!("handshake completed without a server"),
        };
        assert!(timeout(Duration::from_millis(50), dial).await.is_err());
        let mut bytes = Vec::new();
        timeout(Duration::from_secs(3), socket.read_to_end(&mut bytes)).await??;
        Ok(())
    }

    #[tokio::test]
    async fn native_dns_authenticates_tcp_and_quic() -> anyhow::Result<()> {
        for (path, host) in [
            ("tcp/0", Protocol::Dns4("localhost".into())),
            ("udp/0/quic-v1", Protocol::Dns4("localhost".into())),
            ("udp/0/quic-v1", Protocol::Dns("localhost".into())),
        ] {
            let key = Keypair::generate_ed25519();
            let direct = wrap(super::super::direct(&key)?);
            let mut client = SwarmBuilder::with_existing_identity(key)
                .with_tokio()
                .with_other_transport(|_| direct)?
                .with_behaviour(|_| dummy::Behaviour)?
                .build();
            let mut server = SwarmBuilder::with_new_identity()
                .with_tokio()
                .with_tcp(
                    Default::default(),
                    libp2p::noise::Config::new,
                    libp2p::yamux::Config::default,
                )?
                .with_quic()
                .with_behaviour(|_| dummy::Behaviour)?
                .build();
            let expected = *server.local_peer_id();
            server.listen_on(format!("/ip4/127.0.0.1/{path}").parse()?)?;
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    tokio::select! {
                        event = server.select_next_some() => if let SwarmEvent::NewListenAddr {address, ..} = event {
                            let addr = address.replace(0, |_| Some(host.clone())).unwrap();
                            client.dial(addr.with(Protocol::P2p(expected)))?;
                        },
                        event = client.select_next_some() => match event {
                            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                                assert_eq!(peer_id, expected);
                                return Ok::<_,anyhow::Error>(());
                            }
                            SwarmEvent::OutgoingConnectionError { error, .. } => return Err(error.into()),
                            _ => {}
                        }
                    }
                }
            }).await??;
        }
        Ok(())
    }
}
