//! The two message buses ([`crate::dbus`]) at their sockets, and the programs that are started because somebody needs them.
use super::*;
use crate::apis::{Ask, Net, World};
use crate::dbus::{Bus, Note};
use crate::xwm::Xwm;

/// The sockets that are there without a program behind them, by their place in `socks`.
pub(super) const SESSION_BUS: &str = "unix:/run/user/1000/bus";
/// See [`SESSION_BUS`].
pub(super) const SYSTEM_BUS: &str = "unix:/run/dbus/system_bus_socket";

/// Where X11 programs connect: a file, and a name.
pub(super) const X_SOCKETS: [&str; 2] = ["unix:/tmp/.X11-unix/X0", "unix:\0/tmp/.X11-unix/X0"];
/// Places of [`X_SOCKETS`] in `socks`.
pub(super) const X_LISTEN: core::ops::Range<usize> = 3..5;
const XWAYLAND: &str = "/usr/bin/Xwayland";

/// The X server that runs, and its window manager.
pub(super) struct X11 {
    pid: Pid,
    /// The window manager's end of its connection.
    wm: usize,
    xwm: Xwm,
}

pub(super) struct Buses {
    pub(super) bus: [Bus<FileRef>; 2],
    /// Services on their way: process, bus, name.
    started: Vec<(Pid, usize, String)>,
    /// What `/usr/share/dbus-1/services` says: name, command.
    files: Option<(u64, BTreeMap<String, String>)>,
    /// The surroundings services are started with: those of the last program that was started for the user.
    env: Vec<String>,
    x11: Option<X11>,
    /// The listening sockets for X11 stay open when a server goes.
    x_listen: Vec<FileRef>,
}
impl Buses {
    pub(super) fn new() -> Self {
        let guid = |n: u8| format!("10057e57{n:024x}");
        Buses { bus: [Bus::new(guid(1), true), Bus::new(guid(2), false)], started: Vec::new(), files: None, env: Vec::new(), x11: None, x_listen: Vec::new() }
    }
}

impl<F: LinFs> LinSystem<F> {
    /// Whether X11 programs can run: the X server is installed.
    pub fn has_x11(&mut self) -> bool {
        self.fs.lstat(XWAYLAND).is_ok()
    }

    /// An X11 program connects: there has to be a server. False if there is none to start.
    pub(super) fn need_x11(&mut self) -> bool {
        if self.buses.x11.is_some() {
            return true;
        }
        if !self.has_x11() {
            return false;
        }
        if self.buses.x_listen.is_empty() {
            self.buses.x_listen = X_LISTEN.map(|i| self.new_fd(FKind::Sock(i), 2)).collect();
        }
        let argv = [XWAYLAND, ":0", "-rootless", "-terminate", "20", "-listenfd", "3", "-listenfd", "4", "-wm", "5", "-force-xrandr-emulation"].map(String::from);
        let env = self.buses.env.clone();
        let Ok(pid) = self.spawn(XWAYLAND, &argv, &env) else { return false };
        let i = self.socks.len();
        self.socks.push(Sock { peer: Some(i + 1), owner: (pid, crate::fs::USER_ID, crate::fs::USER_ID), ..Sock::default() });
        self.socks.push(Sock { peer: Some(i), ..Sock::default() });
        let mut files = self.buses.x_listen.clone();
        files.push(self.new_fd(FKind::Sock(i), 2));
        if let Some(p) = self.procs.get_mut(&pid) {
            p.fds.extend(files.into_iter().enumerate().map(|(n, file)| (3 + n as i32, FdEnt { file, cloexec: false })));
        }
        let mut xwm = Xwm::new();
        xwm.set_clipboard(self.clip_text.clone());
        self.buses.x11 = Some(X11 { pid, wm: i + 1, xwm });
        self.x_flush();
        true
    }

    fn x_flush(&mut self) {
        let Some(x) = self.buses.x11.as_mut() else { return };
        let (out, to) = (x.xwm.take_out(), self.socks[x.wm].peer);
        if let Some(to) = to.filter(|_| !out.is_empty()) {
            self.sock_push(to, &out, Vec::new());
        }
    }

    /// The X server's connection as a Wayland client.
    fn x_wayland(&self) -> Option<usize> {
        let pid = self.buses.x11.as_ref()?.pid;
        self.wl_conns.iter().copied().find(|&c| self.wayland_client(c) == Some(pid))
    }

    /// The window manager looks at what happened on Wayland connection `conn`, if that is the X server's.
    pub(super) fn x_sync(&mut self, conn: usize) {
        if self.buses.x11.is_none() || self.x_wayland() != Some(conn) {
            return;
        }
        let (Some(x), Some(w)) = (self.buses.x11.as_mut(), self.socks[conn].wayland.as_mut()) else { return };
        x.xwm.sync(w);
        self.x_flush();
    }

    /// Text an X11 program copied.
    pub(super) fn x_copied(&mut self) -> Option<(usize, Vec<u8>)> {
        let text = self.buses.x11.as_mut()?.xwm.take_copied()?;
        Some((self.x_wayland().unwrap_or(usize::MAX), text))
    }
    pub(super) fn x_clipboard(&mut self, text: Option<Vec<u8>>) {
        if let Some(x) = self.buses.x11.as_mut() {
            x.xwm.set_clipboard(text);
            self.x_flush();
        }
    }

    /// The environment for programs that the session bus starts.
    pub fn set_service_env(&mut self, env: &[String]) {
        self.buses.env = env.to_vec();
    }
    /// Whether the desktop is dark, for programs that ask, and the notifications they have for it.
    pub fn sync_desktop(&mut self, dark: bool) -> Vec<Note> {
        self.buses.bus[0].dark = dark;
        self.buses.bus[0].take_notes()
    }

    /// Tells the services how things are. What the network is like they see for themselves, given who drives the card
    /// (None: not connected).
    pub fn set_world(&mut self, mut world: World, card: Option<&str>) {
        let nic = self.nics(0).into_iter().nth(1).and_then(|n| Some((n.name, n.mac, n.addr?)));
        let dns = self.net.as_ref().and_then(|n| n.dns_server()).unwrap_or_default();
        world.net = card.zip(nic).map(|(driver, (name, mac, (ip, prefix)))| Net { name: name.into(), driver: driver.into(), mac, ip, prefix, gateway: self.gateway(0).unwrap_or_default(), dns });
        for n in 0..self.buses.bus.len() {
            self.buses.bus[n].set_world(&world);
            self.bus_flush(n);
        }
    }
    /// What the services need from the system: which bus, and the question.
    pub fn take_asks(&mut self) -> Vec<(usize, Ask)> {
        self.buses.bus.iter_mut().enumerate().flat_map(|(n, b)| b.apis.take_asks().into_iter().map(move |a| (n, a))).collect()
    }
    /// The answer to one of them.
    pub fn answer_ask(&mut self, bus: usize, token: u32, answer: Result<Vec<u8>, String>) {
        self.buses.bus[bus].asked(token, answer);
        self.bus_flush(bus);
    }
    /// A Bluetooth device sent a value on its own account.
    pub fn bluetooth_value(&mut self, addr: loos_bluetooth::Addr, handle: u16, data: &[u8]) {
        self.buses.bus[1].value(addr, handle, data);
        self.bus_flush(1);
    }
    /// The process that asked, and what Flatpak calls it if it is in one of its sandboxes. That name is in a file outside
    /// the program's reach (its helper for the bus is in a sandbox with the same one).
    pub fn who_asks(&mut self, bus: usize, conn: usize) -> Option<(Pid, Option<String>)> {
        let pid = self.buses.bus[bus].who(conn)?;
        let ns = self.procs.get(&pid)?.mnt_ns.borrow();
        let info = (!ns.is_empty()).then(|| ns.translate("/.flatpak-info"));
        drop(ns);
        let mut b = vec![0; 4096];
        let n = info.and_then(|p| self.fs.read(&p, 0, &mut b).ok()).unwrap_or(0);
        let name = String::from_utf8_lossy(&b[..n]).lines().find_map(|l| l.strip_prefix("name=")).map(String::from);
        Some((pid, name))
    }

    /// Socket `srv`, whose other end is a program's, is a connection to bus `n`.
    pub(super) fn bus_connect(&mut self, n: usize, srv: usize, p: &Process) {
        self.socks[srv].bus = Some(n);
        self.buses.bus[n].connect(srv, p.pid, p.uid);
    }

    /// Data for the server end `to` of a local socket: one of the system's own, or a program's.
    pub(super) fn deliver_to(&mut self, p: &Process, to: usize, data: &[u8], rights: Vec<FileRef>) -> Result<(), i64> {
        if self.socks[to].wayland.is_some() {
            return self.wayland_feed(to, data, rights);
        }
        if self.socks[to].netlink_end {
            self.netlink_feed(to, data, p.may(confine::CAP_NET_ADMIN));
            return Ok(());
        }
        if self.buses.x11.as_ref().is_some_and(|x| x.wm == to) {
            let conn = self.x_wayland();
            let w = conn.and_then(|c| self.socks[c].wayland.as_mut());
            if let Some(x) = self.buses.x11.as_mut() {
                x.xwm.feed(data, w);
            }
            self.x_flush();
            if let Some(c) = conn {
                self.wayland_flush(c);
            }
            return Ok(());
        }
        let Some(n) = self.socks[to].bus else {
            let who = (p.pid, p.uid, p.gid);
            let s = &mut self.socks[to];
            if s.senders.back().is_none_or(|b| b.1 != who) {
                s.senders.push_back((s.rx_tail, who));
            }
            self.sock_push(to, data, rights);
            return Ok(());
        };
        if !self.buses.bus[n].feed(to, data, rights) {
            if let Some(c) = self.socks[to].peer {
                self.socks[c].peer_closed = true;
                self.socks[c].hup = true;
                self.wake_on(Wait::Sock(c));
            }
            self.buses.bus[n].gone(to);
        }
        self.bus_flush(n);
        Ok(())
    }

    /// The program closed its end of connection `srv`.
    pub(super) fn bus_gone(&mut self, srv: usize) {
        if let Some(n) = self.socks[srv].bus.take() {
            self.buses.bus[n].gone(srv);
            self.bus_flush(n);
        }
    }

    fn bus_flush(&mut self, n: usize) {
        loop {
            for o in self.buses.bus[n].take_out() {
                match self.socks[o.to].peer.filter(|c| !self.socks[*c].closed) {
                    Some(c) => self.sock_push(c, &o.data, o.fds),
                    None => o.fds.into_iter().for_each(|f| self.release(f)),
                }
            }
            let wanted = self.buses.bus[n].take_wanted();
            if wanted.is_empty() {
                return;
            }
            for name in wanted {
                self.start_service(n, name);
            }
        }
    }

    fn start_service(&mut self, n: usize, name: String) {
        let unknown = format!("The name {name} was not provided by any .service files");
        let Some(command) = (if n == 0 { self.service_file(&name) } else { None }) else {
            return self.buses.bus[n].start_failed(&name, "org.freedesktop.DBus.Error.ServiceUnknown", &unknown);
        };
        let argv = words(&command);
        let mut env = self.buses.env.clone();
        env.extend([format!("DBUS_STARTER_ADDRESS={}", SESSION_BUS.replace("unix:", "unix:path=")), "DBUS_STARTER_BUS_TYPE=session".into()]);
        let program = argv.first().cloned().unwrap_or_default();
        match self.spawn(&program, &argv, &env) {
            Ok(pid) => self.buses.started.push((pid, n, name)),
            Err(e) => self.buses.bus[n].start_failed(&name, "org.freedesktop.DBus.Error.Spawn.ExecFailed", &format!("Failed to execute program {name}: error {e}")),
        }
    }

    /// The command that provides `name`.
    fn service_file(&mut self, name: &str) -> Option<String> {
        if self.buses.files.as_ref().is_none_or(|f| self.now_ns >= f.0) {
            let mut files = BTreeMap::new();
            for dir in ["/usr/share/dbus-1/services", "/usr/local/share/dbus-1/services", "/home/user/.local/share/dbus-1/services"] {
                for f in self.fs.list(dir).unwrap_or_default().iter().filter(|f| f.name.ends_with(".service")) {
                    let path = format!("{dir}/{}", f.name);
                    let mut b = vec![0; self.fs.lstat(&path).map_or(0, |s| s.size.min(65536)) as usize];
                    let path = resolve(&mut self.fs, "/", &path, true).unwrap_or(path);
                    let Ok(n) = self.fs.read(&path, 0, &mut b) else { continue };
                    let text = String::from_utf8_lossy(&b[..n]).into_owned();
                    let value = |key: &str| text.lines().find_map(|l| l.strip_prefix(key)?.trim_start().strip_prefix('=')).map(|v| v.trim().to_string());
                    if let (Some(name), Some(exec)) = (value("Name"), value("Exec")) {
                        files.insert(name, exec);
                    }
                }
            }
            self.buses.files = Some((self.now_ns + 30_000_000_000, files));
        }
        self.buses.files.as_ref()?.1.get(name).cloned()
    }

    /// Process `pid` ended: if it was to provide a service and failed, nobody has to wait for it.
    pub(super) fn service_ended(&mut self, pid: Pid, status: i32) {
        if self.buses.x11.as_ref().is_some_and(|x| x.pid == pid) {
            self.buses.x11 = None; // the next X11 program gets a new one
            for l in X_LISTEN {
                for srv in core::mem::take(&mut self.socks[l].backlog) {
                    if let Some(c) = self.socks[srv].peer {
                        (self.socks[c].peer_closed, self.socks[c].hup) = (true, true);
                        self.wake_on(Wait::Sock(c));
                    }
                }
            }
        }
        let Some(i) = self.buses.started.iter().position(|s| s.0 == pid) else { return };
        let (_, n, name) = self.buses.started.swap_remove(i);
        if status != 0 {
            self.buses.bus[n].start_failed(&name, "org.freedesktop.DBus.Error.Spawn.ChildExited", &format!("Process {name} exited with status {status:#x}"));
            self.bus_flush(n);
        }
    }
}

/// The words of a command line, which may be quoted.
fn words(s: &str) -> Vec<String> {
    let (mut out, mut word, mut quote) = (Vec::new(), None::<String>, None);
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote != Some('\'') => word.get_or_insert_default().extend(chars.next()),
            c if quote == Some(c) => quote = None,
            '"' | '\'' if quote.is_none() => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            c if c.is_whitespace() && quote.is_none() => out.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    out
}
