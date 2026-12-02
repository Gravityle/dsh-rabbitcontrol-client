//! P2P 打洞：用信令下发的候选地址打一条直连 QUIC（`RCP2` + BiDi mTLS）。
//!
//! 选路顺序是「局域网候选 → 公网候选」由 `rc-client-core` 的 `parse_candidate_addrs`
//! 决定；打洞成功后拿到的是完整 QUIC 传输（datagram 媒体 + reliable 控制 + urgent 输入），
//! 与中继那条路在会话层看来完全一样。
//!
//! 打洞失败（对端没有候选地址、NAT 打不通、超时）就由调用方退回中继。
//!
//! Core v0.2.28 起 `acquire_local_udp_port_for_p2p` 与 `LocalUdpPortHoldGuard` 已公开，
//! 因此这里自带一层包装保留端口暂停租约直到 QUIC 连接销毁，无需 vendor 补丁。

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use rc_client_core::p2p::{
    attempt_p2p_quic_client_mtls, attempt_p2p_quic_host_mtls, P2pCandidates, P2pQuicConnection,
};
use rc_client_core::relay_transport::SessionMtlsBundle;
use rc_client_core::signal_client::{acquire_local_udp_port_for_p2p, LocalUdpPortHoldGuard};
use rc_net::{NetEvent, NetStats, Transport, TransportRxDiag, TransportTxDiag};
use rc_types::Result;

/// 打洞得到的直连 QUIC 连接，外加 Core 的本地 UDP 探测端口暂停租约。
///
/// 打洞要独占绑定探测端口，Core 会在持有时暂停自己常驻的探测 socket。
/// 租约必须与连接同寿命：提前释放会让探测 socket 抢回端口、破坏在途 P2P 会话。
pub struct HeldP2p {
    conn: P2pQuicConnection,
    /// `Drop` 顺序：先销毁 `conn`（释放 UDP 端点），再归还租约重新绑定探测 socket。
    _port_hold: LocalUdpPortHoldGuard,
}

impl HeldP2p {
    /// 以连接和端口租约构造。
    pub fn new(conn: P2pQuicConnection, port_hold: LocalUdpPortHoldGuard) -> Self {
        Self { conn, _port_hold: port_hold }
    }

    /// 已验证的对端 mTLS 身份。
    pub fn peer_mtls_identity(&self) -> Option<rc_net::mtls::PeerMtlsIdentity> {
        self.conn.peer_mtls_identity()
    }
}

impl Transport for HeldP2p {
    fn send_datagram(&mut self, data: &[u8]) -> Result<()> {
        self.conn.send_datagram(data)
    }

    fn send_reliable(&mut self, data: &[u8]) -> Result<()> {
        self.conn.send_reliable(data)
    }

    fn send_reliable_urgent(&mut self, data: &[u8]) -> Result<()> {
        self.conn.send_reliable_urgent(data)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<NetEvent>> {
        self.conn.poll(timeout)
    }

    fn stats(&self) -> NetStats {
        self.conn.stats()
    }

    fn set_pacing_rate(&mut self, bps: u64) {
        self.conn.set_pacing_rate(bps)
    }

    fn tx_queued_bytes(&self) -> usize {
        self.conn.tx_queued_bytes()
    }

    fn tx_dropped_datagrams(&self) -> u64 {
        self.conn.tx_dropped_datagrams()
    }

    fn rx_loss_counters(&self) -> Option<(u64, u64)> {
        self.conn.rx_loss_counters()
    }

    fn tx_loss_rate(&self) -> f32 {
        self.conn.tx_loss_rate()
    }

    fn send_datagrams_batch(&mut self, datagrams: &[Vec<u8>]) -> Result<usize> {
        self.conn.send_datagrams_batch(datagrams)
    }

    fn send_datagrams_owned(&mut self, datagrams: Vec<Vec<u8>>) -> Result<usize> {
        self.conn.send_datagrams_owned(datagrams)
    }

    fn reliable_tx_queued_len(&self) -> usize {
        self.conn.reliable_tx_queued_len()
    }

    fn has_live_rtt(&self) -> bool {
        self.conn.has_live_rtt()
    }

    fn wake_handle(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.conn.wake_handle()
    }

    fn max_media_payload_hint(&self) -> Option<usize> {
        self.conn.max_media_payload_hint()
    }

    fn notify_fec_recovered(&mut self, header: &rc_proto::MediaHeader) {
        self.conn.notify_fec_recovered(header)
    }

    fn tx_diag_snapshot(&self) -> TransportTxDiag {
        self.conn.tx_diag_snapshot()
    }

    fn rx_diag_snapshot(&self) -> TransportRxDiag {
        self.conn.rx_diag_snapshot()
    }
}

/// 采用 Core 与原生客户端相同的跨公网 LAN 候选过滤，再交由 Core 排序和打洞。
pub fn filter_candidates(mut candidates: P2pCandidates, self_public: Option<&str>) -> P2pCandidates {
    let local: Vec<_> = self_public.into_iter().collect();
    let peer: Vec<_> = candidates.peer_public_addr.as_deref().into_iter()
        .chain(candidates.peer_public_addrs.iter().map(String::as_str)).collect();
    candidates.peer_lan_addrs = rc_client_core::p2p::filter_cross_site_lan_addrs(
        &candidates.peer_lan_addrs, &local, &peer,
    );
    eprintln!("rc-bridge P2P candidates: session={} local={:?} public={:?}/{:?} lan={:?} nat={:?}/{:?} start={:?} hmac={}",
        candidates.session_id, candidates.local_udp_port, candidates.peer_public_addr,
        candidates.peer_public_addrs, candidates.peer_lan_addrs, candidates.self_nat_type,
        candidates.peer_nat_type, candidates.start_after_ms, candidates.punch_secret.is_some());
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cross_site_filter_keeps_public_first_and_private_fallback() {
        let mut candidates = P2pCandidates::default();
        candidates.peer_public_addr = Some("203.0.113.9:5000".into());
        candidates.peer_public_addrs = vec!["[2606:4700::1]:5001".into()];
        candidates.peer_lan_addrs = vec!["192.168.1.1:5000".into()];
        candidates.peer_nat_port_delta = Some(2);
        candidates.self_nat_port_delta = Some(4);
        let filtered = filter_candidates(candidates, Some("198.51.100.2:4000"));
        // Core v0.2.28：公网候选排在前，私网地址作为最多 4 条低优先级兜底保留。
        assert_eq!(filtered.peer_public_addrs, ["[2606:4700::1]:5001"]);
        assert_eq!(filtered.peer_lan_addrs, ["192.168.1.1:5000"]);
        assert_eq!((filtered.self_nat_port_delta, filtered.peer_nat_port_delta), (Some(4), Some(2)));
    }

    #[test]
    fn same_public_ip_keeps_all_lan_candidates() {
        let mut candidates = P2pCandidates::default();
        candidates.peer_public_addr = Some("198.51.100.7:5000".into());
        candidates.peer_lan_addrs = vec!["192.168.1.10:5000".into(), "10.0.0.5:5001".into()];
        let filtered = filter_candidates(candidates, Some("198.51.100.7:4000"));
        assert_eq!(filtered.peer_lan_addrs.len(), 2);
    }
}

/// 一次打洞的时间预算。
pub struct PunchBudget {
    /// 打洞（UDP 探测对齐）上限。
    pub punch: Duration,
    /// 打洞成功后的 QUIC 握手上限。
    pub quic: Duration,
}

impl Default for PunchBudget {
    fn default() -> Self {
        Self {
            punch: rc_client_core::p2p::DEFAULT_PUNCH_TIMEOUT,
            quic: rc_client_core::p2p::DEFAULT_QUIC_HANDSHAKE_TIMEOUT,
        }
    }
}

/// 控制端打洞。
///
/// @param candidates - 信令下发的候选地址。
/// @param mtls - 双向 mTLS 材料（含预期对端）。
/// @param budget - 时间预算。
pub fn punch_client(
    candidates: &P2pCandidates,
    mtls: &SessionMtlsBundle,
    budget: &PunchBudget,
) -> Result<Box<dyn Transport>, String> {
    let config = mtls.to_quic_mtls_config()?;
    let cancel = AtomicBool::new(false);
    let port_hold = acquire_local_udp_port_for_p2p(candidates.local_udp_port);
    let connection = attempt_p2p_quic_client_mtls(
        candidates,
        budget.punch,
        budget.quic,
        &cancel,
        Some(&config),
    )?;
    report("控制端", &connection);
    Ok(Box::new(HeldP2p::new(connection, port_hold)))
}

/// 被控端打洞。
///
/// @param candidates - 信令下发的候选地址。
/// @param mtls - 双向 mTLS 材料（含预期对端）。
/// @param budget - 时间预算。
pub fn punch_host(
    candidates: &P2pCandidates,
    mtls: &SessionMtlsBundle,
    budget: &PunchBudget,
) -> Result<Box<dyn Transport>, String> {
    let config = mtls.to_quic_mtls_config()?;
    let cancel = AtomicBool::new(false);
    let port_hold = acquire_local_udp_port_for_p2p(candidates.local_udp_port);
    let connection = attempt_p2p_quic_host_mtls(
        candidates,
        budget.punch,
        budget.quic,
        &cancel,
        Some(&config),
    )?;
    report("被控端", &connection);
    Ok(Box::new(HeldP2p::new(connection, port_hold)))
}

fn report(side: &str, connection: &P2pQuicConnection) {
    eprintln!(
        "rc-bridge P2P：{side}打洞成功，对端 {}（RTT {}µs），mTLS 身份 {}",
        connection.peer_addr,
        connection.rtt_us,
        if connection.peer_mtls_identity().is_some() { "已验证" } else { "缺失" }
    );
}
