//! The message bus of a Linux desktop (D-Bus), built in: programs find each other, their services and the desktop through
//! it, and many do not start without one. A [`Bus`] is given what its connections send and says what each of them gets; it
//! knows nothing of sockets or processes. The desktop's own notifications are here as well; its other services are in
//! [`crate::apis`].
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};
use crate::apis::{Apis, Reply, World};

const DRIVER: &str = "org.freedesktop.DBus";
const DRIVER_PATH: &str = "/org/freedesktop/DBus";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
pub(crate) const PORTAL: &str = "org.freedesktop.portal.Desktop";
pub(crate) const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// Longest message (the specification's limit).
const MAX_MESSAGE: usize = 128 << 20;
const CALL: u8 = 1;
const RETURN: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;
const NO_REPLY: u8 = 1;
const NO_AUTO_START: u8 = 2;

/// Writes values the way messages hold them. The start is aligned to 8, so positions in here are what counts.
#[derive(Default)]
pub(crate) struct Writer(pub(crate) Vec<u8>);
impl Writer {
    pub(crate) fn align(&mut self, n: usize) -> &mut Self {
        self.0.resize(self.0.len().next_multiple_of(n), 0);
        self
    }
    pub(crate) fn u32(&mut self, v: u32) -> &mut Self {
        self.align(4).0.extend(v.to_le_bytes());
        self
    }
    pub(crate) fn str(&mut self, s: &str) -> &mut Self {
        self.u32(s.len() as u32).0.extend(s.as_bytes());
        self.0.push(0);
        self
    }
    pub(crate) fn sig(&mut self, s: &str) -> &mut Self {
        self.0.push(s.len() as u8);
        self.0.extend(s.as_bytes());
        self.0.push(0);
        self
    }
    /// An array whose elements are aligned to `n`.
    pub(crate) fn array(&mut self, n: usize, fill: impl FnOnce(&mut Self)) -> &mut Self {
        self.u32(0);
        let len = self.0.len() - 4;
        let start = self.align(n).0.len();
        fill(self);
        let bytes = (self.0.len() - start) as u32;
        self.0[len..len + 4].copy_from_slice(&bytes.to_le_bytes());
        self
    }
    pub(crate) fn strings<S: AsRef<str>>(&mut self, list: impl IntoIterator<Item = S>) -> &mut Self {
        self.array(4, |w| list.into_iter().for_each(|s| { w.str(s.as_ref()); }))
    }
}

pub(crate) struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}
impl<'a> Reader<'a> {
    pub(crate) fn new(b: &'a [u8]) -> Self {
        Reader { b, at: 0 }
    }
    pub(crate) fn at(&self) -> usize {
        self.at
    }
    pub(crate) fn align(&mut self, n: usize) {
        self.at = self.at.next_multiple_of(n);
    }
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let r = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(r)
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        self.align(4);
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn text(&mut self, n: usize) -> Option<&'a str> {
        let s = core::str::from_utf8(self.take(n)?).ok()?;
        (self.u8()? == 0).then_some(s)
    }
    pub(crate) fn str(&mut self) -> Option<&'a str> {
        let n = self.u32()? as usize;
        self.text(n)
    }
    pub(crate) fn sig(&mut self) -> Option<&'a str> {
        let n = self.u8()? as usize;
        self.text(n)
    }
    /// Goes past one value of the type that `sig` begins with; what is left of `sig`.
    pub(crate) fn skip<'s>(&mut self, sig: &'s [u8], depth: u32) -> Option<&'s [u8]> {
        if depth > 64 {
            return None;
        }
        let (&t, mut rest) = sig.split_first()?;
        match t {
            b'y' => drop(self.take(1)?),
            b'n' | b'q' => { self.align(2); self.take(2)?; }
            b'b' | b'i' | b'u' | b'h' => drop(self.u32()?),
            b'x' | b't' | b'd' => { self.align(8); self.take(8)?; }
            b's' | b'o' => drop(self.str()?),
            b'g' => drop(self.sig()?),
            b'v' => {
                let inner = self.sig()?.as_bytes();
                self.skip(inner, depth + 1)?;
            }
            b'a' => {
                let n = self.u32()? as usize;
                self.align(match rest.first()? { b'x' | b't' | b'd' | b'(' | b'{' => 8, b'n' | b'q' => 2, b'y' | b'g' | b'v' => 1, _ => 4 });
                self.take(n)?;
                rest = skip_type(rest)?;
            }
            b'(' | b'{' => {
                self.align(8);
                while !matches!(rest.first()?, b')' | b'}') {
                    rest = self.skip(rest, depth + 1)?;
                }
                rest = &rest[1..];
            }
            _ => return None,
        }
        Some(rest)
    }
}
/// `sig` without the complete type it begins with.
pub(crate) fn skip_type(sig: &[u8]) -> Option<&[u8]> {
    let mut open = 0;
    for (i, c) in sig.iter().enumerate() {
        match c {
            b'a' => continue,
            b'(' | b'{' => open += 1,
            b')' | b'}' => open -= 1,
            _ => {}
        }
        if open == 0 {
            return Some(&sig[i + 1..]);
        }
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Message {
    kind: u8,
    flags: u8,
    serial: u32,
    pub(crate) path: Option<String>,
    pub(crate) interface: Option<String>,
    pub(crate) member: Option<String>,
    error: Option<String>,
    reply_to: Option<u32>,
    to: Option<String>,
    from: Option<String>,
    pub(crate) signature: String,
    fds: u32,
    pub(crate) body: Vec<u8>,
}

impl Message {
    #[cfg(test)]
    pub(crate) fn a_call(serial: u32, path: &str, interface: &str, member: &str, signature: &str, body: Writer) -> Self {
        Message { kind: CALL, serial, path: Some(path.into()), interface: Some(interface.into()), member: Some(member.into()), signature: signature.into(), body: body.0, ..Message::default() }
    }

    /// The number an answer has to name; 0 if nobody waits for one.
    pub(crate) fn wants_reply(&self) -> u32 {
        if self.flags & NO_REPLY == 0 { self.serial } else { 0 }
    }

    /// The message at the start of `b` and its length; `None` while it is not all there.
    fn read(b: &[u8]) -> Result<Option<(Message, usize)>, ()> {
        if b.len() < 16 {
            return Ok(None);
        }
        let word = |at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        let (body, serial, fields) = (word(4) as usize, word(8), word(12) as usize);
        if b[0] != b'l' || b[3] != 1 || serial == 0 || fields > 1 << 26 || body > MAX_MESSAGE {
            return Err(());
        }
        let start = (16 + fields).next_multiple_of(8);
        if b.len() < start + body {
            return Ok(None);
        }
        let mut m = Message { kind: b[1], flags: b[2], serial, body: b[start..start + body].to_vec(), ..Message::default() };
        let mut r = Reader { b: &b[..16 + fields], at: 16 };
        while r.at < 16 + fields {
            r.align(8);
            let code = r.u8().ok_or(())?;
            let sig = r.sig().ok_or(())?;
            match (code, sig) {
                (1, "o") => m.path = Some(r.str().ok_or(())?.into()),
                (2, "s") => m.interface = Some(r.str().ok_or(())?.into()),
                (3, "s") => m.member = Some(r.str().ok_or(())?.into()),
                (4, "s") => m.error = Some(r.str().ok_or(())?.into()),
                (5, "u") => m.reply_to = Some(r.u32().ok_or(())?),
                (6, "s") => m.to = Some(r.str().ok_or(())?.into()),
                (7, "s") => m.from = Some(r.str().ok_or(())?.into()), // replaced by who it really is
                (8, "g") => m.signature = r.sig().ok_or(())?.into(),
                (9, "u") => m.fds = r.u32().ok_or(())?,
                _ => drop(r.skip(sig.as_bytes(), 0).ok_or(())?),
            }
        }
        let complete = match m.kind {
            CALL => m.path.is_some() && m.member.is_some(),
            RETURN => m.reply_to.is_some(),
            ERROR => m.reply_to.is_some() && m.error.is_some(),
            SIGNAL => m.path.is_some() && m.interface.is_some() && m.member.is_some(),
            _ => false,
        };
        if complete { Ok(Some((m, start + body))) } else { Err(()) }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut w = Writer(vec![b'l', self.kind, self.flags, 1]);
        w.u32(self.body.len() as u32).u32(self.serial);
        w.array(8, |w| {
            for (code, sig, v) in [(1, "o", &self.path), (2, "s", &self.interface), (3, "s", &self.member), (4, "s", &self.error), (6, "s", &self.to), (7, "s", &self.from)] {
                if let Some(v) = v {
                    w.align(8).0.push(code);
                    w.sig(sig).str(v);
                }
            }
            for (code, v) in [(5, self.reply_to), (9, Some(self.fds).filter(|n| *n > 0))] {
                if let Some(v) = v {
                    w.align(8).0.push(code);
                    w.sig("u").u32(v);
                }
            }
            if !self.signature.is_empty() {
                w.align(8).0.push(8);
                w.sig("g").sig(&self.signature);
            }
        });
        w.align(8).0.extend(&self.body);
        w.0
    }

    /// The strings among the arguments, by position (and whether it is an object path).
    pub(crate) fn strings(&self) -> Vec<Option<(&str, bool)>> {
        let (mut out, mut sig, mut r) = (Vec::new(), self.signature.as_bytes(), Reader::new(&self.body));
        while let Some(&t) = sig.first() {
            if out.len() == 64 {
                break;
            }
            if matches!(t, b's' | b'o') {
                let Some(s) = r.str() else { break };
                out.push(Some((s, t == b'o')));
                sig = &sig[1..];
            } else {
                let Some(rest) = r.skip(sig, 0) else { break };
                sig = rest;
                out.push(None);
            }
        }
        out
    }
}

/// What a connection wants to hear of signals that are not for anybody.
#[derive(Clone, Debug, PartialEq)]
struct Rule {
    text: String,
    parts: Vec<(String, String)>,
}
impl Rule {
    fn parse(text: &str) -> Option<Rule> {
        let (mut parts, mut rest) = (Vec::new(), text.trim_start());
        while !rest.is_empty() {
            let (key, mut v) = rest.split_once('=')?;
            let mut value = String::new();
            loop {
                if let Some(q) = v.strip_prefix('\'') {
                    let (inside, after) = q.split_once('\'')?;
                    value += inside;
                    v = after;
                } else if let Some(after) = v.strip_prefix("\\'") {
                    value.push('\'');
                    v = after;
                } else {
                    let Some(c) = v.chars().next().filter(|c| *c != ',') else { break };
                    value.push(c);
                    v = &v[c.len_utf8()..];
                }
            }
            parts.push((key.trim().to_string(), value));
            rest = v.strip_prefix(',').unwrap_or("").trim_start();
        }
        Some(Rule { text: text.to_string(), parts })
    }

    fn matches(&self, m: &Message, sent_by: impl Fn(&str) -> bool) -> bool {
        let is = |have: &Option<String>, want: &str| have.as_deref() == Some(want);
        let below = |path: &str, dir: &str| dir == "/" || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'));
        let args = m.strings();
        self.parts.iter().all(|(key, v)| match key.as_str() {
            "type" => ["method_call", "method_return", "error", "signal"].get(usize::from(m.kind).wrapping_sub(1)) == Some(&v.as_str()),
            "sender" => is(&m.from, v) || sent_by(v),
            "interface" => is(&m.interface, v),
            "member" => is(&m.member, v),
            "path" => is(&m.path, v),
            "path_namespace" => m.path.as_deref().is_some_and(|p| below(p, v)),
            "destination" => is(&m.to, v),
            "eavesdrop" => true,
            "arg0namespace" => matches!(args.first(), Some(Some((a, _))) if a == v || a.strip_prefix(v.as_str()).is_some_and(|r| r.starts_with('.'))),
            _ => {
                let Some(n) = key.strip_prefix("arg") else { return false };
                let (n, path) = n.strip_suffix("path").map_or((n, false), |n| (n, true));
                let Some(Some((a, is_path))) = n.parse::<usize>().ok().and_then(|n| args.get(n)) else { return false };
                if path { a == v || a.ends_with('/') && v.starts_with(a) || v.ends_with('/') && a.starts_with(v.as_str()) } else { !is_path && a == v }
            }
        })
    }
}

enum Auth {
    /// The zero byte that comes first is missing.
    Start,
    Lines,
    Done,
}
struct Conn<F> {
    auth: Auth,
    accepted: bool,
    data: Vec<u8>,
    fds: VecDeque<F>,
    /// `:1.7`, once it said hello.
    name: Option<String>,
    rules: Vec<Rule>,
    /// (process, user)
    who: (u32, u32),
}

/// A service that is being started, and what waits for it: messages with their sender, or `StartServiceByName` calls.
struct Starting<F> {
    messages: Vec<(usize, Message, Vec<F>)>,
    calls: Vec<(usize, u32)>,
}

/// Something for a connection.
pub struct Out<F> {
    /// The connection.
    pub to: usize,
    /// Bytes for it.
    pub data: Vec<u8>,
    /// Descriptors that go with them.
    pub fds: Vec<F>,
}

/// A notification for the desktop.
#[derive(Debug, PartialEq, Eq)]
pub struct Note {
    /// The program.
    pub app: String,
    /// Title.
    pub title: String,
    /// Text.
    pub body: String,
}

/// A message bus. `F` is a file descriptor that travels with a message.
pub struct Bus<F> {
    conns: BTreeMap<usize, Conn<F>>,
    /// Owners of a name and the flags they asked for it with; the first has it, the others wait.
    names: BTreeMap<String, Vec<(usize, u32)>>,
    next: u32,
    serial: u32,
    guid: String,
    /// Calls that were not answered yet: (caller, serial, who is to answer).
    calls: Vec<(usize, u32, usize)>,
    starting: BTreeMap<String, Starting<F>>,
    out: Vec<Out<F>>,
    wanted: Vec<String>,
    notes: Vec<Note>,
    note_id: u32,
    /// The desktop's own services are on it (those of a session, not of the system).
    session: bool,
    /// The desktop is dark.
    pub dark: bool,
    /// The desktop's and the system's other services.
    pub apis: Apis,
}

pub(crate) type Answer = Result<(&'static str, Writer), (&'static str, String)>;
pub(crate) const UNKNOWN: &str = "org.freedesktop.DBus.Error.UnknownMethod";
pub(crate) const BAD_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const NO_OWNER: &str = "org.freedesktop.DBus.Error.NameHasNoOwner";
const NO_SERVICE: &str = "org.freedesktop.DBus.Error.ServiceUnknown";

impl<F> Bus<F> {
    /// A bus of a desktop session, or one like the system's.
    pub fn new(guid: String, session: bool) -> Self {
        Bus { conns: BTreeMap::new(), names: BTreeMap::new(), next: 0, serial: 0, guid, calls: Vec::new(), starting: BTreeMap::new(), out: Vec::new(), wanted: Vec::new(), notes: Vec::new(), note_id: 0, session, dark: true, apis: Apis::new(session) }
    }

    /// Process `pid` of user `uid` connects.
    pub fn connect(&mut self, id: usize, pid: u32, uid: u32) {
        self.conns.insert(id, Conn { auth: Auth::Start, accepted: false, data: Vec::new(), fds: VecDeque::new(), name: None, rules: Vec::new(), who: (pid, uid) });
    }

    /// What is to be sent.
    pub fn take_out(&mut self) -> Vec<Out<F>> {
        core::mem::take(&mut self.out)
    }
    /// Names somebody needs that have a service file perhaps: the caller starts it, or says [`Self::start_failed`].
    pub fn take_wanted(&mut self) -> Vec<String> {
        core::mem::take(&mut self.wanted)
    }
    /// Notifications for the desktop.
    pub fn take_notes(&mut self) -> Vec<Note> {
        core::mem::take(&mut self.notes)
    }

    /// Connection `id` sent `data`. False: it broke the rules and is to be closed.
    pub fn feed(&mut self, id: usize, data: &[u8], fds: Vec<F>) -> bool {
        let Some(c) = self.conns.get_mut(&id) else { return false };
        c.data.extend(data);
        c.fds.extend(fds);
        loop {
            let Some(c) = self.conns.get_mut(&id) else { return false };
            match c.auth {
                Auth::Start => match c.data.first() {
                    None => return true,
                    Some(0) => {
                        c.data.remove(0);
                        c.auth = Auth::Lines;
                    }
                    Some(_) => return false,
                },
                Auth::Lines => {
                    let Some(end) = c.data.windows(2).position(|w| w == b"\r\n") else { return c.data.len() < 16384 };
                    let line = String::from_utf8_lossy(&c.data[..end]).into_owned();
                    c.data.drain(..end + 2);
                    let mut words = line.split(' ');
                    let ok = format!("OK {}", self.guid);
                    // The socket says who it is: what the program claims makes no difference.
                    let answer = match (words.next().unwrap_or(""), words.next(), words.next()) {
                        ("AUTH", Some("EXTERNAL"), Some(_)) | ("DATA", ..) => {
                            c.accepted = true;
                            ok.as_str()
                        }
                        ("AUTH", Some("EXTERNAL"), None) => "DATA",
                        ("AUTH" | "CANCEL" | "ERROR", ..) => "REJECTED EXTERNAL",
                        ("NEGOTIATE_UNIX_FD", ..) if c.accepted => "AGREE_UNIX_FD",
                        ("BEGIN", ..) if c.accepted => {
                            c.auth = Auth::Done;
                            continue;
                        }
                        ("BEGIN", ..) => return false,
                        _ => "ERROR",
                    };
                    self.out.push(Out { to: id, data: format!("{answer}\r\n").into_bytes(), fds: Vec::new() });
                }
                Auth::Done => match Message::read(&c.data) {
                    Ok(None) => return true,
                    Err(()) => return false,
                    Ok(Some((mut m, len))) => {
                        c.data.drain(..len);
                        if m.fds as usize > c.fds.len() {
                            return false;
                        }
                        let fds = c.fds.drain(..m.fds as usize).collect();
                        let hello = m.to.as_deref() == Some(DRIVER) && m.member.as_deref() == Some("Hello");
                        if c.name.is_none() != hello {
                            if c.name.is_none() {
                                return false;
                            }
                            self.fail(id, &m, "org.freedesktop.DBus.Error.Failed", "Already handled an Hello message");
                            continue;
                        }
                        if hello {
                            self.next += 1;
                            c.name = Some(format!(":1.{}", self.next));
                        }
                        m.from = c.name.clone();
                        self.route(id, m, fds);
                    }
                },
            }
        }
    }

    /// Connection `id` is closed.
    pub fn gone(&mut self, id: usize) {
        let Some(c) = self.conns.remove(&id) else { return };
        let owned: Vec<String> = self.names.iter().filter(|(_, o)| o.iter().any(|o| o.0 == id)).map(|(n, _)| n.clone()).collect();
        for name in owned {
            self.give_up(id, &name);
        }
        let (over, left) = core::mem::take(&mut self.calls).into_iter().filter(|c| c.0 != id).partition(|c| c.2 == id);
        self.calls = left;
        let over: Vec<(usize, u32, usize)> = over;
        for (caller, serial, _) in over {
            let m = Message { serial, from: self.unique(caller), ..Message::default() };
            self.fail(caller, &m, "org.freedesktop.DBus.Error.NoReply", "Message recipient disconnected from message bus without replying");
        }
        for s in self.starting.values_mut() {
            s.messages.retain(|m| m.0 != id);
            s.calls.retain(|c| c.0 != id);
        }
        self.apis.gone(id);
        if let Some(name) = c.name {
            self.owner_changed(&name, &name, "");
        }
    }

    /// The service that was to provide `name` cannot be started, or ended without doing it.
    pub fn start_failed(&mut self, name: &str, error: &str, why: &str) {
        let Some(s) = self.starting.remove(name) else { return };
        for (id, m, _) in s.messages {
            self.fail(id, &m, error, why);
        }
        for (id, serial) in s.calls {
            self.fail(id, &Message { serial, ..Message::default() }, error, why);
        }
    }

    fn unique(&self, id: usize) -> Option<String> {
        self.conns.get(&id)?.name.clone()
    }
    /// The connection behind a name.
    fn owner(&self, name: &str) -> Option<usize> {
        if name.starts_with(':') {
            return self.conns.iter().find(|(_, c)| c.name.as_deref() == Some(name)).map(|(i, _)| *i);
        }
        self.names.get(name)?.first().map(|o| o.0)
    }
    /// A service of the desktop's own.
    fn native(&self, name: &str) -> bool {
        (self.session && name == NOTIFICATIONS || self.apis.has(name)) && !self.names.contains_key(name)
    }

    fn send(&mut self, to: usize, m: &Message, fds: Vec<F>) {
        self.out.push(Out { to, data: m.bytes(), fds });
    }
    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }
    fn answer(&mut self, to: usize, call: &Message, from: &str, signature: &str, body: Vec<u8>) {
        if call.flags & NO_REPLY == 0 {
            let m = Message { kind: RETURN, flags: NO_REPLY, serial: self.next_serial(), reply_to: Some(call.serial), to: self.unique(to), from: Some(from.into()), signature: signature.into(), body, ..Message::default() };
            self.send(to, &m, Vec::new());
        }
    }
    fn fail(&mut self, to: usize, call: &Message, error: &str, why: &str) {
        if call.flags & NO_REPLY == 0 {
            let mut w = Writer::default();
            w.str(why);
            let m = Message { kind: ERROR, flags: NO_REPLY, serial: self.next_serial(), error: Some(error.into()), reply_to: Some(call.serial), to: self.unique(to), from: Some(DRIVER.into()), signature: "s".into(), body: w.0, ..Message::default() };
            self.send(to, &m, Vec::new());
        }
    }

    /// A signal of the bus itself, for one connection or for whoever asked.
    fn signal(&mut self, to: Option<usize>, member: &str, args: &[&str]) {
        let mut w = Writer::default();
        args.iter().for_each(|a| { w.str(a); });
        let m = Message {
            kind: SIGNAL, flags: NO_REPLY, serial: self.next_serial(), path: Some(DRIVER_PATH.into()), interface: Some(DRIVER.into()), member: Some(member.into()),
            to: to.and_then(|t| self.unique(t)), from: Some(DRIVER.into()), signature: "s".repeat(args.len()), body: w.0, ..Message::default()
        };
        match to {
            Some(to) => self.send(to, &m, Vec::new()),
            None => self.broadcast(&m),
        }
    }
    fn owner_changed(&mut self, name: &str, old: &str, new: &str) {
        self.signal(None, "NameOwnerChanged", &[name, old, new]);
    }

    fn broadcast(&mut self, m: &Message) {
        let from = m.from.clone();
        let sent_by = |name: &str| from.as_deref() == Some(name) || self.names.get(name).and_then(|o| o.first()).and_then(|o| self.conns.get(&o.0)).is_some_and(|c| c.name.is_some() && c.name == from);
        let to: Vec<usize> = self.conns.iter().filter(|(_, c)| c.name.is_some() && c.rules.iter().any(|r| r.matches(m, sent_by))).map(|(i, _)| *i).collect();
        for to in to {
            self.send(to, m, Vec::new());
        }
    }

    fn route(&mut self, id: usize, mut m: Message, fds: Vec<F>) {
        let Some(to) = m.to.clone() else {
            match m.kind {
                SIGNAL => self.broadcast(&m),
                // Calls to nobody are for the bus (`Peer.Ping`).
                CALL => {
                    m.to = Some(DRIVER.into());
                    self.serve(id, &m);
                }
                _ => {}
            }
            return;
        };
        if to == DRIVER || self.native(&to) {
            if m.kind == CALL {
                self.serve(id, &m);
            }
            return;
        }
        match self.owner(&to) {
            Some(there) => {
                if m.kind == CALL && m.flags & NO_REPLY == 0 {
                    self.calls.push((id, m.serial, there));
                } else if let Some(serial) = m.reply_to {
                    // An answer goes to whoever asked for it, once.
                    let Some(i) = self.calls.iter().position(|c| *c == (there, serial, id)) else { return };
                    self.calls.swap_remove(i);
                }
                self.send(there, &m, fds);
            }
            None if m.kind == CALL && m.flags & NO_AUTO_START == 0 && !to.starts_with(':') => {
                self.start(&to).messages.push((id, m, fds));
            }
            None if m.kind == CALL => self.fail(id, &m, if to.starts_with(':') { NO_SERVICE } else { NO_OWNER }, &format!("The name {to} was not provided by any .service files")),
            None => {}
        }
    }

    fn start(&mut self, name: &str) -> &mut Starting<F> {
        if !self.starting.contains_key(name) {
            self.wanted.push(name.into());
        }
        self.starting.entry(name.into()).or_insert_with(|| Starting { messages: Vec::new(), calls: Vec::new() })
    }

    // ---------------------------------------------------------------- names

    fn request(&mut self, id: usize, name: &str, flags: u32) -> u32 {
        const REPLACE: u32 = 2;
        const NO_QUEUE: u32 = 4;
        let me = self.unique(id).unwrap_or_default();
        let owners = self.names.entry(name.into()).or_default();
        let first = owners.first().copied();
        owners.retain(|o| o.0 != id);
        match first {
            Some((o, _)) if o == id => {
                owners.insert(0, (id, flags));
                return 4;
            }
            Some((_, allows)) if flags & REPLACE == 0 || allows & 1 == 0 => {
                if flags & NO_QUEUE != 0 {
                    return 3;
                }
                owners.push((id, flags));
                return 2;
            }
            Some((old, allows)) => {
                if allows & NO_QUEUE != 0 {
                    owners.remove(0);
                }
                owners.insert(0, (id, flags));
                let old_name = self.unique(old).unwrap_or_default();
                self.signal(Some(old), "NameLost", &[name]);
                self.owner_changed(name, &old_name, &me);
            }
            None => {
                owners.push((id, flags));
                self.owner_changed(name, "", &me);
            }
        }
        self.signal(Some(id), "NameAcquired", &[name]);
        if let Some(s) = self.starting.remove(name) {
            for (caller, serial) in s.calls {
                let mut w = Writer::default();
                w.u32(1);
                self.answer(caller, &Message { serial, ..Message::default() }, DRIVER, "u", w.0);
            }
            for (from, m, fds) in s.messages {
                self.route(from, m, fds);
            }
        }
        1
    }

    /// True if `id` had the name or waited for it.
    fn give_up(&mut self, id: usize, name: &str) -> bool {
        let Some(owners) = self.names.get_mut(name) else { return false };
        let Some(at) = owners.iter().position(|o| o.0 == id) else { return false };
        owners.remove(at);
        let heir = owners.first().map(|o| o.0);
        if heir.is_none() {
            self.names.remove(name);
        }
        if at == 0 {
            let me = self.unique(id).unwrap_or_default();
            if self.conns.contains_key(&id) {
                self.signal(Some(id), "NameLost", &[name]);
            }
            let new = heir.and_then(|h| self.unique(h)).unwrap_or_default();
            self.owner_changed(name, &me, &new);
            if let Some(h) = heir {
                self.signal(Some(h), "NameAcquired", &[name]);
            }
        }
        true
    }

    // ---------------------------------------------------------------- services of the bus and the desktop

    fn serve(&mut self, id: usize, m: &Message) {
        let to = m.to.clone().unwrap_or_default();
        let member = m.member.as_deref().unwrap_or("");
        let hello = to == DRIVER && member == "Hello";
        let answer = match (m.interface.as_deref(), member) {
            (Some("org.freedesktop.DBus.Peer"), "Ping") => Ok(("", Writer::default())),
            (Some("org.freedesktop.DBus.Peer"), "GetMachineId") => {
                let mut w = Writer::default();
                w.str(&self.guid);
                Ok(("s", w))
            }
            (Some("org.freedesktop.DBus.Introspectable"), "Introspect") => {
                let mut w = Writer::default();
                match to.as_str() {
                    DRIVER => drop(w.str(INTROSPECT_BUS)),
                    NOTIFICATIONS => drop(w.str(INTROSPECT_NOTES)),
                    _ => drop(w.str(&self.apis.introspect(&to, m.path.as_deref().unwrap_or("/"), self.dark))),
                }
                Ok(("s", w))
            }
            _ if to == NOTIFICATIONS => self.notifications(m, member),
            _ if self.apis.has(&to) => {
                self.apis.dark = self.dark;
                let me = self.unique(id).unwrap_or_default();
                let r = self.apis.call(id, &me, &to, m);
                self.replies(r);
                return;
            }
            _ => match self.driver(id, m, member) {
                Some(a) => a,
                None => return, // later
            },
        };
        match answer {
            Ok((sig, w)) => self.answer(id, m, &to, sig, w.0),
            Err((error, why)) => self.fail(id, m, error, &why),
        }
        if hello {
            let me = self.unique(id).unwrap_or_default();
            self.owner_changed(&me, "", &me);
            self.signal(Some(id), "NameAcquired", &[&me]);
        }
    }

    fn driver(&mut self, id: usize, m: &Message, member: &str) -> Option<Answer> {
        let mut r = Reader::new(&m.body);
        let mut w = Writer::default();
        let bad = || Some(Err((BAD_ARGS, format!("wrong arguments for {}", m.member.as_deref().unwrap_or("")))));
        macro_rules! name { () => { match r.str() { Some(n) => n, None => return bad() } } }
        let sig = match member {
            "Hello" => {
                w.str(&self.unique(id).unwrap_or_default());
                "s"
            }
            "RequestName" => {
                let (Some(name), Some(flags)) = (r.str(), r.u32()) else { return bad() };
                if name.starts_with(':') || name == DRIVER || !name.contains('.') || name.len() > 255 {
                    return Some(Err((BAD_ARGS, format!("Cannot acquire a service named \"{name}\""))));
                }
                w.u32(self.request(id, name, flags));
                "u"
            }
            "ReleaseName" => {
                let name = name!();
                let known = self.names.contains_key(name);
                w.u32(if self.give_up(id, name) { 1 } else if known { 3 } else { 2 });
                "u"
            }
            "ListNames" => {
                let own = [NOTIFICATIONS].into_iter().chain(self.apis.names().iter().copied()).filter(|n| self.native(n));
                w.strings([DRIVER].into_iter().chain(own).chain(self.names.keys().map(String::as_str)).chain(self.conns.values().filter_map(|c| c.name.as_deref())));
                "as"
            }
            "ListActivatableNames" => {
                w.strings([DRIVER]);
                "as"
            }
            "ListQueuedOwners" => {
                let name = name!();
                let Some(o) = self.names.get(name) else { return Some(Err((NO_OWNER, format!("Could not get owners of name '{name}': no such name")))) };
                w.strings(o.iter().filter_map(|o| self.unique(o.0)));
                "as"
            }
            "NameHasOwner" => {
                let name = name!();
                w.u32(u32::from(name == DRIVER || self.native(name) || self.owner(name).is_some()));
                "b"
            }
            "GetNameOwner" => {
                let name = name!();
                let owner = if name == DRIVER || self.native(name) { Some(name.to_string()) } else { self.owner(name).and_then(|o| self.unique(o)) };
                let Some(o) = owner else { return Some(Err((NO_OWNER, format!("Could not get owner of name '{name}': no such name")))) };
                w.str(&o);
                "s"
            }
            "GetConnectionUnixUser" | "GetConnectionUnixProcessID" | "GetConnectionCredentials" => {
                let name = name!();
                let who = if name == DRIVER || self.native(name) { Some((1, 0)) } else { self.owner(name).and_then(|o| self.conns.get(&o)).map(|c| c.who) };
                let Some((pid, uid)) = who else { return Some(Err((NO_OWNER, format!("Could not get credentials of name '{name}': no such name")))) };
                match member {
                    "GetConnectionUnixUser" => drop(w.u32(uid)),
                    "GetConnectionUnixProcessID" => drop(w.u32(pid)),
                    _ => drop(w.array(8, |w| for (k, v) in [("UnixUserID", uid), ("ProcessID", pid)] { w.align(8).str(k).sig("u").u32(v); })),
                }
                if member == "GetConnectionCredentials" { "a{sv}" } else { "u" }
            }
            "AddMatch" => {
                let Some(rule) = Rule::parse(name!()) else { return Some(Err(("org.freedesktop.DBus.Error.MatchRuleInvalid", "Match rule cannot be parsed".into()))) };
                self.conns.get_mut(&id)?.rules.push(rule);
                ""
            }
            "RemoveMatch" => {
                let text = name!();
                let rules = &mut self.conns.get_mut(&id)?.rules;
                let Some(i) = rules.iter().position(|r| r.text == text) else { return Some(Err(("org.freedesktop.DBus.Error.MatchRuleNotFound", "The given match rule wasn't found and can't be removed".into()))) };
                rules.remove(i);
                ""
            }
            "StartServiceByName" => {
                let name = name!();
                if name == DRIVER || self.native(name) || self.owner(name).is_some() {
                    w.u32(2);
                    "u"
                } else {
                    let name = name.to_string();
                    self.start(&name).calls.push((id, m.serial));
                    return None;
                }
            }
            "GetId" => {
                w.str(&self.guid);
                "s"
            }
            "UpdateActivationEnvironment" | "ReloadConfig" => "",
            "Get" | "GetAll" if m.interface.as_deref() == Some(PROPERTIES) => {
                let _interface = r.str();
                if member == "Get" {
                    match r.str() {
                        Some("Features") => drop(w.sig("as").strings([""; 0])),
                        Some("Interfaces") => drop(w.sig("as").strings([""; 0])),
                        _ => return Some(Err(("org.freedesktop.DBus.Error.UnknownProperty", "no such property".into()))),
                    }
                    "v"
                } else {
                    w.array(8, |w| for k in ["Features", "Interfaces"] { w.align(8).str(k).sig("as").strings([""; 0]); });
                    "a{sv}"
                }
            }
            _ => return Some(Err((UNKNOWN, format!("{DRIVER} does not understand message {member}")))),
        };
        Some(Ok((sig, w)))
    }

    fn notifications(&mut self, m: &Message, member: &str) -> Answer {
        let mut w = Writer::default();
        let mut r = Reader::new(&m.body);
        match member {
            "GetCapabilities" => {
                w.strings(["body"]);
                Ok(("as", w))
            }
            "GetServerInformation" => {
                w.str("LoOS").str("LoOS").str("1.0").str("1.2");
                Ok(("ssss", w))
            }
            "Notify" => {
                let mut read = || Some((r.str()?, r.u32()?, r.str()?, r.str()?, r.str()?));
                let Some((app, replaces, _icon, title, body)) = read() else { return Err((BAD_ARGS, "wrong arguments for Notify".into())) };
                self.notes.push(Note { app: app.into(), title: title.into(), body: plain(body) });
                self.note_id = self.note_id.wrapping_add(1).max(1);
                w.u32(if replaces != 0 { replaces } else { self.note_id });
                Ok(("u", w))
            }
            "CloseNotification" => Ok(("", w)),
            _ => Err((UNKNOWN, format!("no method {member}"))),
        }
    }

    /// What the services answer and tell, on its way.
    fn replies(&mut self, list: Vec<Reply>) {
        for r in list {
            match r {
                Reply::Answer { to, serial, service, result } => {
                    let call = Message { serial, ..Message::default() };
                    if serial == 0 {
                        continue; // nobody waits for it
                    }
                    match result {
                        Ok((sig, w)) => self.answer(to, &call, service, sig, w.0),
                        Err((error, why)) => self.fail(to, &call, error, &why),
                    }
                }
                Reply::Signal { to, service, path, interface, member, signature, body } => {
                    let m = Message {
                        kind: SIGNAL, flags: NO_REPLY, serial: self.next_serial(), path: Some(path), interface: Some(interface.into()), member: Some(member.into()),
                        to: to.and_then(|t| self.unique(t)), from: Some(service.into()), signature: signature.into(), body: body.0, ..Message::default()
                    };
                    match to {
                        Some(to) => self.send(to, &m, Vec::new()),
                        None => self.broadcast(&m),
                    }
                }
                Reply::Note { app, title, body } => self.notes.push(Note { app, title, body: plain(&body) }),
            }
        }
    }

    /// The world changed: whoever listens hears of it.
    pub fn set_world(&mut self, world: &World) {
        let r = self.apis.set_world(world);
        self.replies(r);
    }
    /// The answer to one of [`Apis::take_asks`].
    pub fn asked(&mut self, token: u32, answer: Result<Vec<u8>, String>) {
        let r = self.apis.asked(token, answer);
        self.replies(r);
    }
    /// A Bluetooth device sent a value on its own account.
    pub fn value(&mut self, addr: loos_bluetooth::Addr, handle: u16, data: &[u8]) {
        let r = self.apis.value(addr, handle, data);
        self.replies(r);
    }
    /// The process behind connection `id`.
    pub fn who(&self, id: usize) -> Option<u32> {
        self.conns.get(&id).map(|c| c.who.0)
    }
}

/// Text without the markup that notifications may have.
fn plain(s: &str) -> String {
    let (mut out, mut inside) = (String::new(), false);
    for c in s.chars() {
        match c {
            '<' => inside = true,
            '>' if inside => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&amp;", "&")
}

const INTROSPECT_BUS: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node><interface name="org.freedesktop.DBus"><method name="Hello"><arg direction="out" type="s"/></method><method name="RequestName"><arg direction="in" type="s"/><arg direction="in" type="u"/><arg direction="out" type="u"/></method><method name="ReleaseName"><arg direction="in" type="s"/><arg direction="out" type="u"/></method><method name="StartServiceByName"><arg direction="in" type="s"/><arg direction="in" type="u"/><arg direction="out" type="u"/></method><method name="NameHasOwner"><arg direction="in" type="s"/><arg direction="out" type="b"/></method><method name="ListNames"><arg direction="out" type="as"/></method><method name="ListActivatableNames"><arg direction="out" type="as"/></method><method name="AddMatch"><arg direction="in" type="s"/></method><method name="RemoveMatch"><arg direction="in" type="s"/></method><method name="GetNameOwner"><arg direction="in" type="s"/><arg direction="out" type="s"/></method><method name="GetId"><arg direction="out" type="s"/></method><signal name="NameOwnerChanged"><arg type="s"/><arg type="s"/><arg type="s"/></signal><signal name="NameLost"><arg type="s"/></signal><signal name="NameAcquired"><arg type="s"/></signal></interface></node>"#;
const INTROSPECT_NOTES: &str = r#"<node><interface name="org.freedesktop.Notifications"><method name="Notify"><arg direction="in" type="s"/><arg direction="in" type="u"/><arg direction="in" type="s"/><arg direction="in" type="s"/><arg direction="in" type="s"/><arg direction="in" type="as"/><arg direction="in" type="a{sv}"/><arg direction="in" type="i"/><arg direction="out" type="u"/></method><method name="CloseNotification"><arg direction="in" type="u"/></method><method name="GetCapabilities"><arg direction="out" type="as"/></method><method name="GetServerInformation"><arg direction="out" type="s"/><arg direction="out" type="s"/><arg direction="out" type="s"/><arg direction="out" type="s"/></method></interface></node>"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn call(serial: u32, to: &str, member: &str, sig: &str, body: Vec<u8>) -> Message {
        Message { kind: CALL, serial, path: Some("/x".into()), interface: Some(if to == DRIVER { DRIVER } else { "a.B" }.into()), member: Some(member.into()), to: Some(to.into()), signature: sig.into(), body, ..Message::default() }
    }
    fn strs(s: &[&str]) -> Vec<u8> {
        let mut w = Writer::default();
        s.iter().for_each(|s| { w.str(s); });
        w.0
    }
    fn join(b: &mut Bus<u32>, id: usize) {
        b.connect(id, 100 + id as u32, 1000);
        assert!(b.feed(id, b"\0AUTH EXTERNAL 31303030\r\nNEGOTIATE_UNIX_FD\r\nBEGIN\r\n", Vec::new()));
        let hello = call(1, DRIVER, "Hello", "", Vec::new());
        assert!(b.feed(id, &hello.bytes(), Vec::new()));
    }
    /// What everybody got since the last time, as messages.
    fn got(b: &mut Bus<u32>) -> Vec<(usize, Message, Vec<u32>)> {
        b.take_out().into_iter().filter_map(|o| Some((o.to, Message::read(&o.data).ok()??.0, o.fds))).collect()
    }
    fn request(name: &str, flags: u32) -> Vec<u8> {
        let mut w = Writer::default();
        w.str(name).u32(flags);
        w.0
    }

    #[test]
    fn a_message_survives_reading_and_writing() {
        let m = Message { from: None, reply_to: Some(7), fds: 2, ..call(5, "org.x.Y", "Do", "sa{sv}as", vec![1, 2, 3]) };
        let b = m.bytes();
        assert_eq!(Message::read(&b).unwrap().unwrap(), (m, b.len()));
        assert_eq!(Message::read(&b[..b.len() - 1]), Ok(None));
        assert!(Message::read(&[b'B'; 40]).is_err());
    }

    #[test]
    fn two_programs_talk() {
        let mut b = Bus::new("abc".into(), true);
        join(&mut b, 1);
        join(&mut b, 2);
        assert!(got(&mut b).iter().any(|(to, m, _)| *to == 2 && m.kind == RETURN && m.strings() == [Some((":1.2", false))]));
        b.feed(2, &call(2, DRIVER, "RequestName", "su", request("org.x.Y", 0)).bytes(), Vec::new());
        assert!(got(&mut b).iter().any(|(_, m, _)| m.reply_to == Some(2) && m.body == 1u32.to_le_bytes()));
        // A call with a descriptor, its answer, and an answer nobody asked for.
        let m = Message { fds: 1, ..call(9, "org.x.Y", "Do", "s", strs(&["hi"])) };
        let bytes = m.bytes();
        b.feed(1, &bytes[..20], vec![55]);
        assert!(got(&mut b).is_empty(), "not all there");
        b.feed(1, &bytes[20..], Vec::new());
        let g = got(&mut b);
        assert_eq!((g[0].0, g[0].1.from.as_deref(), &g[0].2[..]), (2, Some(":1.1"), &[55][..]));
        let back = Message { kind: RETURN, serial: 3, reply_to: Some(9), to: Some(":1.1".into()), ..Message::default() };
        b.feed(2, &back.bytes(), Vec::new());
        b.feed(2, &back.bytes(), Vec::new());
        assert_eq!(got(&mut b).len(), 1);
        // It leaves without answering.
        b.feed(1, &m.bytes(), vec![56]);
        got(&mut b);
        b.gone(2);
        assert_eq!(got(&mut b)[0].1.error.as_deref(), Some("org.freedesktop.DBus.Error.NoReply"));
    }

    #[test]
    fn names_queue_and_signals_find_their_listeners() {
        let mut b = Bus::new("abc".into(), true);
        (1..4).for_each(|i| join(&mut b, i));
        got(&mut b);
        b.feed(3, &call(2, DRIVER, "AddMatch", "s", strs(&["type='signal',sender='org.x.Y',arg0namespace='a.b'"])).bytes(), Vec::new());
        b.feed(3, &call(3, DRIVER, "AddMatch", "s", strs(&["member='NameOwnerChanged',arg0='org.x.Y'"])).bytes(), Vec::new());
        for i in [1, 2] {
            b.feed(i, &call(4, DRIVER, "RequestName", "su", request("org.x.Y", 0)).bytes(), Vec::new());
        }
        assert_eq!(got(&mut b).iter().filter(|(to, m, _)| *to == 3 && m.kind == SIGNAL).count(), 1);
        let s = |arg| Message { kind: SIGNAL, serial: 8, path: Some("/p".into()), interface: Some("i.F".into()), member: Some("S".into()), signature: "s".into(), body: strs(&[arg]), ..Message::default() }.bytes();
        for (from, arg, heard) in [(1, "a.b.c", 1), (1, "a.bc", 0), (2, "a.b", 0)] {
            b.feed(from, &s(arg), Vec::new());
            assert_eq!(got(&mut b).len(), heard, "{from} {arg}");
        }
        b.gone(1);
        assert!(got(&mut b).iter().any(|(to, m, _)| *to == 2 && m.member.as_deref() == Some("NameAcquired")), "the next in the queue has it");
    }

    #[test]
    fn services_start_when_they_are_needed() {
        let mut b = Bus::new("abc".into(), true);
        join(&mut b, 1);
        got(&mut b);
        b.feed(1, &call(5, "org.x.Y", "Do", "", Vec::new()).bytes(), Vec::new());
        b.feed(1, &call(6, "org.no.Such", "Do", "", Vec::new()).bytes(), Vec::new());
        assert_eq!(b.take_wanted(), ["org.x.Y", "org.no.Such"]);
        b.start_failed("org.no.Such", NO_SERVICE, "none");
        assert_eq!(got(&mut b)[0].1.reply_to, Some(6));
        join(&mut b, 2);
        b.feed(2, &call(2, DRIVER, "RequestName", "su", request("org.x.Y", 0)).bytes(), Vec::new());
        assert!(got(&mut b).iter().any(|(to, m, _)| *to == 2 && m.member.as_deref() == Some("Do")), "the call that started it");
    }

    #[test]
    fn the_desktop_answers() {
        let mut b = Bus::new("abc".into(), true);
        join(&mut b, 1);
        got(&mut b);
        let mut w = Writer::default();
        w.str("Mail").u32(0).str("").str("New").str("<b>Hi</b> &amp; bye").strings([""; 0]).array(8, |_| {}).u32(0);
        b.feed(1, &call(5, NOTIFICATIONS, "Notify", "susssasa{sv}i", w.0).bytes(), Vec::new());
        assert_eq!(b.take_notes(), [Note { app: "Mail".into(), title: "New".into(), body: "Hi & bye".into() }]);
        let m = Message { path: Some("/org/freedesktop/portal/desktop".into()), interface: Some("org.freedesktop.portal.Settings".into()), ..call(6, PORTAL, "Read", "ss", strs(&["org.freedesktop.appearance", "color-scheme"])) };
        b.feed(1, &m.bytes(), Vec::new());
        let g = got(&mut b);
        assert_eq!((g[1].1.signature.as_str(), &g[1].1.body[..]), ("v", &[1, b'v', 0, 1, b'u', 0, 0, 0, 1, 0, 0, 0][..]));
    }

    #[test]
    fn nonsense_is_shown_the_door() {
        let mut b: Bus<u32> = Bus::new("abc".into(), true);
        b.connect(1, 1, 1);
        assert!(!b.feed(1, b"GET / HTTP/1.1\r\n", Vec::new()));
        b.connect(2, 1, 1);
        assert!(!b.feed(2, b"\0BEGIN\r\n", Vec::new()), "without saying who it is");
        join(&mut b, 3);
        assert!(!b.feed(3, &[0xff; 64], Vec::new()));
        // Lengths that lie.
        join(&mut b, 4);
        let mut m = call(4, DRIVER, "GetNameOwner", "s", strs(&["abc"]));
        m.body[0] = 200;
        assert!(b.feed(4, &m.bytes(), Vec::new()));
        assert_eq!(got(&mut b).last().unwrap().1.error.as_deref(), Some(BAD_ARGS));
    }
}
