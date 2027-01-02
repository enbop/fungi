use super::ensure_relay_peer_reservation;
use crate::{FungiSwarm, RelayStartup, State};
use anyhow::Result;
use libp2p::{
    SwarmBuilder, futures::StreamExt, identity::Keypair, multiaddr::Protocol, noise, relay,
    swarm::SwarmEvent, tcp, yamux,
};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
enum Case {
    Ip,
    NoDirectListeners,
    OtherListener,
    DnsToIp,
    DnsToDns,
    DnsToBoth,
    WrongAdvertisedPeer,
    WrongDialPeer,
    Cancel,
    Duplicate,
    Unowned,
    Alias,
    Fallback,
}

async fn reserve(transport: &str, case: Case) -> Result<()> {
    let mut server = SwarmBuilder::with_new_identity()
        .with_tokio()
        .with_tcp(
            tcp::Config::default(),
            noise::Config::new,
            yamux::Config::default,
        )?
        .with_quic()
        .with_behaviour(|key| relay::Behaviour::new(key.public().to_peer_id(), Default::default()))?
        .with_swarm_config(|config| config.with_idle_connection_timeout(Duration::from_secs(30)))
        .build();
    let peer = if matches!(case, Case::WrongDialPeer) {
        libp2p::PeerId::random()
    } else {
        *server.local_peer_id()
    };
    server.listen_on(format!("/ip4/127.0.0.1/{transport}").parse()?)?;
    let ip = loop {
        if let SwarmEvent::NewListenAddr { address, .. } = server.select_next_some().await {
            break address;
        }
    };
    let dns = ip
        .replace(0, |_| Some(Protocol::Dns4("localhost".into())))
        .unwrap();
    let ip_endpoint = ip.clone().with(Protocol::P2p(peer));
    let expected = match case {
        Case::Ip
        | Case::Unowned
        | Case::Fallback
        | Case::NoDirectListeners
        | Case::OtherListener => ip_endpoint.clone(),
        _ => dns.clone().with(Protocol::P2p(peer)),
    };
    let mut addresses = vec![expected.clone()];
    if matches!(case, Case::DnsToIp) {
        // The IP alias is a distinct configured endpoint, even on the same transport.
        addresses.push(ip_endpoint.clone());
    }
    if matches!(case, Case::Fallback) {
        // The relay only listens on IPv4.
        addresses.insert(
            0,
            ip_endpoint
                .replace(0, |_| Some(Protocol::Dns6("localhost".into())))
                .unwrap(),
        );
    }
    match case {
        Case::DnsToDns => server.add_external_address(dns),
        Case::DnsToBoth => {
            server.add_external_address(dns);
            server.add_external_address(ip);
        }
        Case::WrongAdvertisedPeer => {
            let other = Keypair::generate_ed25519().public().to_peer_id();
            server.add_external_address(ip.with(Protocol::P2p(other)));
        }
        _ => server.add_external_address(ip),
    }

    let state = State::new(Default::default());
    let (control, client) = FungiSwarm::try_start_swarm(
        Keypair::generate_ed25519(),
        state.clone(),
        addresses,
        Duration::from_secs(30),
        |swarm, _| {
            if matches!(case, Case::OtherListener) {
                let (local, startup) = if transport == "tcp/0" {
                    ("udp/0/quic-v1", RelayStartup::MissingTcp)
                } else {
                    ("tcp/0", RelayStartup::MissingQuic)
                };
                swarm.listen_on(format!("/ip4/127.0.0.1/{local}").parse()?)?;
                return Ok(startup);
            }
            Ok(if matches!(case, Case::NoDirectListeners) {
                RelayStartup::Immediate
            } else {
                RelayStartup::OnListenAddress
            })
        },
    )
    .await?;
    let group = control.relay_peers.group_for_peer(peer).unwrap();
    let (granted, mut grants) = tokio::sync::mpsc::unbounded_channel();
    let mut tasks = tokio::task::JoinSet::new();
    tasks.spawn(async move {
        while let Some(event) = server.next().await {
            if let SwarmEvent::Behaviour(relay::Event::ReservationReqAccepted { .. }) = event {
                let _ = granted.send(());
            }
        }
    });
    let endpoint = group.endpoints().next().unwrap();
    let attempt = || ensure_relay_peer_reservation(&control, &group);
    match case {
        Case::NoDirectListeners | Case::OtherListener => {
            // No matching listener event or manual reservation attempt.
            grants.recv().await.unwrap();
            while !state.relay_endpoint_ready(&expected) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let direct = control
                .invoke_swarm(|s| {
                    s.listeners()
                        .filter(|addr| !super::is_circuit_addr(addr))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .await?;
            if matches!(case, Case::OtherListener) {
                assert_eq!(direct.len(), 1);
                assert_ne!(
                    super::relay_transport_kind(&direct[0]),
                    endpoint.transport_kind()
                );
            } else {
                assert!(direct.is_empty());
            }
        }
        Case::Alias => {
            control.invoke_swarm(move |s| s.dial(ip_endpoint)).await??;
            while state.connection_len_for_peer(&peer) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let first = state.first_direct_connection(peer).unwrap().connection_id;
            for _ in 0..2 {
                let error = attempt().await.err().expect("must not adopt alias");
                assert!(error.to_string().contains("reservation deferred"));
                assert_eq!(state.connection_len_for_peer(&peer), 1);
                assert!(!state.relay_peer_ready(peer));
                assert!(grants.try_recv().is_err());
            }
            assert!(control.close_connection(first).await?);
            while state.connection_len_for_peer(&peer) != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(attempt().await?.addr(), &expected);
            grants.recv().await.unwrap();
            assert!(state.relay_endpoint_ready(&expected));
        }
        Case::Unowned => {
            // A real but unmanaged listener for exactly the same IP and peer
            // must never be adopted by Fungi's reservation manager.
            super::ensure_relay_endpoint_carrier(&control, peer, expected.clone()).await?;
            let id = control
                .invoke_swarm(move |s| s.listen_on(expected.with(Protocol::P2pCircuit)))
                .await??;
            grants.recv().await.unwrap();
            while !control
                .invoke_swarm(|s| s.listeners().any(super::is_circuit_addr))
                .await?
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert!(control.invoke_swarm(move |s| s.remove_listener(id)).await?);
            assert!(!state.relay_peer_ready(peer));
            assert!(endpoint.listener.lock().is_none());
        }
        Case::WrongDialPeer => {
            assert!(attempt().await.is_err());
            assert!(!state.relay_peer_ready(peer));
            assert_eq!(state.connection_len_for_peer(&peer), 0);
            assert!(grants.try_recv().is_err());
        }
        Case::Cancel => {
            // Drop the pending future as soon as the server grants the reservation.
            let id = {
                let pending = attempt();
                tokio::pin!(pending);
                tokio::select! {
                    biased;
                    Some(()) = grants.recv() => endpoint.listener.lock().as_ref().unwrap().id,
                    _ = &mut pending => panic!("reservation ended early"),
                }
            };
            assert!(endpoint.listener.lock().is_none());
            assert!(!state.relay_peer_ready(peer));
            while control
                .invoke_swarm(|s| s.listeners().any(super::is_circuit_addr))
                .await?
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(attempt().await?.addr(), &expected);
            grants.recv().await.unwrap();
            assert!(state.relay_endpoint_ready(&expected));
            // The old ID must no longer exist in libp2p, even if cancellation
            // happened before it produced a NewListenAddr event.
            assert!(!control.invoke_swarm(move |s| s.remove_listener(id)).await?);
        }
        Case::WrongAdvertisedPeer => {
            assert!(attempt().await.is_err());
            grants.recv().await.unwrap();
            assert!(endpoint.listener.lock().is_none());
            assert!(!state.relay_peer_ready(peer));
        }
        _ => {
            assert_eq!(attempt().await?.addr(), &expected);
            grants.recv().await.unwrap();
            assert!(state.relay_endpoint_ready(&expected));
            if matches!(case, Case::DnsToIp) {
                assert!(!state.relay_endpoint_active(&ip_endpoint));
                assert!(!state.relay_endpoint_ready(&ip_endpoint));
            }
            if matches!(case, Case::DnsToBoth) {
                let advertised = [expected.clone(), ip_endpoint]
                    .map(|addr| super::peer_addr_with_relay(control.local_peer_id(), addr));
                while endpoint.listener.lock().as_ref().unwrap().addresses.len() < 2 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert_eq!(
                    endpoint.listener.lock().as_ref().unwrap().addresses,
                    advertised.into()
                );
            }
            if matches!(case, Case::Fallback) {
                assert!(!state.relay_endpoint_active(endpoint.addr()));
                assert!(!state.relay_endpoint_ready(endpoint.addr()));
            }
            // A second reconciliation must reuse the reservation and its direct connection.
            assert_eq!(attempt().await?.addr(), &expected);
            assert_eq!(state.connection_len_for_peer(&peer), 1);
            assert!(grants.try_recv().is_err());
            if matches!(case, Case::Duplicate) {
                let owner = state.get_connections_by_peer_id(&peer)[0].connection_id;
                control
                    .invoke_swarm(move |swarm| swarm.dial(expected))
                    .await??;
                while state.connection_len_for_peer(&peer) < 2 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let second = state.get_connections_by_peer_id(&peer)[1].connection_id;
                assert!(control.close_connection(second).await?);
                while state.connection_len_for_peer(&peer) != 1 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert!(state.relay_peer_ready(peer));
                assert_eq!(
                    state.list_relay_endpoint_statuses()[0].current_direct_connection_id,
                    Some(owner)
                );
                assert!(control.close_connection(owner).await?);
                grants.recv().await.unwrap();
                while !state.relay_peer_ready(peer) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                let replacement = state.first_direct_connection(peer).unwrap().connection_id;
                assert_ne!(replacement, owner);
                assert!(endpoint.owns_carrier(replacement));
            }
        }
    }
    client.abort();
    Ok(())
}

#[tokio::test]
async fn ip_only_tcp_and_quic_relay_reservations() -> Result<()> {
    for transport in ["tcp/0", "udp/0/quic-v1"] {
        tokio::time::timeout(Duration::from_secs(15), reserve(transport, Case::Ip)).await??;
    }
    Ok(())
}

#[tokio::test]
async fn tcp_and_quic_relay_reservations() {
    for transport in ["tcp/0", "udp/0/quic-v1"] {
        for case in [Case::DnsToIp, Case::DnsToDns, Case::DnsToBoth] {
            tokio::time::timeout(Duration::from_secs(15), reserve(transport, case))
                .await
                .expect("reservation timed out")
                .unwrap_or_else(|error| panic!("{transport} {case:?}: {error:#}"));
        }
    }
}

#[tokio::test]
async fn rejects_wrong_advertised_relay_peer() -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(15),
        reserve("tcp/0", Case::WrongAdvertisedPeer),
    )
    .await?
}

#[tokio::test]
async fn rejects_wrong_dial_identity() -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(15),
        reserve("tcp/0", Case::WrongDialPeer),
    )
    .await?
}

#[tokio::test]
async fn cancellation_releases_pending_listener() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), reserve("tcp/0", Case::Cancel)).await?
}

#[tokio::test]
async fn closing_duplicate_connection_preserves_reservation() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), reserve("tcp/0", Case::Duplicate)).await?
}

#[tokio::test]
async fn ignores_unmanaged_listener_for_same_relay() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), reserve("tcp/0", Case::Unowned)).await?
}

#[tokio::test]
async fn defers_for_unconfigured_first_connection_without_disconnecting_it() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), reserve("tcp/0", Case::Alias)).await?
}

#[tokio::test]
async fn falls_back_from_dns_to_ip_for_same_peer() -> Result<()> {
    tokio::time::timeout(Duration::from_secs(15), reserve("tcp/0", Case::Fallback)).await?
}

#[tokio::test]
async fn native_relays_start_without_direct_listeners() -> Result<()> {
    for transport in ["tcp/0", "udp/0/quic-v1"] {
        tokio::time::timeout(
            Duration::from_secs(10),
            reserve(transport, Case::NoDirectListeners),
        )
        .await??;
    }
    Ok(())
}

#[tokio::test]
async fn tcp_relay_starts_with_only_a_quic_listener() -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(10),
        reserve("tcp/0", Case::OtherListener),
    )
    .await?
}

#[tokio::test]
async fn quic_relay_starts_with_only_a_tcp_listener() -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(10),
        reserve("udp/0/quic-v1", Case::OtherListener),
    )
    .await?
}
