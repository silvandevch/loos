//! Native HTTP/1.1 and HTTPS client for the browser: DNS over the stack's UDP, TCP, TLS 1.3 (`loos-security`) against the
//! embedded root store, redirects, `Content-Length` and chunked bodies. It waits for the
//! server, bounded by timeouts: call it from a thread (`kernel::thread`), which others work beside and can cancel. Results go back to the browser deflate-compressed, the same contract `web.rs` used.

use super::*;
use alloc::format;
use alloc::string::ToString;
use alloc::vec;
use kernel::thread;
use loos_security::tls::TlsClient;
use loos_security::x509::RootStore;

extern "C" {
    fn krandom(out: *mut u8, n: usize);
    fn rtc_unix() -> u64;
}

const ROOTS: &[u8] = include_bytes!("../../../../certs/roots.bin");
/// Largest page fetched for the browser.
pub const MAX_BODY: usize = 4 * 1024 * 1024;
/// Largest file for the package installers.
const MAX_FILE: usize = 512 << 20;
const MAX_REDIRECTS: usize = 6;
const CONNECT_MS: u64 = 10_000;
const IDLE_MS: u64 = 15_000;
/// RTC clocks on VMs often run on local time rather than UTC; accept certificates that are "not yet valid" by up to this much.
const CLOCK_SLACK_S: i64 = 14 * 3600;

static LAST_ERROR: Global<String> = Global::new(String::new());

fn fail<T>(msg: impl Into<String>) -> Result<T, String> {
    Err(msg.into())
}

fn now_ms() -> u64 {
    u64::from(kernel::log::now_ms())
}

/// Waits a moment for the network. Others have the kernel meanwhile, so nothing of the network's state is kept across it.
fn wait() -> Result<(), String> {
    if thread::cancelled() {
        return fail("stopped");
    }
    poll(now_ms()); // what was sent goes out now
    thread::sleep_us(300);
    Ok(())
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    // SAFETY: b is N writable bytes.
    unsafe { krandom(b.as_mut_ptr(), N) };
    b
}

fn roots() -> RootStore {
    let mut store = RootStore::new();
    let mut d = ROOTS;
    while d.len() > 4 {
        let n = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as usize;
        let Some(der) = d.get(4..4 + n) else { break };
        let _ = store.add_root(der); // roots with key types we cannot verify are skipped
        d = &d[4 + n..];
    }
    store
}

struct Url {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_url(u: &str) -> Result<Url, String> {
    let (https, rest) = if let Some(r) = u.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = u.strip_prefix("http://") {
        (false, r)
    } else {
        return fail("only http:// and https:// addresses can be loaded");
    };
    let (auth, path) = match rest.find(['/', '?', '#']) {
        Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], rest[i..].to_string()),
        Some(i) => (&rest[..i], format!("/{}", &rest[i..])),
        None => (rest, "/".to_string()),
    };
    let path = path.split('#').next().unwrap_or("/").to_string();
    let auth = auth.rsplit('@').next().unwrap_or(auth);
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => (h, p.parse::<u16>().map_err(|_| "bad port".to_string())?),
        _ => (auth, if https { 443 } else { 80 }),
    };
    if host.is_empty() {
        return fail("the address has no host name");
    }
    Ok(Url { https, host: host.to_string(), port, path })
}

fn resolve(host: &str) -> Result<[u8; 4], String> {
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(ip.octets());
    }
    let Some(n) = NET.get().as_mut() else { return fail("no network adapter") };
    let dns = n.cfg.dns.to_be_bytes();
    if n.cfg.ip == 0 {
        return fail("the network is not configured (no DHCP lease yet)");
    }
    let id = 0x4c00 | (now_ms() as u16 & 0xff);
    let port = 41000 + (now_ms() % 1000) as u16;
    let udp = n.stack.udp_bind(port).map_err(|_| "cannot open a DNS socket".to_string())?;
    let q = loos_net::dns::dns_query(host, id);
    let t0 = now_ms();
    let mut last_send = None::<u64>;
    let res = loop {
        wait()?;
        let Some(n) = NET.get().as_mut() else { return fail("the network went away") };
        if last_send.is_none_or(|t| now_ms() - t > 1500) {
            if now_ms() - t0 > 6000 {
                break fail(format!("DNS server {}.{}.{}.{} did not answer", dns[0], dns[1], dns[2], dns[3]));
            }
            let _ = n.stack.udp_send(udp, IpAddr::V4(Ipv4Addr::from(dns)), 53, &q);
            last_send = Some(now_ms());
        }
        let (mut found, mut nx) = (None, false);
        while let Some((_, _, data)) = n.stack.udp_recv(udp) {
            match loos_net::dns::dns_answer(&data, id) {
                Ok(Some(ip)) => found = Some(ip),
                Err(()) => nx = true,
                Ok(None) => {}
            }
        }
        if let Some(ip) = found {
            break Ok(ip);
        }
        if nx {
            break fail(format!("the name {host} does not exist (DNS)"));
        }
    };
    if let Some(n) = NET.get().as_mut() {
        n.stack.udp_close(udp);
    }
    res
}

/// A connected socket, with TLS on top for https.
struct Conn<'a> {
    h: usize,
    tls: Option<TlsClient<'a>>,
}

fn net() -> Result<&'static mut NetState, String> {
    NET.get().as_mut().ok_or_else(|| "no network adapter".to_string())
}

fn tcp_write(h: usize, mut data: &[u8]) -> Result<(), String> {
    let t0 = now_ms();
    while !data.is_empty() {
        let n = net()?.stack.tcp_send(h, data).map_err(|_| "connection closed while sending".to_string())?;
        data = &data[n..];
        poll(now_ms());
        if n == 0 {
            wait()?;
            if net()?.stack.tcp_failure(h).is_some() {
                return fail("connection reset while sending");
            }
            if now_ms() - t0 > IDLE_MS {
                return fail("timed out sending the request");
            }
        }
    }
    Ok(())
}

impl Conn<'_> {
    /// Reads whatever is available, or waits a moment; decrypted if TLS. Returns false at end of stream.
    fn read(&mut self, out: &mut Vec<u8>) -> Result<bool, String> {
        let mut buf = vec![0u8; 64 << 10];
        let mut got = 0;
        while got < buf.len() {
            match net()?.stack.tcp_recv(self.h, &mut buf[got..]).map_err(|_| "connection lost".to_string())? {
                0 => break,
                n => got += n,
            }
        }
        if got > 0 {
            if !thread::moved(got as u64) {
                return fail("stopped");
            }
            poll(now_ms()); // the window is open again
            match &mut self.tls {
                Some(t) => {
                    // Certificates and ciphers take a while, and nothing of anybody else's.
                    let reply = thread::outside(|| t.feed(&buf[..got])).map_err(|e| format!("TLS error: {e:?}"))?;
                    if !reply.is_empty() {
                        tcp_write(self.h, &reply)?;
                    }
                    out.extend_from_slice(&t.take_app());
                }
                None => out.extend_from_slice(&buf[..got]),
            }
            return Ok(true);
        }
        let n = net()?;
        if n.stack.tcp_eof(self.h) {
            return Ok(false);
        }
        if let Some(f) = n.stack.tcp_failure(self.h) {
            return fail(format!("connection failed: {f:?}"));
        }
        wait()?;
        Ok(true)
    }

    fn close(mut self) {
        if let Some(t) = self.tls.as_mut() {
            let bye = t.close();
            if let Ok(n) = net() {
                let _ = n.stack.tcp_send(self.h, &bye);
            }
        }
        if let Ok(n) = net() {
            let _ = n.stack.tcp_close(self.h);
        }
    }

    fn write(&mut self, data: &[u8]) -> Result<(), String> {
        match &mut self.tls {
            Some(t) => {
                let rec = t.send_app(data).map_err(|e| format!("TLS error: {e:?}"))?;
                tcp_write(self.h, &rec)
            }
            None => tcp_write(self.h, data),
        }
    }
}

struct Response {
    status: u16,
    location: Option<String>,
    body: Vec<u8>,
}

fn header<'a>(h: &'a str, name: &str) -> Option<&'a str> {
    h.lines().skip(1).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then_some(v.trim())
    })
}

/// A chunked body on its way: what is decoded, and how far.
#[derive(Default)]
struct Chunks {
    out: Vec<u8>,
    at: usize,
}
impl Chunks {
    /// Goes on with the body `d` as far as it is there. `Some(true)` once the last chunk has arrived, `None` if it is none.
    fn go_on(&mut self, d: &[u8]) -> Option<bool> {
        loop {
            let rest = &d[self.at..];
            let Some(eol) = rest.windows(2).take(1024).position(|w| w == b"\r\n") else { return (rest.len() < 1024).then_some(false) };
            let size = usize::from_str_radix(core::str::from_utf8(&rest[..eol]).ok()?.split(';').next()?.trim(), 16).ok()?;
            if size == 0 {
                return Some(true);
            }
            let from = eol + 2;
            let end = from.checked_add(size)?;
            if rest.len() < end.checked_add(2)? {
                return Some(false);
            }
            self.out.extend_from_slice(&rest[from..end]);
            self.at += end + 2;
        }
    }
}

/// The certificate authorities, read once: that takes longer than a small download.
fn root_store() -> &'static RootStore {
    static STORE: Global<Option<&'static RootStore>> = Global::new(None);
    if let Some(s) = *STORE.get() {
        return s;
    }
    let s: &'static RootStore = alloc::boxed::Box::leak(alloc::boxed::Box::new(thread::outside(roots)));
    *STORE.get() = Some(s);
    s
}

/// A connection the server keeps open for the next request to it, and since when: many small files come from one place.
struct Idle {
    to: (bool, String, u16),
    conn: Conn<'static>,
    since: u64,
}
static IDLE: Global<Option<Idle>> = Global::new(None);
/// How long it is kept.
const KEEP_MS: u64 = 4_000;

/// Closes the connection that is kept when nobody came for it in time (or, with `all`, at once).
pub fn tidy(all: bool) {
    if IDLE.get().as_ref().is_some_and(|i| all || now_ms().wrapping_sub(i.since) > KEEP_MS) {
        if let Some(i) = IDLE.get().take() {
            i.conn.close();
        }
    }
}
fn kept(u: &Url) -> Option<Conn<'static>> {
    let i = IDLE.get().take()?;
    let open = net().ok().is_some_and(|n| n.stack.tcp_state(i.conn.h) == Some(State::Established) && !n.stack.tcp_eof(i.conn.h));
    if open && i.to.0 == u.https && i.to.1 == u.host && i.to.2 == u.port {
        return Some(i.conn);
    }
    i.conn.close();
    None
}

fn connect(u: &Url) -> Result<Conn<'static>, String> {
    let roots = root_store();
    let ip = resolve(&u.host)?;
    let h = net()?.stack.tcp_connect(IpAddr::V4(Ipv4Addr::from(ip)), u.port).map_err(|_| "no route to the host".to_string())?;
    let t0 = now_ms();
    loop {
        wait()?;
        match net()?.stack.tcp_state(h) {
            Some(State::Established) => break,
            Some(State::Closed) | None => return fail(format!("{} refused or dropped the connection", u.host)),
            _ => {}
        }
        if now_ms() - t0 > CONNECT_MS {
            return fail(format!("timed out connecting to {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], u.port));
        }
    }
    let now = unsafe { rtc_unix() } as i64 + CLOCK_SLACK_S;
    let mut c = Conn { h, tls: None };
    if u.https {
        let mut t = TlsClient::new(&u.host, roots, now, random::<32>(), random::<32>());
        tcp_write(h, &t.start())?;
        c.tls = Some(t);
        let mut sink = Vec::new();
        let t1 = now_ms();
        while !c.tls.as_ref().is_some_and(|t| t.is_established()) {
            if !c.read(&mut sink)? {
                return fail("the server closed the connection during the TLS handshake");
            }
            if now_ms() - t1 > CONNECT_MS + 8000 {
                return fail("TLS handshake timed out");
            }
        }
    }
    Ok(c)
}

fn get_once(u: &Url, max_body: usize, extra: &str, send: Option<&str>) -> Result<Response, String> {
    if let Some(c) = kept(u) {
        let mut answered = false;
        match ask(c, u, max_body, extra, send, &mut answered) {
            // The server had closed it just then: that says nothing about the request.
            Err(_) if !answered && !thread::cancelled() => {}
            r => return r,
        }
    }
    let c = connect(u)?;
    ask(c, u, max_body, extra, send, &mut false)
}

/// Sends the request and reads the answer; `answered` once anything came.
fn ask(mut c: Conn<'static>, u: &Url, max_body: usize, extra: &str, send: Option<&str>, answered: &mut bool) -> Result<Response, String> {
    let extra = if extra.is_empty() { String::new() } else { format!("\r\n{extra}") };
    let (method, body) = send.map_or(("GET", String::new()), |b| ("POST", format!("Content-Type: application/json\r\nContent-Length: {}\r\n", b.len())));
    let req = format!(
        "{method} {} HTTP/1.1\r\nHost: {}{}\r\nUser-Agent: LoOS-Package/1.0\r\nAccept: */*\r\nAccept-Language: en\r\nAccept-Encoding: identity\r\n{body}Connection: keep-alive\r\n\r\n{}",
        u.path, u.host, extra, send.unwrap_or("")
    );
    c.write(req.as_bytes())?;
    let mut raw = Vec::new();
    let mut idle = now_ms();
    let mut looked = usize::MAX;
    let mut chunks = Chunks::default();
    // Whether what is there has not been looked at since `raw` grew.
    let mut again = false;
    'more: loop {
        let before = raw.len();
        let open = again || c.read(&mut raw)?;
        if raw.len() != before {
            idle = now_ms();
        }
        if raw.len() == looked && open && !core::mem::take(&mut again) {
            if now_ms() - idle > IDLE_MS {
                return fail("the server stopped sending data");
            }
            continue; // nothing new to look at
        }
        looked = raw.len();
        *answered |= looked > 0;
        if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = core::str::from_utf8(&raw[..end]).map_err(|_| "bad response header".to_string())?;
            let body = &raw[end + 4..];
            let complete = if header(head, "transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked")) {
                match chunks.go_on(body) {
                    Some(true) => Some(None),
                    Some(false) if open => None,
                    _ => return fail("the server's answer broke off"),
                }
            } else if let Some(n) = header(head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
                if n > max_body {
                    return fail("the file is larger than allowed here");
                }
                let all = end + 4 + n;
                if raw.capacity() < all {
                    // In one go: growing step by step would need three times the memory in the end.
                    let more = all - raw.len();
                    if raw.try_reserve_exact(more).is_err() {
                        return fail(format!("there is not enough free memory for this download ({} MB)", n >> 20));
                    }
                    again = true;
                    continue 'more;
                }
                (body.len() >= n).then_some(Some(n))
            } else if !open {
                Some(Some(body.len()))
            } else {
                None
            };
            if complete.is_none() && !open {
                return fail("the connection broke before everything had arrived");
            }
            if let Some(len) = complete {
                let status = head.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
                let location = header(head, "location").map(|s| s.to_string());
                let used = end + 4 + len.unwrap_or(chunks.at);
                let framed = len.is_none() || header(head, "content-length").is_some();
                // (After chunks comes an empty line, which may not be here yet.)
                let clean = if len.is_some() { raw.len() == used } else { raw[used..] == *b"0\r\n\r\n" };
                if open && framed && clean && head.starts_with("HTTP/1.1") && !header(head, "connection").is_some_and(|v| v.eq_ignore_ascii_case("close")) {
                    if let Some(old) = IDLE.get().replace(Idle { to: (u.https, u.host.clone(), u.port), conn: c, since: now_ms() }) {
                        old.conn.close();
                    }
                } else {
                    c.close();
                }
                // Taken over, not copied: installers are large.
                let body = len.map_or(chunks.out, |n| {
                    raw.drain(..end + 4);
                    raw.truncate(n);
                    raw
                });
                return Ok(Response { status, location, body });
            }
        } else if !open {
            return fail("the server closed the connection without answering");
        }
        if raw.len() > max_body + 65536 {
            return fail("the page is too large");
        }
        if now_ms() - idle > IDLE_MS {
            return fail("the server stopped sending data");
        }
    }
}

fn absolute(base: &Url, loc: &str) -> String {
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return loc.to_string();
    }
    let scheme = if base.https { "https" } else { "http" };
    let default = if base.https { 443 } else { 80 };
    let port = if base.port == default { String::new() } else { format!(":{}", base.port) };
    if let Some(r) = loc.strip_prefix("//") {
        return format!("{scheme}://{r}");
    }
    if loc.starts_with('/') {
        return format!("{scheme}://{}{port}{loc}", base.host);
    }
    let dir = base.path.rsplit_once('/').map_or("", |(d, _)| d);
    format!("{scheme}://{}{port}{dir}/{loc}", base.host)
}

/// GETs `url`, following redirects. Returns the body and the final URL. With `pages`, a server's error page is a result too.
fn get_with_limit(url: &str, max_body: usize, extra: &str, send: Option<&str>, pages: bool) -> Result<(Vec<u8>, String), String> {
    let mut cur = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let u = parse_url(&cur)?;
        let r = get_once(&u, max_body, extra, send)?;
        match r.status {
            301 | 302 | 303 | 307 | 308 => {
                let Some(l) = r.location else { return fail("redirect without a Location") };
                cur = absolute(&u, &l);
            }
            200..=299 => {
                if r.body.len() > max_body {
                    return fail("the response is larger than the requested limit");
                }
                return Ok((r.body, cur));
            }
            s => {
                // Error pages are still pages: show what the server sent.
                if r.body.is_empty() || !pages {
                    return fail(format!("the server answered HTTP {s}"));
                }
                return Ok((r.body, cur));
            }
        }
    }
    fail("too many redirects")
}

/// Raw deflate using only stored blocks. The browser needs a valid deflate stream, not a small one, and the real compressor
/// needs more stack than the boot kernel has to spare.
fn deflate_stored(d: &[u8]) -> Vec<u8> {
    let mut z = Vec::with_capacity(d.len() + d.len() / 65535 * 5 + 8);
    let mut chunks = d.chunks(65535).peekable();
    if chunks.peek().is_none() {
        z.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(c) = chunks.next() {
        z.push(u8::from(chunks.peek().is_none()));
        z.extend_from_slice(&(c.len() as u16).to_le_bytes());
        z.extend_from_slice(&(!(c.len() as u16)).to_le_bytes());
        z.extend_from_slice(c);
    }
    z
}

/// Why nothing was fetched.
pub struct Failure {
    pub reason: String,
    /// There is no network at all: the browser may use the development bridge instead. Never while the hard switch is on,
    /// because the bridge is a way onto the network too.
    pub offline: bool,
}

/// Fetches a URL: the body (at most `max` bytes) and the address it came from in the end. `headers` are extra request
/// lines, each ending in CR LF.
pub fn fetch(url: &str, max: usize, headers: &str) -> Result<(Vec<u8>, String), Failure> {
    get(url, max, headers, None, true)
}
/// Fetches a file: unlike with [`fetch`], a server's error page is a failure.
pub fn fetch_file(url: &str, max: usize) -> Result<Vec<u8>, Failure> {
    get(url, max, "", None, false).map(|(body, _)| body)
}
fn get(url: &str, max: usize, headers: &str, send: Option<&str>, pages: bool) -> Result<(Vec<u8>, String), Failure> {
    let r = if off() {
        Err(Failure { reason: "The network is switched off. Turn it on from the bar or in Settings, Privacy.".into(), offline: false })
    } else {
        net_ready().map_err(|reason| Failure { reason, offline: true }).and_then(|()| get_with_limit(url, max, headers, send, pages).map_err(|reason| Failure { reason, offline: false }))
    };
    if let Err(f) = &r {
        *LAST_ERROR.get() = f.reason.clone();
    }
    r
}

fn net_ready() -> Result<(), String> {
    let Some(n) = NET.get().as_ref() else {
        let ids: Vec<_> = kernel::pci::scan().iter().filter(|d| d.class == 2).map(|d| format!("{:04x}:{:04x}", d.vendor, d.device)).collect();
        return Err(if ids.is_empty() {
            "No network adapter was found. Add one to the virtual machine: virtio-net or e1000.".into()
        } else {
            format!("No driver is loaded for the network adapters here (PCI {}). LoOS supports virtio-net and Intel e1000 and e1000e (8086:100e, 100f, 10d3).", ids.join(", "))
        });
    };
    if n.cfg.ip == 0 {
        return Err(format!(
            "The network adapter is present but DHCP has not answered (link {}, {} frames sent, {} received). Check that the VM network is NAT or bridged and connected.",
            if n.link { "up" } else { "down" }, n.tx, n.rx
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------- C ABI for `loos-shell`'s web layer

/// # Safety
/// `s` is NUL-terminated or null, and outlives the result.
unsafe fn text<'a>(s: *const u8) -> Option<&'a str> {
    // SAFETY: per contract.
    if s.is_null() { Some("") } else { unsafe { core::ffi::CStr::from_ptr(s.cast()) }.to_str().ok() }
}

/// Copies `s` and a NUL into `out`, cut to `cap`; returns the length.
///
/// # Safety
/// `out` is writable for `cap` bytes.
unsafe fn put(out: *mut u8, cap: usize, s: &str) -> usize {
    let n = s.len().min(cap.saturating_sub(1));
    if cap > 0 {
        // SAFETY: n < cap.
        unsafe {
            core::ptr::copy_nonoverlapping(s.as_ptr(), out, n);
            *out.add(n) = 0;
        }
    }
    n
}

/// Hands over a result: 1, 0 without a network, -1 for other failures (reason: [`loos_net_last_error`]).
unsafe fn give(r: Result<(Vec<u8>, String), Failure>, out: *mut u8, cap: usize, out_len: *mut usize, final_url: *mut u8, final_cap: usize) -> i32 {
    match r {
        Ok((body, _)) if body.len() > cap => {
            *LAST_ERROR.get() = "The page is too large to display.".into();
            -1
        }
        Ok((body, url)) => {
            // SAFETY: the callers' buffers, checked above.
            unsafe {
                core::ptr::copy_nonoverlapping(body.as_ptr(), out, body.len());
                *out_len = body.len();
                put(final_url, final_cap, &url);
            }
            1
        }
        Err(f) => if f.offline { 0 } else { -1 },
    }
}

/// A page for the browser: `out` gets it as raw deflate, `raw_len` its real size.
///
/// # Safety
/// `url` is NUL-terminated; `out`/`final_url` are writable for their stated capacities; the length pointers are valid.
#[no_mangle]
pub unsafe extern "C" fn loos_net_fetch(url: *const u8, out: *mut u8, cap: usize, out_len: *mut usize, raw_len: *mut usize, final_url: *mut u8, final_cap: usize) -> i32 {
    // SAFETY: per contract.
    let Some(url) = (unsafe { text(url) }) else { return -1 };
    let r = fetch(url, MAX_BODY, "").map(|(body, end)| {
        // SAFETY: per contract.
        unsafe { *raw_len = body.len().max(1) };
        (deflate_stored(&body), end)
    });
    // SAFETY: per contract.
    unsafe { give(r, out, cap, out_len, final_url, final_cap) }
}

/// A file, as it is, with a caller-selected limit. With `json`, the answer to that text. A server's error page is a failure.
/// `out` takes over what came: nobody knows beforehand how much that is.
///
/// # Safety
/// `url`, `headers` and `json` are NUL-terminated or null; `out` is the caller's own.
#[no_mangle]
pub unsafe extern "C" fn loos_net_fetch_raw(url: *const u8, out: *mut Vec<u8>, headers: *const u8, json: *const u8, max_body: usize) -> i32 {
    // SAFETY: per contract.
    let (Some(url), Some(headers), Some(send)) = (unsafe { (text(url), text(headers), text(json)) }) else { return -1 };
    // A header block must not end the request or start a second one.
    if headers.contains("\r\n\r\n") || headers.contains('\n') && !headers.contains("\r\n") {
        return -1;
    }
    match get(url, max_body.min(MAX_FILE), headers, Some(send).filter(|s| !s.is_empty()), false) {
        Ok((body, _)) => {
            // SAFETY: per contract.
            unsafe { *out = body };
            1
        }
        Err(f) => if f.offline { 0 } else { -1 },
    }
}

/// The reason of the last failure. Returns its length.
///
/// # Safety
/// `out` must be writable for `cap` bytes.
#[no_mangle]
pub unsafe extern "C" fn loos_net_last_error(out: *mut u8, cap: usize) -> usize {
    // SAFETY: per contract.
    unsafe { put(out, cap, LAST_ERROR.get()) }
}
