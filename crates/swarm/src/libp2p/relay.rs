// Reconcile each relay peer in QUIC, TCP, WSS, WS order. Keep a healthy
// reservation even if a higher-priority transport becomes available.
mod listener;
#[cfg(test)]
mod loopback;

use self::listener::{PendingListener, RelayListener};
use super::{RelayStartup, SwarmControl};
use crate::State;
use anyhow::{Result, bail};
use libp2p::{
    Multiaddr, PeerId,
    core::transport::ListenerId,
    multiaddr::Protocol,
    relay,
    swarm::{
        ConnectionId, DialError,
        dial_opts::{DialOpts, PeerCondition},
    },
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::time::Instant;

pub(super) const CARRIER_TIMEOUT: Duration = Duration::from_secs(5);
const RELAY_RETRY_FAST_ATTEMPTS: u32 = 4;
const RELAY_RETRY_BASE_DELAY_MS: u64 = 500;
const RELAY_RETRY_MAX_DELAY: Duration = Duration::from_secs(60);
const RELAY_HEALTH_CHECK_INTERVAL: Duration = Duration::from_secs(600);

struct TaskGuard {
    group: RelayPeerGroup,
    state: State,
}

impl TaskGuard {
    fn try_acquire(group: &RelayPeerGroup, state: &State) -> Option<Self> {
        if group
            .task_flag
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            Some(Self {
                group: group.clone(),
                state: state.clone(),
            })
        } else {
            None
        }
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        for endpoint in self.group.endpoints() {
            self.state.set_relay_task_running(endpoint.addr(), false);
        }
        self.group.task_flag.store(false, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RelayTransportKind {
    Tcp,
    Udp,
    Wss,
    Ws,
}

#[derive(Clone)]
pub(super) struct RelayEndpoint {
    addr: Multiaddr,
    peer_id: Option<PeerId>,
    transport_kind: Option<RelayTransportKind>,
    listener: Arc<parking_lot::Mutex<Option<RelayListener>>>,
}

impl RelayEndpoint {
    pub(super) fn new(addr: Multiaddr) -> Self {
        Self {
            peer_id: peer_id_from_addr(&addr),
            transport_kind: relay_transport_kind(&addr),
            listener: Default::default(),
            addr,
        }
    }

    pub(super) fn addr(&self) -> &Multiaddr {
        &self.addr
    }

    pub(super) fn peer_id(&self) -> Option<PeerId> {
        self.peer_id
    }

    pub(super) fn transport_kind(&self) -> Option<RelayTransportKind> {
        self.transport_kind
    }

    pub(super) fn matches_transport(&self, remote_addr: &Multiaddr) -> bool {
        self.transport_kind()
            .zip(relay_transport_kind(remote_addr))
            .is_some_and(|(left, right)| left == right)
    }
}

#[derive(Clone)]
pub(super) struct RelayPeerGroup {
    peer_id: PeerId,
    endpoints: Arc<Vec<RelayEndpoint>>,
    task_flag: Arc<AtomicBool>,
}

impl RelayPeerGroup {
    fn new(peer_id: PeerId, endpoints: Vec<RelayEndpoint>) -> Self {
        Self {
            peer_id,
            endpoints: Arc::new(endpoints),
            task_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn peer_id(&self) -> PeerId {
        self.peer_id
    }

    pub(super) fn endpoints(&self) -> std::slice::Iter<'_, RelayEndpoint> {
        self.endpoints.iter()
    }

    fn contains_transport(&self, transport_kind: RelayTransportKind) -> bool {
        self.endpoints()
            .any(|endpoint| endpoint.transport_kind() == Some(transport_kind))
    }

    fn active_endpoint(&self, state: &State) -> Option<RelayEndpoint> {
        self.endpoints()
            .find(|endpoint| state.relay_endpoint_ready(endpoint.addr()))
            .cloned()
    }
}

#[derive(Clone)]
pub(super) struct RelayPeers {
    groups: Arc<Vec<RelayPeerGroup>>,
    all_endpoints: Arc<Vec<RelayEndpoint>>,
}

impl RelayPeers {
    pub(super) fn new(relay_addresses: Vec<Multiaddr>) -> Self {
        let all_endpoints = relay_addresses
            .into_iter()
            .map(RelayEndpoint::new)
            .collect::<Vec<_>>();

        let mut peer_order = Vec::<PeerId>::new();
        let mut endpoints_by_peer = HashMap::<PeerId, Vec<RelayEndpoint>>::new();

        for relay_endpoint in &all_endpoints {
            if relay_endpoint.transport_kind().is_none() {
                continue;
            }
            let Some(peer_id) = relay_endpoint.peer_id() else {
                continue;
            };

            endpoints_by_peer.entry(peer_id).or_insert_with(|| {
                peer_order.push(peer_id);
                Vec::new()
            });
            endpoints_by_peer
                .get_mut(&peer_id)
                .expect("relay peer entry was just inserted")
                .push(relay_endpoint.clone());
        }

        let groups = peer_order
            .iter()
            .filter_map(|peer_id| {
                let mut endpoints = endpoints_by_peer.remove(peer_id)?;
                endpoints.sort_by_key(|ep| match ep.transport_kind() {
                    Some(RelayTransportKind::Udp) => 0,
                    Some(RelayTransportKind::Tcp) => 1,
                    Some(RelayTransportKind::Wss) => 2,
                    Some(RelayTransportKind::Ws) => 3,
                    None => 4,
                });
                Some(RelayPeerGroup::new(*peer_id, endpoints))
            })
            .collect::<Vec<_>>();

        Self {
            all_endpoints: Arc::new(all_endpoints),
            groups: Arc::new(groups),
        }
    }

    pub(super) fn register_with_state(&self, state: &State) {
        for relay_endpoint in self.all_endpoints() {
            state.register_relay_endpoint(relay_endpoint.addr().clone());
        }
    }

    pub(super) fn groups(&self) -> std::slice::Iter<'_, RelayPeerGroup> {
        self.groups.iter()
    }

    pub(super) fn all_endpoints(&self) -> std::slice::Iter<'_, RelayEndpoint> {
        self.all_endpoints.iter()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub(super) fn group_for_peer(&self, relay_peer_id: PeerId) -> Option<RelayPeerGroup> {
        self.groups()
            .find(|group| group.peer_id() == relay_peer_id)
            .cloned()
    }

    pub(super) fn group_for_endpoint(&self, endpoint: &RelayEndpoint) -> Option<RelayPeerGroup> {
        endpoint
            .peer_id()
            .and_then(|peer_id| self.group_for_peer(peer_id))
    }

    pub(super) fn groups_for_transport(
        &self,
        transport_kind: RelayTransportKind,
    ) -> Vec<RelayPeerGroup> {
        self.groups()
            .filter(|group| group.contains_transport(transport_kind))
            .cloned()
            .collect()
    }

    pub(super) fn circuit_addresses_for_target(
        &self,
        target_peer: PeerId,
        state: &State,
    ) -> Vec<Multiaddr> {
        let mut relays = Vec::<Multiaddr>::new();
        let mut seen = HashSet::<String>::new();

        for group in self.groups() {
            if let Some(active_endpoint) = group.active_endpoint(state) {
                push_relay_addr_once(&mut relays, &mut seen, active_endpoint.addr().clone());
            }
        }

        for group in self.groups() {
            for endpoint in group.endpoints() {
                push_relay_addr_once(&mut relays, &mut seen, endpoint.addr().clone());
            }
        }

        relays
            .into_iter()
            .map(|relay_addr| peer_addr_with_relay(target_peer, relay_addr))
            .collect()
    }
}

fn push_relay_addr_once(
    relays: &mut Vec<Multiaddr>,
    seen: &mut HashSet<String>,
    relay_addr: Multiaddr,
) {
    if seen.insert(relay_addr.to_string()) {
        relays.push(relay_addr);
    }
}

pub(super) fn relay_transport_kind(addr: &Multiaddr) -> Option<RelayTransportKind> {
    if super::websocket::has_websocket(addr) {
        return super::websocket::kind(addr);
    }
    for protocol in addr.iter() {
        match protocol {
            Protocol::Tcp(_) => return Some(RelayTransportKind::Tcp),
            Protocol::Udp(_) => return Some(RelayTransportKind::Udp),
            _ => {}
        }
    }

    None
}

pub(super) fn is_circuit_addr(addr: &Multiaddr) -> bool {
    addr.iter()
        .any(|protocol| matches!(protocol, Protocol::P2pCircuit))
}

pub(super) fn handle_relay_behaviour_event(
    swarm_control: &SwarmControl,
    event: relay::client::Event,
) {
    match event {
        relay::client::Event::ReservationReqAccepted {
            relay_peer_id,
            renewal,
            ..
        } => {
            // The behaviour event carries only the relay peer. Never attribute it
            // to another endpoint or let a late acceptance revive a cancelled listener.
            let Some(carrier) = swarm_control.state().first_direct_connection(relay_peer_id) else {
                return;
            };
            if !swarm_control
                .relay_peers
                .all_endpoints()
                .any(|ep| ep.owns_carrier(carrier.connection_id))
            {
                return;
            }
            swarm_control.state().record_relay_reservation_accepted(
                relay_peer_id,
                if renewal {
                    crate::RelayManagementAction::ReservationRenewed
                } else {
                    crate::RelayManagementAction::ReservationEstablished
                },
            );
            if renewal {
                log::info!("Relay reservation renewed on {relay_peer_id}");
            } else {
                log::info!("Relay reservation established on {relay_peer_id}");
            }
        }
        relay::client::Event::OutboundCircuitEstablished { relay_peer_id, .. } => {
            log::debug!("Outbound relay circuit established via {relay_peer_id}");
        }
        relay::client::Event::InboundCircuitEstablished { src_peer_id, .. } => {
            log::debug!("Inbound relay circuit established from {src_peer_id}");
        }
    }
}

pub(super) async fn relay_management_loop(swarm_control: SwarmControl, startup: RelayStartup) {
    // A missing transport cannot emit its own NewListenAddr. Start affected
    // groups now, using the usual per-peer transport preference order.
    for group in swarm_control.relay_peers.groups() {
        let missing_listener = match startup {
            RelayStartup::OnListenAddress => false,
            RelayStartup::MissingTcp => group.contains_transport(RelayTransportKind::Tcp),
            RelayStartup::MissingQuic => group.contains_transport(RelayTransportKind::Udp),
            RelayStartup::Immediate => true,
        };
        if missing_listener
            || group.contains_transport(RelayTransportKind::Ws)
            || group.contains_transport(RelayTransportKind::Wss)
        {
            spawn_relay_reconcile_task(&swarm_control, group);
        }
    }

    loop {
        tokio::time::sleep(RELAY_HEALTH_CHECK_INTERVAL).await;

        if swarm_control.relay_peers.is_empty() {
            continue;
        }

        for group in swarm_control.relay_peers.groups() {
            if swarm_control.state().relay_peer_ready(group.peer_id()) {
                continue;
            }

            for relay_endpoint in group.endpoints() {
                let action = if relay_endpoint.has_listener() {
                    crate::RelayManagementAction::DirectConnectionMissingReconcile
                } else {
                    crate::RelayManagementAction::ListenerMissingReconcile
                };
                swarm_control
                    .state()
                    .record_relay_management_action(relay_endpoint.addr(), action);
            }
            log::info!(
                "Relay audit re-establishing reservation for peer {} because no relay endpoint is ready",
                group.peer_id(),
            );
            spawn_relay_reconcile_task(&swarm_control, group);
        }
    }
}

pub(super) fn handle_new_listen_addr(
    swarm_control: &SwarmControl,
    id: ListenerId,
    new_addr: Multiaddr,
) {
    if is_circuit_addr(&new_addr) {
        for endpoint in swarm_control.relay_peers.all_endpoints() {
            endpoint.add_address(
                swarm_control.state(),
                id,
                &new_addr,
                swarm_control.local_peer_id(),
            );
        }
        return;
    }

    if !is_public_listen_addr(&new_addr) {
        return;
    }

    let Some(transport_kind) = relay_transport_kind(&new_addr) else {
        return;
    };

    for group in swarm_control
        .relay_peers
        .groups_for_transport(transport_kind)
    {
        spawn_relay_reconcile_task(swarm_control, &group);
    }
}

pub(super) fn handle_expired_listen_addr(
    swarm_control: &SwarmControl,
    id: ListenerId,
    expired_addr: Multiaddr,
) {
    for endpoint in swarm_control.relay_peers.all_endpoints() {
        if endpoint.expire_address(swarm_control.state(), id, &expired_addr) {
            endpoint.cancel_listener(swarm_control, id);
            trigger_relay_reconcile(
                swarm_control,
                endpoint,
                crate::RelayManagementAction::ListenerMissingReconcile,
                format!("relay listen addr expired: {expired_addr}"),
            );
        }
    }
}

pub(super) fn handle_listener_closed(
    swarm_control: &SwarmControl,
    id: ListenerId,
    reason: Result<(), std::io::Error>,
) {
    // A failed listen attempt may close before it ever reports an address.
    for endpoint in swarm_control.relay_peers.all_endpoints() {
        if endpoint.forget_listener(swarm_control.state(), id) {
            let reason = reason
                .err()
                .map(|e| e.to_string())
                .unwrap_or_else(|| "listener closed".into());
            swarm_control
                .state()
                .record_relay_management_error(endpoint.addr(), reason.clone());
            trigger_relay_reconcile(
                swarm_control,
                endpoint,
                crate::RelayManagementAction::ListenerMissingReconcile,
                format!("relay listener {id} closed: {reason}"),
            );
            break;
        }
    }
}

fn trigger_relay_reconcile(
    swarm_control: &SwarmControl,
    relay_endpoint: &RelayEndpoint,
    action: crate::RelayManagementAction,
    reason: String,
) {
    if relay_endpoint
        .peer_id()
        .is_some_and(|relay_peer_id| swarm_control.state().relay_peer_ready(relay_peer_id))
    {
        log::debug!(
            "Skipping relay reconcile for {} because another endpoint for the same relay peer is already healthy ({})",
            relay_endpoint.addr(),
            reason
        );
        return;
    }

    swarm_control
        .state()
        .record_relay_management_action(relay_endpoint.addr(), action);
    log::info!(
        "Triggering relay reconcile for {}: {}",
        relay_endpoint.addr(),
        reason
    );
    if let Some(group) = swarm_control.relay_peers.group_for_endpoint(relay_endpoint) {
        spawn_relay_reconcile_task(swarm_control, &group);
    }
}

fn spawn_relay_reconcile_task(swarm_control: &SwarmControl, group: &RelayPeerGroup) {
    let Some(guard) = TaskGuard::try_acquire(group, swarm_control.state()) else {
        return;
    };

    for relay_endpoint in group.endpoints() {
        swarm_control
            .state()
            .set_relay_task_running(relay_endpoint.addr(), true);
        swarm_control.state().record_relay_management_action(
            relay_endpoint.addr(),
            crate::RelayManagementAction::ReconcileTaskStarted,
        );
    }

    let swarm_control_cl = swarm_control.clone();
    let group_cl = group.clone();

    tokio::spawn(async move {
        let mut attempt = 1u32;
        loop {
            match ensure_relay_peer_reservation(&swarm_control_cl, &group_cl).await {
                Ok(ready_endpoint) => {
                    swarm_control_cl.state().record_relay_management_action(
                        ready_endpoint.addr(),
                        crate::RelayManagementAction::ReconcileTaskSucceeded,
                    );
                    // A close between readiness and guard release could not start
                    // another reconciliation. Check again after releasing the flag.
                    drop(guard);
                    if !swarm_control_cl
                        .state()
                        .relay_peer_ready(group_cl.peer_id())
                    {
                        spawn_relay_reconcile_task(&swarm_control_cl, &group_cl);
                        return;
                    }
                    log::info!(
                        "Successfully connected to relay {} via {} on attempt {attempt}",
                        group_cl.peer_id(),
                        ready_endpoint.addr()
                    );
                    return;
                }
                Err(error) => {
                    let delay = relay_retry_delay(attempt);
                    for relay_endpoint in group_cl.endpoints() {
                        swarm_control_cl.state().record_relay_management_error(
                            relay_endpoint.addr(),
                            error.to_string(),
                        );
                    }
                    if attempt <= RELAY_RETRY_FAST_ATTEMPTS {
                        log::warn!(
                            "Failed to connect to relay peer {} on attempt {attempt}: {error}; retrying in {delay:?}",
                            group_cl.peer_id()
                        );
                    } else {
                        log::warn!(
                            "Relay peer {} is still unavailable on attempt {attempt}: {error}; continuing background retry in {delay:?}",
                            group_cl.peer_id()
                        );
                    }

                    tokio::time::sleep(delay).await;
                    attempt = attempt.saturating_add(1);
                }
            }
        }
    });
}

pub(super) fn relay_retry_delay(attempt: u32) -> Duration {
    if attempt > RELAY_RETRY_FAST_ATTEMPTS {
        return RELAY_RETRY_MAX_DELAY;
    }

    let shift = attempt.saturating_sub(1);
    let delay_ms = RELAY_RETRY_BASE_DELAY_MS.saturating_mul(1u64 << shift);
    Duration::from_millis(delay_ms).min(RELAY_RETRY_MAX_DELAY)
}

pub(super) fn record_relay_connection_established(
    swarm_control: &SwarmControl,
    peer_id: PeerId,
    connection_id: ConnectionId,
    remote_addr: &Multiaddr,
) {
    if is_circuit_addr(remote_addr) {
        return;
    }

    for relay_endpoint in swarm_control.relay_peers.all_endpoints() {
        let Some(relay_peer_id) = relay_endpoint.peer_id() else {
            continue;
        };

        if relay_peer_id == peer_id && relay_endpoint.addr() == remote_addr {
            // libp2p reserves over the first direct connection, not a later duplicate.
            if swarm_control.state().relay_endpoint_active(remote_addr) {
                return;
            }
            swarm_control.state().record_relay_connection_established(
                peer_id,
                connection_id,
                remote_addr,
            );
            log::info!(
                "Relay carrier connection established peer={} transport={} connection_id={} addr={}",
                peer_id,
                transport_name(relay_endpoint.transport_kind()),
                connection_id,
                remote_addr
            );
            return;
        }
    }
}

pub(super) fn record_relay_connection_closed(
    swarm_control: &SwarmControl,
    peer_id: PeerId,
    connection_id: ConnectionId,
    remote_addr: &Multiaddr,
    cause: Option<String>,
) {
    if is_circuit_addr(remote_addr) {
        return;
    }

    for relay_endpoint in swarm_control.relay_peers.all_endpoints() {
        let Some(relay_peer_id) = relay_endpoint.peer_id() else {
            continue;
        };

        if relay_peer_id == peer_id && relay_endpoint.addr() == remote_addr {
            let closed_active_connection = swarm_control.state().record_relay_connection_closed(
                peer_id,
                connection_id,
                remote_addr,
            );
            if closed_active_connection {
                relay_endpoint.cancel_carrier_listener(swarm_control, connection_id);
                if let Some(next) = swarm_control
                    .state()
                    .get_connections_by_peer_id(&peer_id)
                    .into_iter()
                    .find(|record| {
                        record.connection_id != connection_id && record.multiaddr() == remote_addr
                    })
                {
                    swarm_control.state().record_relay_connection_established(
                        peer_id,
                        next.connection_id,
                        remote_addr,
                    );
                }
                log::warn!(
                    "Relay carrier connection closed peer={} transport={} connection_id={} addr={} cause={}",
                    peer_id,
                    transport_name(relay_endpoint.transport_kind()),
                    connection_id,
                    remote_addr,
                    cause.as_deref().unwrap_or("unknown")
                );
                if let Some(cause) = cause.as_deref() {
                    swarm_control
                        .state()
                        .record_relay_management_error(relay_endpoint.addr(), cause.to_string());
                }
                trigger_relay_reconcile(
                    swarm_control,
                    relay_endpoint,
                    crate::RelayManagementAction::DirectConnectionMissingReconcile,
                    format!(
                        "relay carrier connection closed peer={} connection_id={} cause={}",
                        peer_id,
                        connection_id,
                        cause.as_deref().unwrap_or("unknown")
                    ),
                );
            }
            return;
        }
    }
}

async fn ensure_relay_peer_reservation(
    swarm_control: &SwarmControl,
    group: &RelayPeerGroup,
) -> Result<RelayEndpoint> {
    if let Some(active_endpoint) = group
        .endpoints()
        .find(|endpoint| swarm_control.state().relay_endpoint_ready(endpoint.addr()))
        .cloned()
    {
        return Ok(active_endpoint);
    }

    // libp2p-relay reserves on the first direct connection. Dialling another
    // one cannot displace it. Leave unrelated streams intact and let normal
    // reconciliation retry after the blocking connection closes.
    if let Some(first) = swarm_control
        .state()
        .first_direct_connection(group.peer_id())
        && (!matches!(first.direction, crate::ConnectionDirection::Outbound)
            || !group.endpoints().any(|ep| ep.addr() == first.multiaddr()))
    {
        bail!(
            "Relay reservation deferred until direct connection {} closes: first connection is not a configured outbound carrier",
            first.connection_id
        );
    }

    let mut last_error = None;
    for endpoint in group.endpoints() {
        match try_relay_endpoint_reservation(swarm_control, endpoint).await {
            Ok(()) => return Ok(endpoint.clone()),
            Err(error) => {
                swarm_control
                    .state()
                    .record_relay_management_error(endpoint.addr(), error.to_string());
                log::debug!(
                    "Relay endpoint {} failed during UDP-first reservation attempt: {}",
                    endpoint.addr(),
                    error
                );
                last_error = Some(error);
            }
        }
    }

    match last_error {
        Some(error) => Err(error),
        None => bail!(
            "Relay peer {} has no usable relay endpoints",
            group.peer_id()
        ),
    }
}

async fn try_relay_endpoint_reservation(
    swarm_control: &SwarmControl,
    relay_endpoint: &RelayEndpoint,
) -> Result<()> {
    let relay_peer = relay_endpoint
        .peer_id()
        .ok_or_else(|| anyhow::anyhow!("Invalid relay address"))?;
    let relay_addr = relay_endpoint.addr().clone();

    close_other_relay_connections_for_peer(swarm_control, relay_peer, relay_endpoint.addr()).await;
    ensure_relay_endpoint_carrier(swarm_control, relay_peer, relay_addr.clone()).await?;

    let pending = PendingListener::start(swarm_control, relay_endpoint).await?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if pending.ready()? {
            pending.commit();
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("Timed out waiting for relay endpoint to become ready: {relay_addr}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn close_other_relay_connections_for_peer(
    swarm_control: &SwarmControl,
    relay_peer: PeerId,
    active_relay_addr: &Multiaddr,
) {
    let connection_ids = swarm_control
        .state()
        .list_relay_endpoint_statuses()
        .into_iter()
        .filter(|status| {
            status.relay_peer_id == Some(relay_peer) && status.relay_addr != *active_relay_addr
        })
        .filter_map(|status| status.current_direct_connection_id)
        .collect::<Vec<_>>();

    if connection_ids.is_empty() {
        return;
    }

    for connection_id in &connection_ids {
        match swarm_control.close_connection(*connection_id).await {
            Ok(true) => {
                log::debug!(
                    "Closing non-selected relay carrier connection {} for peer {} before reservation on {}",
                    connection_id,
                    relay_peer,
                    active_relay_addr
                );
            }
            Ok(false) => {
                log::debug!(
                    "Non-selected relay carrier connection {} for peer {} was already closing or absent",
                    connection_id,
                    relay_peer
                );
            }
            Err(error) => {
                log::debug!(
                    "Failed to close non-selected relay carrier connection {} for peer {} before reservation on {}: {}",
                    connection_id,
                    relay_peer,
                    active_relay_addr,
                    error
                );
            }
        }
    }

    tokio::time::sleep(Duration::from_millis(100)).await;
}

async fn ensure_relay_endpoint_carrier(
    swarm_control: &SwarmControl,
    relay_peer: PeerId,
    relay_addr: Multiaddr,
) -> Result<()> {
    if swarm_control.state().relay_endpoint_active(&relay_addr) {
        return Ok(());
    }

    let dial_result = swarm_control
        .invoke_swarm({
            let relay_addr = relay_addr.clone();
            move |swarm| {
                swarm.dial(
                    DialOpts::peer_id(relay_peer)
                        .addresses(vec![relay_addr])
                        .condition(PeerCondition::NotDialing)
                        .build(),
                )
            }
        })
        .await?;

    match dial_result {
        Ok(()) => {}
        Err(DialError::DialPeerConditionFalse(PeerCondition::NotDialing)) => {
            log::debug!(
                "Relay peer {relay_peer} already has an in-flight dial; waiting for carrier {}",
                relay_addr
            );
        }
        Err(error) => bail!("Failed to dial relay {relay_peer} via {relay_addr}: {error}"),
    }

    let deadline = Instant::now() + CARRIER_TIMEOUT;
    loop {
        if swarm_control.state().relay_endpoint_active(&relay_addr) {
            return Ok(());
        }

        if Instant::now() >= deadline {
            bail!("Timed out waiting for relay carrier {relay_peer} via {relay_addr}");
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub fn get_default_relay_addrs() -> Vec<Multiaddr> {
    vec![
        "/dns/relay.fungi.rs/udp/30001/quic-v1/p2p/16Uiu2HAmGXFS6aYsKKYRkEDo1tNigZKN8TAYrsfSnEdC5sZLNkiE"
            .parse()
            .unwrap(),
        "/dns/relay.fungi.rs/tcp/30001/p2p/16Uiu2HAmGXFS6aYsKKYRkEDo1tNigZKN8TAYrsfSnEdC5sZLNkiE"
            .parse()
            .unwrap(),
        "/dns/wss.fungi.rs/tcp/443/wss/p2p/16Uiu2HAmGXFS6aYsKKYRkEDo1tNigZKN8TAYrsfSnEdC5sZLNkiE"
            .parse()
            .unwrap(),
    ]
}

pub fn peer_addr_with_relay(peer_id: PeerId, relay: Multiaddr) -> Multiaddr {
    relay
        .with(Protocol::P2pCircuit)
        .with(Protocol::P2p(peer_id))
}

fn is_public_listen_addr(addr: &Multiaddr) -> bool {
    match addr.iter().next() {
        Some(Protocol::Ip4(ip)) => {
            !ip.is_loopback() && !ip.is_broadcast() && !ip.is_multicast() && !ip.is_unspecified()
        }
        Some(Protocol::Ip6(ip)) => {
            !ip.is_loopback()
                && !ip.is_unicast_link_local()
                && !ip.is_unique_local()
                && !ip.is_multicast()
                && !ip.is_unspecified()
        }
        _ => false,
    }
}

fn peer_id_from_addr(addr: &Multiaddr) -> Option<PeerId> {
    addr.iter().find_map(|protocol| match protocol {
        Protocol::P2p(peer_id) => Some(peer_id),
        _ => None,
    })
}

fn transport_name(kind: Option<RelayTransportKind>) -> &'static str {
    match kind {
        Some(RelayTransportKind::Ws) => "ws",
        Some(RelayTransportKind::Wss) => "wss",
        Some(RelayTransportKind::Tcp) => "tcp",
        Some(RelayTransportKind::Udp) => "udp",
        None => "unknown",
    }
}
