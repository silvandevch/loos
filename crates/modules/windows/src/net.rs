//! The network stack as the Winsock layer sees it.
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr};
use lkm_net::net_stack;
use loos_net::tcp::State;

pub(crate) struct KNet;

impl loos_winrt::ws2::NetOps for KNet {
    fn poll(&mut self, now_ms: u64) {
        lkm_net::poll(now_ms);
    }
    fn tcp_connect(&mut self, ip: [u8; 4], port: u16) -> Option<usize> {
        net_stack()?.tcp_connect(IpAddr::V4(Ipv4Addr::from(ip)), port).ok()
    }
    fn tcp_state(&mut self, h: usize) -> loos_winrt::ws2::TcpState {
        use loos_winrt::ws2::TcpState as T;
        let Some(s) = net_stack() else { return T::Failed };
        match s.tcp_state(h) {
            Some(State::SynSent | State::SynRcvd) => T::Connecting,
            Some(State::Closed) | None => if s.tcp_failure(h).is_some() { T::Failed } else { T::Closed },
            Some(State::Listen) => T::Connecting,
            Some(_) => T::Established,
        }
    }
    fn tcp_send(&mut self, h: usize, data: &[u8]) -> Option<usize> {
        net_stack()?.tcp_send(h, data).ok()
    }
    fn tcp_recv(&mut self, h: usize, buf: &mut [u8]) -> usize {
        net_stack().and_then(|s| s.tcp_recv(h, buf).ok()).unwrap_or(0)
    }
    fn tcp_eof(&mut self, h: usize) -> bool {
        net_stack().is_some_and(|s| s.tcp_eof(h))
    }
    fn tcp_readable(&mut self, h: usize) -> bool {
        // A listener is readable when a connection waits; a stream when data is queued.
        net_stack().is_some_and(|s| s.tcp_pending(h))
    }
    fn tcp_close(&mut self, h: usize) {
        if let Some(s) = net_stack() {
            let _ = s.tcp_close(h);
        }
    }
    fn tcp_listen(&mut self, port: u16) -> Option<usize> {
        net_stack()?.tcp_listen(port).ok()
    }
    fn tcp_accept(&mut self, l: usize) -> Option<usize> {
        net_stack()?.tcp_accept(l)
    }
    fn udp_bind(&mut self, port: u16) -> Option<usize> {
        net_stack()?.udp_bind(port).ok()
    }
    fn udp_send(&mut self, h: usize, ip: [u8; 4], port: u16, data: &[u8]) -> bool {
        net_stack().is_some_and(|s| s.udp_send(h, IpAddr::V4(Ipv4Addr::from(ip)), port, data).is_ok())
    }
    fn udp_recv(&mut self, h: usize) -> Option<([u8; 4], u16, Vec<u8>)> {
        let (ip, port, d) = net_stack()?.udp_recv(h)?;
        match ip {
            IpAddr::V4(v) => Some((v.octets(), port, d)),
            IpAddr::V6(_) => None,
        }
    }
    fn dns_server(&self) -> [u8; 4] {
        lkm_net::dns_server().unwrap_or([10, 0, 2, 3])
    }
}
