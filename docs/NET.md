# Network stack (`crates/loos-net`)

Safe `no_std` Rust TCP/IP stack, written from the RFCs. No I/O of its own: NIC drivers
(`loos-drivers` e1000 / virtio-net) hand frames to `Stack::rx` and drain `Stack::pop_tx`; time is
fed to `Stack::poll(ms)`.

| Layer | Support |
|---|---|
| Link | Ethernet II, ARP (RFC 826), IPv6 NDP NS/NA (RFC 4861) |
| IP | IPv4 + IPv6, header/checksum validation, source selection, longest-prefix routing with gateways and metrics, loopback (127/8, ::1) |
| ICMP | v4/v6 echo, v4 port-unreachable |
| UDP | bind / send / recv, checksums (mandatory on v6) |
| TCP | full state machine, passive/active open, backlog, RST on closed port, go-back-N retransmit with exponential RTO, flow control + zero-window recovery, TIME-WAIT, fixed MSS 1400 |

Not implemented (by design, v1): IP forwarding, fragmentation/reassembly, IPv6 extension headers,
TCP options (SACK, window scaling, timestamps), congestion control beyond the retransmit backoff,
DHCPv6/SLAAC. DHCPv4/DNS/firewall live in `src/net/` (C) and sit on top of the UDP API.

Tests: `cargo test -p loos-net` — loopback TCP echo (v4+v6, 300 kB), two hosts on a simulated wire
with ARP/NDP, 1-in-7 frame loss transfer, routing, ICMP/UDP.

## Kernel integration
The module `net` (`crates/modules/net`) owns the stack: polling, DHCP, web requests and sockets for the compatibility layers.
The NIC drivers `e1000` and `virtio-net` register with it and pull it in as a dependency. When the last NIC goes, its
connections end; `net` can then be unloaded. In QEMU, take `virtio-net` (`boot/run-desktop.sh` does): sending through its `e1000`
occupies the processor, with the kernel lock, until QEMU has passed the packet on. Packets that arrive together get one
acknowledgement (`Stack::rx_more`). `net.hard_off` keeps it from sending anything from the start on.

The web client (`web.rs`) speaks HTTP/1.1 with chunked answers, keeps a connection open for the next request to the same server
(a package takes 0.2 s then), and takes files up to 512 MiB for the Store (bigger ones are asked for in pieces). TLS (`crates/loos-security/src/tls.rs`) is 1.3 with
X25519, P-256 or P-384, and 1.2 for servers that have nothing newer: ECDHE with AES-128-GCM and the extended master secret only.
