//! What the services for programs (`loos_lin::apis`) need from the system: how the network is, where the computer is, the
//! Bluetooth adapter, the user's permission, and a browser for links.
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_void};
use kernel::services::RADIO;
use loos_bluetooth::{Host, Packet};
use loos_lin::apis::{Place, Resource, Want, World};
use loos_lin::sys::{LinSystem, Pid};
use loos_shell::desktop::Desktop;
use loos_shell::{config, perms, place};
use loos_vfs::Vfs;

/// The bus that has Bluetooth.
const SYSTEM: usize = 1;
/// How often the services look at how things are (ms).
const LOOK_MS: u32 = 100;

extern "C" {
    fn rtc_unix() -> u64;
}

/// What the user said, to be passed on: bus, question, yes.
struct Said(UnsafeCell<Vec<(usize, u32, bool)>>);
// SAFETY: used with the kernel lock held, by the boot processor.
unsafe impl Sync for Said {}
static SAID: Said = Said(UnsafeCell::new(Vec::new()));

unsafe extern "C" fn said(_app: *const c_char, _res: i32, yes: bool, question: *mut c_void) {
    let q = question as usize;
    // SAFETY: see the Sync impl.
    unsafe { &mut *SAID.0.get() }.push((q >> 32, q as u32, yes));
}

pub(crate) struct Services {
    host: Option<Host>,
    place: Option<Place>,
    looked: Option<u32>,
    bluetooth: bool,
}

impl Services {
    pub(crate) fn new() -> Self {
        Services { host: None, place: None, looked: None, bluetooth: false }
    }

    /// Once per step of the main loop. `program` names the program a process belongs to.
    pub(crate) fn pump(&mut self, sys: &mut LinSystem<Vfs>, mut desk: Option<&mut Desktop>, program: impl Fn(&LinSystem<Vfs>, Pid) -> Option<Vec<u8>>) {
        let now = kernel::log::now_ms();
        self.receive(now);
        let done = self.host.as_mut().map(Host::take_done).unwrap_or_default();
        // Who hears that something is done finds things as they are after it.
        if !done.is_empty() || self.looked.is_none_or(|t| now.wrapping_sub(t) >= LOOK_MS) {
            self.looked = Some(now);
            self.look(sys, desk.as_deref());
        }
        for (token, r) in done {
            sys.answer_ask(SYSTEM, token, r);
        }
        for (addr, handle, v) in self.host.as_mut().map(Host::take_values).unwrap_or_default() {
            sys.bluetooth_value(addr, handle, &v);
        }
        for (bus, ask) in sys.take_asks() {
            match ask.want {
                Want::Bluetooth(b) => match &mut self.host {
                    Some(h) => h.ask(ask.token, b),
                    None => sys.answer_ask(bus, ask.token, Err("there is no Bluetooth adapter".into())),
                },
                Want::Open(link) => {
                    let r = desk.as_deref_mut().map(|d| d.open_url(link.as_bytes()));
                    sys.answer_ask(bus, ask.token, r.map(|()| Vec::new()).ok_or("there is no desktop".into()));
                }
                Want::Permission(what) => {
                    let who = sys.who_asks(bus, ask.conn).and_then(|(pid, flatpak)| flatpak.or_else(|| name(&program(sys, pid)?)));
                    let (Some(d), Some(who)) = (desk.as_deref_mut(), who) else {
                        sys.answer_ask(bus, ask.token, Err("there is nobody to ask".into()));
                        continue;
                    };
                    let res = match what { Resource::Location => perms::RES_LOCATION, Resource::Bluetooth => perms::RES_BLUETOOTH };
                    perms::request(&mut d.perms, alloc::format!("{who}\0").as_bytes(), res, Some(said), (bus << 32 | ask.token as usize) as *mut c_void);
                }
            }
        }
        // SAFETY: see `Said`.
        for (bus, token, yes) in core::mem::take(unsafe { &mut *SAID.0.get() }) {
            sys.answer_ask(bus, token, if yes { Ok(Vec::new()) } else { Err("the user does not want that".into()) });
        }
        self.send();
    }

    /// Tells the services how things are.
    fn look(&mut self, sys: &mut LinSystem<Vfs>, desk: Option<&Desktop>) {
        self.bluetooth = desk.is_some_and(|d| config::boolean(&d.be, "bluetooth.on"));
        let at = desk.and_then(|d| place::of(&config::get(&d.be, "location.place")));
        let bt = self.host.as_ref().map(|h| h.view().clone()).unwrap_or_default();
        // SAFETY: the clock's seconds.
        let place = at.map(|p| Place { lat: p.lat, lon: p.lon, accuracy: p.accuracy, name: p.name, since: unsafe { rtc_unix() } });
        let same = |a: &Place, b: &Place| (a.lat, a.lon, &a.name) == (b.lat, b.lon, &b.name);
        if !place.as_ref().zip(self.place.as_ref()).is_some_and(|(a, b)| same(a, b)) {
            self.place = place;
        }
        let place = self.place.clone();
        sys.set_world(World { net: None, place, battery: None, bt }, lkm_net::connected());
    }

    /// What the adapter says. It is only used while the user has Bluetooth on.
    fn receive(&mut self, now: u32) {
        let radio = RADIO.get();
        if self.host.is_some() && (radio.is_none() || !self.bluetooth) {
            // Forgetting it takes its connections and the search along.
            radio.map(|r| r.command(&loos_bluetooth::RESET_PACKET));
            self.host = None;
        }
        let Some(radio) = radio.filter(|_| self.bluetooth) else { return };
        let h = self.host.get_or_insert_with(|| {
            radio.receive(&mut |_, _| {}); // said to somebody before
            Host::new()
        });
        radio.receive(&mut |event, bytes| if event { h.event(bytes) } else { h.data(bytes) });
        h.tick(u64::from(now));
        self.send();
    }

    fn send(&mut self) {
        let (Some(h), Some(radio)) = (&mut self.host, RADIO.get()) else { return };
        for p in h.take_out() {
            match p {
                Packet::Command(c) => radio.command(&c),
                Packet::Data(d) => radio.data(&d),
            };
        }
    }
}

/// What a program is called in questions about it: its file's name.
fn name(path: &[u8]) -> Option<String> {
    let path = String::from_utf8_lossy(path);
    let file = path.trim_end_matches('/').rsplit('/').next()?;
    Some(file.trim_end_matches(".sh").to_string()).filter(|n| !n.is_empty())
}
