//! Relay-first session transport; a verified background P2P candidate upgrades in place.
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
use std::time::{Duration, Instant};
use rc_client_core::{p2p::{P2pCandidates, attempt_p2p_quic_client_mtls, attempt_p2p_quic_host_mtls}, relay_transport::{RelayRole, SessionMtlsBundle}, switchable_transport::{CandidateTransport, SwitchHandle, SwitchableTransport, TransportPathKind}};
use rc_net::{Role, Transport};

pub struct ActiveSwitch {
    handle: SwitchHandle,
    cancel: Arc<AtomicBool>,
}
impl ActiveSwitch {
    pub fn report(&self) {
        for event in self.handle.drain_path_events() {
            eprintln!("rc-bridge route={}", if event.kind == TransportPathKind::Relay { "relay" } else { "p2p" });
        }
    }
}
impl Drop for ActiveSwitch {
    fn drop(&mut self) { self.cancel.store(true, Ordering::Release); }
}

struct CancelOnError(Option<Arc<AtomicBool>>);
impl Drop for CancelOnError {
    fn drop(&mut self) { if let Some(cancel) = &self.0 { cancel.store(true, Ordering::Release); } }
}

/// 控制端在自动模式下，此刻该选哪条路。
#[derive(Debug, PartialEq, Eq)]
pub enum InitialPick {
    /// 继续等（两者都还没就绪，或要走保守路径等中继）。
    Wait,
    /// 用 P2P 作为初始路径。
    P2p,
    /// 用中继作为初始路径。
    Relay,
}

/// 保守判据：拿不到 NAT 画像却又要跨网，盲打洞几乎不可靠。
///
/// `Unknown` 通常意味着对端还是旧版（不上报 NAT/不支持 `RCP2 v2`）或服务端较旧。
/// 这种情况下两端选路策略容易不一致：本端走了 P2P、对端却在等/走中继，
/// 于是对端会在会话握手阶段直接关掉那条 P2P，表现为
/// `disconnected while waiting for Welcome`。
/// 因此盲打洞时优先中继，只有中继真的失败才退回 P2P。
pub fn blind_punch(candidates: &P2pCandidates) -> bool {
    use rc_client_core::nat::NatType;
    let unknown = matches!(candidates.self_nat_type, NatType::Unknown)
        || matches!(candidates.peer_nat_type, NatType::Unknown);
    let cross_network = candidates.peer_public_addr.is_some() || !candidates.peer_public_addrs.is_empty();
    unknown && cross_network
}

/// 决定控制端初始路径。
///
/// @param blind - 是否为盲打洞（见 [`blind_punch`]）。
/// @param elapsed - 本次选路已等待时长。
/// @param p2p_ready - P2P 候选已打通。
/// @param relay_ready - 中继已连通。
/// @param relay_failed - 中继这条路已失败（不会再就绪）。
#[allow(clippy::too_many_arguments)]
pub fn initial_pick(blind: bool, elapsed: Duration, p2p_ready: bool, relay_ready: bool, relay_failed: bool) -> InitialPick {
    if blind {
        // 盲打洞：中继优先；中继不可用才退回 P2P，别让两端各走一条。
        if relay_ready {
            return InitialPick::Relay;
        }
        if relay_failed && p2p_ready {
            return InitialPick::P2p;
        }
        return InitialPick::Wait;
    }
    if p2p_ready && elapsed < Duration::from_millis(400) {
        return InitialPick::P2p;
    }
    if elapsed >= Duration::from_millis(400) && relay_ready {
        return InitialPick::Relay;
    }
    if p2p_ready {
        return InitialPick::P2p;
    }
    InitialPick::Wait
}

pub fn connect(candidates: P2pCandidates, mtls: SessionMtlsBundle, relay_addr: &str, token: &str, role: RelayRole) -> Result<(Box<dyn Transport>, Option<ActiveSwitch>), String> {
    let cancel = Arc::new(AtomicBool::new(false));
    let mut guard = CancelOnError(Some(cancel.clone()));
    let bg_cancel = cancel.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    let bg_mtls = mtls.clone();
    let client = matches!(role, RelayRole::Client);
    // 打洞线程会拿走 candidates：选路策略要先留一份判据。
    let candidates_snapshot = candidates.clone();
    std::thread::Builder::new().name("rc-bridge-p2p-candidate".into()).spawn(move || {
        let result: Result<CandidateTransport, String> = (|| {
            let config = bg_mtls.to_quic_mtls_config()?;
            let budget = crate::p2p::PunchBudget::default();
            let port_hold = rc_client_core::signal_client::acquire_local_udp_port_for_p2p(candidates.local_udp_port);
            let connection = if client {
                attempt_p2p_quic_client_mtls(&candidates, budget.punch, budget.quic, &bg_cancel, Some(&config))
            } else {
                attempt_p2p_quic_host_mtls(&candidates, budget.punch, budget.quic, &bg_cancel, Some(&config))
            }?;
            let fp = connection.peer_mtls_identity().map(|id| id.cert_fingerprint_sha256.clone());
            if fp.is_none() { return Err("P2P candidate missing verified peer identity".into()); }
            Ok(CandidateTransport { transport: Box::new(crate::p2p::HeldP2p::new(connection, port_hold)), kind: TransportPathKind::P2p, mtls_verified: true, peer_cert_fingerprint: fp })
        })();
        let _ = tx.send(result);
    }).map_err(|e| e.to_string())?;
    // Both dials are concurrent; only ClientHello selects the Host's active path.
    // This is essential for old P2P-first peers and prevents split-brain selection.
    let (relay_tx, relay_rx) = mpsc::sync_channel(1);
    let relay_addr = relay_addr.to_owned();
    let token = token.to_owned();
    let relay_mtls = mtls.clone();
    let relay_cancel = cancel.clone();
    std::thread::Builder::new().name("rc-bridge-relay-candidate".into()).spawn(move || {
        let config = relay_mtls.to_relay_mtls_config(None);
        let result = rc_client_core::relay_transport::TcpRelayTransport::connect_mtls_cancellable(
            &relay_addr, role, &token, Duration::from_secs(20), relay_cancel, &config)
            .map(|t| Box::new(t) as Box<dyn Transport>).map_err(|e| e.to_string());
        let _ = relay_tx.send(result);
    }).map_err(|e| e.to_string())?;
    let started = Instant::now();
    let blind = client && blind_punch(&candidates_snapshot);
    let mut relay_failed = false;
    let mut ready_p2p = None;
    let mut ready_relay = None;
    let mut p2p_buf = Vec::new();
    let mut relay_buf = Vec::new();
    let (initial, kind, prebuf) = loop {
        if started.elapsed() > Duration::from_secs(25) {
            cancel.store(true, Ordering::Release);
            return Err("auto transport selection timed out".into());
        }
        if ready_p2p.is_none() {
            if let Ok(result) = rx.try_recv() {
                match result { Ok(t) => ready_p2p = Some(t), Err(e) => eprintln!("rc-bridge background P2P: {e}") }
            }
        }
        if ready_relay.is_none() {
            if let Ok(result) = relay_rx.try_recv() {
                match result {
                    Ok(t) => ready_relay = Some(t),
                    Err(e) => { relay_failed = true; eprintln!("rc-bridge background relay: {e}") }
                }
            }
        }
        if client {
            match initial_pick(blind, started.elapsed(), ready_p2p.is_some(), ready_relay.is_some(), relay_failed) {
                InitialPick::P2p => break (ready_p2p.take().unwrap().transport, TransportPathKind::P2p, Vec::new()),
                InitialPick::Relay => break (ready_relay.take().unwrap(), TransportPathKind::Relay, Vec::new()),
                InitialPick::Wait => {}
            }
        } else {
            if let Some(t) = &mut ready_p2p {
                if received_hello(&mut t.transport, &mut p2p_buf)? {
                    break (ready_p2p.take().unwrap().transport, TransportPathKind::P2p, p2p_buf);
                }
            }
            if let Some(t) = &mut ready_relay {
                if received_hello(t, &mut relay_buf)? { break (ready_relay.take().unwrap(), TransportPathKind::Relay, relay_buf); }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let (mut transport, handle) = SwitchableTransport::new(initial, if client { Role::Controller } else { Role::Host }, kind, true);
    transport.push_prebuffered_events(prebuf);
    eprintln!("rc-bridge route={}", if kind == TransportPathKind::Relay { "relay" } else { "p2p" });
    if kind == TransportPathKind::P2p {
        cancel.store(true, Ordering::Release);
        guard.0 = None;
        return Ok((Box::new(transport), Some(ActiveSwitch { handle, cancel })));
    }
    let worker_handle = handle.clone();
    let worker_cancel = cancel.clone();
    std::thread::Builder::new().name("rc-bridge-p2p-upgrade".into()).spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        let candidate = if let Some(candidate) = ready_p2p { candidate } else { loop {
            if worker_cancel.load(Ordering::Acquire) || Instant::now() >= deadline { return; }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(candidate)) => break candidate,
                Ok(Err(error)) => { eprintln!("rc-bridge background P2P: {error}"); return; }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        };
        while !worker_cancel.load(Ordering::Acquire) && Instant::now() < deadline {
            if worker_handle.is_switch_capable() {
                let result = if client { worker_handle.initiate_switch(candidate) } else { worker_handle.accept_switch_candidate(candidate) };
                if let Err(error) = result { eprintln!("rc-bridge P2P upgrade: {error}"); }
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }).map_err(|e| e.to_string())?;
    guard.0 = None;
    Ok((Box::new(transport), Some(ActiveSwitch { handle, cancel })))
}

fn received_hello(transport: &mut Box<dyn Transport>, prebuf: &mut Vec<rc_net::NetEvent>) -> Result<bool, String> {
    let events = transport.poll(Duration::from_millis(1)).map_err(|e| e.to_string())?;
    let mut hello = false;
    for event in events {
        if let rc_net::NetEvent::Reliable(ref bytes) = event {
            if !bytes.starts_with(b"RCSW") { hello = true; }
        }
        if let rc_net::NetEvent::Datagram(ref bytes) = event {
            if bytes.len() == 14 && bytes.starts_with(b"RCSW") && bytes[5] == 1 {
                let mut ack = bytes.clone(); ack[5] = 2; let _ = transport.send_datagram(&ack);
            }
        }
        prebuf.push(event);
    }
    Ok(hello)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidates(self_nat: rc_client_core::nat::NatType, peer_nat: rc_client_core::nat::NatType, peer_public: Option<&str>) -> P2pCandidates {
        P2pCandidates {
            self_nat_type: self_nat,
            peer_nat_type: peer_nat,
            peer_public_addr: peer_public.map(str::to_string),
            ..P2pCandidates::default()
        }
    }

    #[test]
    fn known_nat_still_allows_fast_p2p() {
        use rc_client_core::nat::NatType;
        let c = candidates(NatType::ConeVerified, NatType::ConeVerified, Some("1.2.3.4:9"));
        assert!(!blind_punch(&c));
        assert_eq!(initial_pick(false, Duration::from_millis(120), true, false, false), InitialPick::P2p);
        assert_eq!(initial_pick(false, Duration::from_millis(450), true, true, false), InitialPick::Relay);
    }

    #[test]
    fn unknown_nat_prefers_relay_even_if_p2p_is_ready() {
        use rc_client_core::nat::NatType;
        let c = candidates(NatType::Unknown, NatType::Unknown, Some("1.2.3.4:9"));
        assert!(blind_punch(&c));
        // 这条正是线上故障：本端 P2P 已通，对端却在等中继，握手阶段被关掉。
        assert_eq!(initial_pick(true, Duration::from_millis(50), true, false, false), InitialPick::Wait);
        assert_eq!(initial_pick(true, Duration::from_millis(900), true, true, false), InitialPick::Relay);
        assert_eq!(initial_pick(true, Duration::from_millis(900), true, false, true), InitialPick::P2p);
    }

    #[test]
    fn lan_only_unknown_nat_is_not_cross_network() {
        use rc_client_core::nat::NatType;
        let mut c = candidates(NatType::Unknown, NatType::Unknown, None);
        c.peer_lan_addrs = vec!["10.0.0.5:5000".into()];
        assert!(!blind_punch(&c), "没有公网候选就还是照常先试 P2P");
    }
}
