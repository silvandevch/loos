//! What programs can ask a Linux desktop for beyond files and windows, under the names they know: whether there is a network
//! (NetworkManager, the portal's `NetworkMonitor`), where the computer is (GeoClue, the portal's `Location`), Bluetooth
//! (BlueZ), power (UPower), and the portal's smaller ones (open a link, notify, proxies, keep awake, settings).
//!
//! Every service is a table: [`Apis::objects`] says what objects there are and what their properties have for values.
//! Reading, listing, describing and telling about changes is the same for all of them; only the methods differ.
//! What is the user's to decide is asked first ([`Want::Permission`]).
use crate::dbus::{Answer, Message, Reader, Writer, BAD_ARGS, PORTAL, PROPERTIES, UNKNOWN};
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};
use loos_bluetooth::{address, Addr, Ask as BtAsk, Device, View};

const NM: &str = "org.freedesktop.NetworkManager";
const NM_ROOT: &str = "/org/freedesktop/NetworkManager";
const GEOCLUE: &str = "org.freedesktop.GeoClue2";
const BLUEZ: &str = "org.bluez";
const UPOWER: &str = "org.freedesktop.UPower";
const ADAPTER: &str = "/org/bluez/hci0";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";
const DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
const NO_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";

/// The network, if there is one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Net {
    /// The interface (`eth0`).
    pub name: String,
    /// Its driver.
    pub driver: String,
    /// Its hardware address.
    pub mac: [u8; 6],
    /// This computer's address, and how many bits of it name the network.
    pub ip: [u8; 4],
    /// See `ip`.
    pub prefix: u8,
    /// The way out.
    pub gateway: [u8; 4],
    /// Who knows names.
    pub dns: [u8; 4],
}

/// Where the computer is, as the user said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// Millionths of a degree, north and east.
    pub lat: i32,
    /// See `lat`.
    pub lon: i32,
    /// How far off that may be, metres.
    pub accuracy: u32,
    /// What it is called.
    pub name: String,
    /// When the user said so (Unix time).
    pub since: u64,
}

/// What the services tell about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct World {
    /// `None`: not connected.
    pub net: Option<Net>,
    /// `None`: the user did not say.
    pub place: Option<Place>,
    /// Percent in the battery, and whether it charges. `None` without one.
    pub battery: Option<(u8, bool)>,
    /// Bluetooth.
    pub bt: View,
}

/// What the user decides about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resource {
    /// Where the computer is.
    Location,
    /// Finding and using devices around it.
    Bluetooth,
}

/// What only the system can do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Want {
    /// May the program have this? The answer is `Ok` or `Err`.
    Permission(Resource),
    /// Open a link.
    Open(String),
    /// Something with Bluetooth. The answer has the value read.
    Bluetooth(BtAsk),
}
/// A question to the system, which [`Apis::asked`] gets the answer to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// Names it.
    pub token: u32,
    /// The connection of the program it is for.
    pub conn: usize,
    /// The question.
    pub want: Want,
}

/// What the bus is to deliver.
pub(crate) enum Reply {
    Answer { to: usize, serial: u32, service: &'static str, result: Answer },
    /// To one connection, or to whoever asked for such.
    Signal { to: Option<usize>, service: &'static str, path: String, interface: &'static str, member: &'static str, signature: &'static str, body: Writer },
    Note { app: String, title: String, body: String },
}

/// A property's value.
#[derive(Clone, Debug, PartialEq)]
enum Val {
    S(String),
    O(String),
    U(u32),
    Q(u16),
    N(i16),
    I(i32),
    B(bool),
    X(i64),
    D(f64),
    Uu(u32, u32),
    Tt(u64, u64),
    As(Vec<String>),
    Ao(Vec<String>),
    Au(Vec<u32>),
    Ay(Vec<u8>),
    Aau(Vec<Vec<u32>>),
    Dict(Vec<(String, Val)>),
    Dicts(Vec<Vec<(String, Val)>>),
    /// Values by number.
    Numbered(Vec<(u16, Val)>),
}
impl Val {
    fn sig(&self) -> &'static str {
        match self {
            Val::S(_) => "s",
            Val::O(_) => "o",
            Val::U(_) => "u",
            Val::Q(_) => "q",
            Val::N(_) => "n",
            Val::I(_) => "i",
            Val::B(_) => "b",
            Val::X(_) => "x",
            Val::D(_) => "d",
            Val::Uu(..) => "(uu)",
            Val::Tt(..) => "(tt)",
            Val::As(_) => "as",
            Val::Ao(_) => "ao",
            Val::Au(_) => "au",
            Val::Ay(_) => "ay",
            Val::Aau(_) => "aau",
            Val::Dict(_) => "a{sv}",
            Val::Dicts(_) => "aa{sv}",
            Val::Numbered(_) => "a{qv}",
        }
    }
    fn write(&self, w: &mut Writer) {
        match self {
            Val::S(s) | Val::O(s) => drop(w.str(s)),
            Val::U(v) => drop(w.u32(*v)),
            Val::I(v) => drop(w.u32(*v as u32)),
            Val::B(v) => drop(w.u32(u32::from(*v))),
            Val::Q(v) => w.align(2).0.extend(v.to_le_bytes()),
            Val::N(v) => w.align(2).0.extend(v.to_le_bytes()),
            Val::X(v) => w.align(8).0.extend(v.to_le_bytes()),
            Val::D(v) => w.align(8).0.extend(v.to_bits().to_le_bytes()),
            Val::Uu(a, b) => drop(w.align(8).u32(*a).u32(*b)),
            Val::Tt(a, b) => {
                w.align(8).0.extend(a.to_le_bytes());
                w.0.extend(b.to_le_bytes());
            }
            Val::As(l) | Val::Ao(l) => drop(w.strings(l)),
            Val::Au(l) => drop(w.array(4, |w| l.iter().for_each(|v| drop(w.u32(*v))))),
            Val::Ay(b) => drop(w.array(1, |w| w.0.extend(b))),
            Val::Aau(l) => drop(w.array(4, |w| l.iter().for_each(|v| drop(w.array(4, |w| v.iter().for_each(|v| drop(w.u32(*v)))))))),
            Val::Dict(d) => dict(w, d.iter().map(|(k, v)| (k.as_str(), v))),
            Val::Dicts(l) => drop(w.array(4, |w| l.iter().for_each(|d| dict(w, d.iter().map(|(k, v)| (k.as_str(), v)))))),
            Val::Numbered(l) => drop(w.array(8, |w| for (k, v) in l {
                w.align(8).0.extend(k.to_le_bytes());
                v.variant(w);
            })),
        }
    }
    fn variant(&self, w: &mut Writer) {
        w.sig(self.sig());
        self.write(w);
    }
}
/// `a{sv}`
fn dict<'a>(w: &mut Writer, d: impl Iterator<Item = (&'a str, &'a Val)>) {
    w.array(8, |w| for (k, v) in d {
        w.align(8).str(k);
        v.variant(w);
    });
}

type Props = Vec<(&'static str, Val)>;
/// What an object is, by interface.
type Ifaces = Vec<(&'static str, Props)>;
/// `a{sa{sv}}`
fn write_ifaces(w: &mut Writer, i: &Ifaces) {
    w.array(8, |w| for (name, props) in i {
        w.align(8).str(name);
        dict(w, props.iter().map(|(k, v)| (*k, v)));
    });
}

fn s(v: &str) -> Val {
    Val::S(v.into())
}
fn o(v: &str) -> Val {
    Val::O(v.into())
}
/// An address as NetworkManager has it: the bytes in memory are those on the wire.
fn wire(ip: [u8; 4]) -> u32 {
    u32::from_le_bytes(ip)
}
fn dotted(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// The arguments and results of the methods, by interface: what programs that ask for a description need.
const METHODS: &[(&str, &[(&str, &str, &str)])] = &[
    (NM, &[
        ("GetDevices", "", "ao"), ("GetAllDevices", "", "ao"), ("GetDeviceByIpIface", "s", "o"), ("state", "", "u"),
        ("CheckConnectivity", "", "u"), ("GetPermissions", "", "a{ss}"), ("Reload", "u", ""),
    ]),
    ("org.freedesktop.NetworkManager.Settings", &[("ListConnections", "", "ao"), ("GetConnectionByUuid", "s", "o")]),
    ("org.freedesktop.NetworkManager.Settings.Connection", &[("GetSettings", "", "a{sa{sv}}")]),
    ("org.freedesktop.GeoClue2.Manager", &[("GetClient", "", "o"), ("CreateClient", "", "o"), ("DeleteClient", "o", ""), ("AddAgent", "s", "")]),
    ("org.freedesktop.GeoClue2.Client", &[("Start", "", ""), ("Stop", "", "")]),
    (UPOWER, &[("EnumerateDevices", "", "ao"), ("GetDisplayDevice", "", "o"), ("GetCriticalAction", "", "s")]),
    ("org.freedesktop.UPower.Device", &[("Refresh", "", "")]),
    ("org.bluez.AgentManager1", &[("RegisterAgent", "os", ""), ("UnregisterAgent", "o", ""), ("RequestDefaultAgent", "o", "")]),
    ("org.bluez.Adapter1", &[("StartDiscovery", "", ""), ("StopDiscovery", "", ""), ("SetDiscoveryFilter", "a{sv}", ""), ("GetDiscoveryFilters", "", "as"), ("RemoveDevice", "o", "")]),
    ("org.bluez.Device1", &[("Connect", "", ""), ("Disconnect", "", ""), ("Pair", "", ""), ("CancelPairing", "", "")]),
    ("org.bluez.GattCharacteristic1", &[("ReadValue", "a{sv}", "ay"), ("WriteValue", "aya{sv}", ""), ("StartNotify", "", ""), ("StopNotify", "", "")]),
    ("org.bluez.GattDescriptor1", &[("ReadValue", "a{sv}", "ay"), ("WriteValue", "aya{sv}", "")]),
    ("org.freedesktop.portal.NetworkMonitor", &[("GetAvailable", "", "b"), ("GetMetered", "", "b"), ("GetConnectivity", "", "u"), ("GetStatus", "", "a{sv}"), ("CanReach", "su", "b")]),
    ("org.freedesktop.portal.Location", &[("CreateSession", "a{sv}", "o"), ("Start", "osa{sv}", "o")]),
    ("org.freedesktop.portal.OpenURI", &[("OpenURI", "ssa{sv}", "o")]),
    ("org.freedesktop.portal.Notification", &[("AddNotification", "sa{sv}", ""), ("RemoveNotification", "s", "")]),
    ("org.freedesktop.portal.Inhibit", &[("Inhibit", "sua{sv}", "o")]),
    ("org.freedesktop.portal.ProxyResolver", &[("Lookup", "s", "as")]),
    ("org.freedesktop.portal.Settings", &[("ReadAll", "as", "a{sa{sv}}"), ("Read", "ss", "v"), ("ReadOne", "ss", "v")]),
];

/// What a program at GeoClue set up.
struct Client {
    conn: usize,
    desktop: String,
    accuracy: u32,
    distance: u32,
    time: u32,
    active: bool,
    /// Places it was told; the last has an object.
    told: u32,
}

/// What happens when an answer comes.
enum Then {
    /// The call is made again: by then the program may.
    Again { conn: usize, me: String, service: &'static str, call: Message },
    /// The caller gets it, as bytes or as nothing.
    Tell { conn: usize, serial: u32, service: &'static str, bytes: bool },
    /// A portal request ends.
    Request { conn: usize, path: String },
    /// A portal's location session begins, or does not.
    Session { conn: usize, path: String, session: String },
}

/// The services of one bus.
pub struct Apis {
    names: &'static [&'static str],
    world: World,
    /// The desktop is dark.
    pub(crate) dark: bool,
    /// What the user allowed the programs behind the connections.
    may: BTreeSet<(usize, Resource)>,
    asks: Vec<Ask>,
    then: BTreeMap<u32, Then>,
    token: u32,
    clients: BTreeMap<u32, Client>,
    /// Location sessions of the portal: whose, how exactly, begun.
    sessions: BTreeMap<String, (usize, u32, bool)>,
    /// Who looks for Bluetooth devices.
    looking: BTreeSet<usize>,
    /// Who listens to a value.
    listening: BTreeSet<(Addr, u16, usize)>,
    /// Programs that were told that there is no place set.
    told_unset: BTreeSet<usize>,
}

impl Apis {
    pub(crate) fn new(session: bool) -> Self {
        Apis {
            names: if session { &[PORTAL] } else { &[NM, GEOCLUE, BLUEZ, UPOWER] },
            world: World::default(),
            dark: true,
            may: BTreeSet::new(),
            asks: Vec::new(),
            then: BTreeMap::new(),
            token: 0,
            clients: BTreeMap::new(),
            sessions: BTreeMap::new(),
            looking: BTreeSet::new(),
            listening: BTreeSet::new(),
            told_unset: BTreeSet::new(),
        }
    }
    pub(crate) fn names(&self) -> &'static [&'static str] {
        self.names
    }
    pub(crate) fn has(&self, name: &str) -> bool {
        self.names.contains(&name)
    }
    /// Questions to the system.
    pub fn take_asks(&mut self) -> Vec<Ask> {
        core::mem::take(&mut self.asks)
    }
    fn ask(&mut self, conn: usize, want: Want, then: Then) {
        self.token = self.token.wrapping_add(1).max(1);
        self.then.insert(self.token, then);
        self.asks.push(Ask { token: self.token, conn, want });
    }

    // ---------------------------------------------------------------- objects

    /// Every object of a service, for whoever may see all of them.
    fn objects(&self, service: &str) -> Vec<(String, Ifaces)> {
        match service {
            NM => self.network(),
            GEOCLUE => self.geoclue(),
            BLUEZ => self.bluez(),
            UPOWER => self.power(),
            _ => vec![(PORTAL_PATH.into(), self.portal())],
        }
    }
    /// The object that lists the others.
    fn root(service: &str) -> &'static str {
        if service == NM { "/org/freedesktop" } else { "/" }
    }

    fn network(&self) -> Vec<(String, Ifaces)> {
        const DEVICE: &str = "/org/freedesktop/NetworkManager/Devices/1";
        const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/1";
        const IP4: &str = "/org/freedesktop/NetworkManager/IP4Config/1";
        const SAVED: &str = "/org/freedesktop/NetworkManager/Settings/1";
        const UUID: &str = "10057e57-0000-4000-8000-000000000001";
        let n = self.world.net.as_ref();
        let (up, paths) = (n.is_some(), |p: &str| if n.is_some() { vec![p.to_string()] } else { Vec::new() });
        let mut out = vec![
            (NM_ROOT.to_string(), vec![(NM, vec![
                ("Devices", Val::Ao(paths(DEVICE))), ("AllDevices", Val::Ao(paths(DEVICE))), ("Checkpoints", Val::Ao(Vec::new())), ("NetworkingEnabled", Val::B(true)),
                ("WirelessEnabled", Val::B(false)), ("WirelessHardwareEnabled", Val::B(false)), ("WwanEnabled", Val::B(false)), ("WwanHardwareEnabled", Val::B(false)),
                ("RadioFlags", Val::U(0)), ("ActiveConnections", Val::Ao(paths(ACTIVE))), ("PrimaryConnection", o(if up { ACTIVE } else { "/" })),
                ("PrimaryConnectionType", s(if up { "802-3-ethernet" } else { "" })), ("Metered", Val::U(4)), ("ActivatingConnection", o("/")), ("Startup", Val::B(false)),
                ("Version", s("1.50.0")), ("VersionInfo", Val::Au(Vec::new())), ("Capabilities", Val::Au(Vec::new())), ("State", Val::U(if up { 70 } else { 20 })),
                ("Connectivity", Val::U(if up { 4 } else { 1 })), ("ConnectivityCheckAvailable", Val::B(false)), ("ConnectivityCheckEnabled", Val::B(false)),
                ("ConnectivityCheckUri", s("")), ("GlobalDnsConfiguration", Val::Dict(Vec::new())),
            ])]),
            (format!("{NM_ROOT}/Settings"), vec![("org.freedesktop.NetworkManager.Settings", vec![
                ("Connections", Val::Ao(paths(SAVED))), ("Hostname", s("loos")), ("CanModify", Val::B(false)), ("VersionId", Val::X(1)),
            ])]),
        ];
        let Some(n) = n else { return out };
        let mac = n.mac.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
        out.push((DEVICE.into(), vec![
            ("org.freedesktop.NetworkManager.Device", vec![
                ("Udi", s("/sys/devices/virtual/net/eth0")), ("Path", s("")), ("Interface", s(&n.name)), ("IpInterface", s(&n.name)), ("Driver", s(&n.driver)),
                ("DriverVersion", s("")), ("FirmwareVersion", s("")), ("Capabilities", Val::U(3)), ("Ip4Address", Val::U(wire(n.ip))), ("State", Val::U(100)),
                ("StateReason", Val::Uu(100, 0)), ("ActiveConnection", o(ACTIVE)), ("Ip4Config", o(IP4)), ("Dhcp4Config", o("/")), ("Ip6Config", o("/")),
                ("Dhcp6Config", o("/")), ("Managed", Val::B(true)), ("Autoconnect", Val::B(true)), ("FirmwareMissing", Val::B(false)), ("NmPluginMissing", Val::B(false)),
                ("DeviceType", Val::U(1)), ("AvailableConnections", Val::Ao(vec![SAVED.into()])), ("PhysicalPortId", s("")), ("Mtu", Val::U(1500)), ("Metered", Val::U(4)),
                ("LldpNeighbors", Val::Dicts(Vec::new())), ("Real", Val::B(true)), ("Ip4Connectivity", Val::U(4)), ("Ip6Connectivity", Val::U(1)), ("InterfaceFlags", Val::U(0x10003)),
                ("HwAddress", s(&mac)), ("Ports", Val::Ao(Vec::new())),
            ]),
            ("org.freedesktop.NetworkManager.Device.Wired", vec![
                ("HwAddress", s(&mac)), ("PermHwAddress", s(&mac)), ("Speed", Val::U(1000)), ("S390Subchannels", Val::As(Vec::new())), ("Carrier", Val::B(true)),
            ]),
        ]));
        out.push((ACTIVE.into(), vec![("org.freedesktop.NetworkManager.Connection.Active", vec![
            ("Connection", o(SAVED)), ("SpecificObject", o("/")), ("Id", s("Wired")), ("Uuid", s(UUID)), ("Type", s("802-3-ethernet")), ("Devices", Val::Ao(vec![DEVICE.into()])),
            ("State", Val::U(2)), ("StateFlags", Val::U(0x4c)), ("Default", Val::B(true)), ("Ip4Config", o(IP4)), ("Dhcp4Config", o("/")), ("Default6", Val::B(false)),
            ("Ip6Config", o("/")), ("Dhcp6Config", o("/")), ("Vpn", Val::B(false)), ("Controller", o("/")), ("Master", o("/")),
        ])]));
        let mask = if n.prefix == 0 { 0 } else { u32::MAX << (32 - u32::from(n.prefix.min(32))) };
        let net = (u32::from_be_bytes(n.ip) & mask).to_be_bytes();
        let route = |dest: [u8; 4], prefix: u8, hop: Option<[u8; 4]>| {
            let mut d = vec![("dest".to_string(), s(&dotted(dest))), ("prefix".into(), Val::U(prefix.into())), ("metric".into(), Val::U(100))];
            d.extend(hop.map(|h| ("next-hop".to_string(), s(&dotted(h)))));
            d
        };
        out.push((IP4.into(), vec![("org.freedesktop.NetworkManager.IP4Config", vec![
            ("Addresses", Val::Aau(vec![vec![wire(n.ip), n.prefix.into(), wire(n.gateway)]])),
            ("AddressData", Val::Dicts(vec![vec![("address".into(), s(&dotted(n.ip))), ("prefix".into(), Val::U(n.prefix.into()))]])),
            ("Gateway", s(&dotted(n.gateway))), ("Routes", Val::Aau(Vec::new())), ("RouteData", Val::Dicts(vec![route(net, n.prefix, None), route([0; 4], 0, Some(n.gateway))])),
            ("Nameservers", Val::Au(vec![wire(n.dns)])), ("NameserverData", Val::Dicts(vec![vec![("address".into(), s(&dotted(n.dns)))]])),
            ("Domains", Val::As(Vec::new())), ("Searches", Val::As(Vec::new())), ("DnsOptions", Val::As(Vec::new())), ("DnsPriority", Val::I(100)),
            ("WinsServers", Val::Au(Vec::new())), ("WinsServerData", Val::As(Vec::new())),
        ])]));
        out.push((SAVED.into(), vec![("org.freedesktop.NetworkManager.Settings.Connection", vec![("Unsaved", Val::B(false)), ("Flags", Val::U(0)), ("Filename", s("")), ("VersionId", Val::X(1))])]));
        out
    }

    fn power(&self) -> Vec<(String, Ifaces)> {
        let (percent, charging) = self.world.battery.unwrap_or((0, false));
        let there = self.world.battery.is_some();
        vec![
            ("/org/freedesktop/UPower".into(), vec![(UPOWER, vec![("DaemonVersion", s("1.90.0")), ("OnBattery", Val::B(there && !charging)), ("LidIsClosed", Val::B(false)), ("LidIsPresent", Val::B(false))])]),
            ("/org/freedesktop/UPower/devices/DisplayDevice".into(), vec![("org.freedesktop.UPower.Device", vec![
                ("NativePath", s("")), ("Vendor", s("")), ("Model", s("")), ("Serial", s("")), ("Type", Val::U(if there { 2 } else { 0 })), ("PowerSupply", Val::B(there)),
                ("HasHistory", Val::B(false)), ("HasStatistics", Val::B(false)), ("Online", Val::B(false)), ("Energy", Val::D(0.0)), ("EnergyEmpty", Val::D(0.0)), ("EnergyFull", Val::D(0.0)),
                ("EnergyFullDesign", Val::D(0.0)), ("EnergyRate", Val::D(0.0)), ("Voltage", Val::D(0.0)), ("TimeToEmpty", Val::X(0)), ("TimeToFull", Val::X(0)),
                ("Percentage", Val::D(f64::from(percent))), ("IsPresent", Val::B(there)), ("State", Val::U(if !there { 0 } else if charging { 1 } else { 2 })), ("IsRechargeable", Val::B(there)),
                ("Capacity", Val::D(0.0)), ("Technology", Val::U(0)), ("WarningLevel", Val::U(if there && !charging && percent <= 10 { 3 } else { 1 })), ("BatteryLevel", Val::U(1)),
                ("IconName", s(if !there { "" } else if charging { "battery-good-charging-symbolic" } else { "battery-good-symbolic" })),
            ])]),
        ]
    }

    fn geoclue(&self) -> Vec<(String, Ifaces)> {
        let mut out = vec![("/org/freedesktop/GeoClue2/Manager".to_string(), vec![("org.freedesktop.GeoClue2.Manager", vec![
            ("InUse", Val::B(self.clients.values().any(|c| c.active))), ("AvailableAccuracyLevel", Val::U(if self.world.place.is_some() { 4 } else { 0 })),
        ])])];
        for (n, c) in &self.clients {
            let path = format!("/org/freedesktop/GeoClue2/Client/{n}");
            let place = self.world.place.as_ref().filter(|_| c.active && c.told > 0);
            let at = if place.is_some() { format!("{path}/Location/{}", c.told) } else { "/".into() };
            if let Some(p) = place {
                let (lat, lon, accuracy) = coarse(p, c.accuracy);
                out.push((at.clone(), vec![("org.freedesktop.GeoClue2.Location", vec![
                    ("Latitude", Val::D(lat)), ("Longitude", Val::D(lon)), ("Accuracy", Val::D(accuracy)), ("Altitude", Val::D(f64::MIN)), ("Speed", Val::D(-1.0)), ("Heading", Val::D(-1.0)),
                    ("Description", s(&p.name)), ("Timestamp", Val::Tt(p.since, 0)),
                ])]));
            }
            out.push((path, vec![("org.freedesktop.GeoClue2.Client", vec![
                ("Location", o(&at)), ("DistanceThreshold", Val::U(c.distance)), ("TimeThreshold", Val::U(c.time)), ("DesktopId", s(&c.desktop)), ("RequestedAccuracyLevel", Val::U(c.accuracy)), ("Active", Val::B(c.active)),
            ])]));
        }
        out
    }

    fn bluez(&self) -> Vec<(String, Ifaces)> {
        let mut out = vec![("/org/bluez".to_string(), vec![("org.bluez.AgentManager1", Vec::new())])];
        let Some(a) = &self.world.bt.adapter else { return out };
        out.push((ADAPTER.into(), vec![("org.bluez.Adapter1", vec![
            ("Address", s(&address(&a.addr))), ("AddressType", s("public")), ("Name", s("LoOS")), ("Alias", s("LoOS")), ("Class", Val::U(0x10_0104)), ("Powered", Val::B(a.powered)),
            ("PowerState", s(if a.powered { "on" } else { "off" })), ("Discoverable", Val::B(false)), ("DiscoverableTimeout", Val::U(180)), ("Pairable", Val::B(false)), ("PairableTimeout", Val::U(0)),
            ("Discovering", Val::B(a.discovering)), ("UUIDs", Val::As(Vec::new())), ("Modalias", s("")), ("Roles", Val::As(vec!["central".into()])),
        ])]));
        for d in &self.world.bt.devices {
            let path = device_path(&d.addr);
            let mut p = vec![
                ("Address", s(&address(&d.addr))), ("AddressType", s(if d.random { "random" } else { "public" })), ("Alias", s(&d.name.clone().unwrap_or_else(|| address(&d.addr).replace(':', "-")))),
                ("Paired", Val::B(false)), ("Bonded", Val::B(false)), ("Trusted", Val::B(false)), ("Blocked", Val::B(false)), ("LegacyPairing", Val::B(false)), ("Connected", Val::B(d.connected)),
                ("UUIDs", Val::As(d.uuids.clone())), ("Adapter", o(ADAPTER)), ("ServicesResolved", Val::B(d.resolved)),
            ];
            p.extend(d.name.as_deref().map(|n| ("Name", s(n))));
            p.extend((d.class != 0).then_some(("Class", Val::U(d.class))));
            p.extend((d.appearance != 0).then_some(("Appearance", Val::Q(d.appearance))));
            p.extend(icon(d).map(|i| ("Icon", s(i))));
            p.extend(d.rssi.map(|r| ("RSSI", Val::N(r))));
            p.extend(d.tx_power.map(|t| ("TxPower", Val::N(t.into()))));
            p.extend((!d.manufacturer.is_empty()).then(|| ("ManufacturerData", Val::Numbered(d.manufacturer.iter().map(|(c, b)| (*c, Val::Ay(b.clone()))).collect()))));
            p.extend((!d.service_data.is_empty()).then(|| ("ServiceData", Val::Dict(d.service_data.iter().map(|(u, b)| (u.clone(), Val::Ay(b.clone()))).collect()))));
            for v in &d.services {
                let sp = format!("{path}/service{:04x}", v.handles.0);
                for c in &v.chars {
                    let cp = format!("{sp}/char{:04x}", c.handle);
                    for (h, u) in &c.descs {
                        out.push((format!("{cp}/desc{h:04x}"), vec![("org.bluez.GattDescriptor1", vec![("UUID", s(u)), ("Characteristic", o(&cp)), ("Value", Val::Ay(Vec::new()))])]));
                    }
                    let flags = [(0, "broadcast"), (1, "read"), (2, "write-without-response"), (3, "write"), (4, "notify"), (5, "indicate")];
                    out.push((cp, vec![("org.bluez.GattCharacteristic1", vec![
                        ("UUID", s(&c.uuid)), ("Service", o(&sp)), ("Value", Val::Ay(Vec::new())), ("Notifying", Val::B(c.notifying)),
                        ("Flags", Val::As(flags.iter().filter(|f| c.props >> f.0 & 1 != 0).map(|f| f.1.into()).collect())),
                    ])]));
                }
                out.push((sp, vec![("org.bluez.GattService1", vec![("UUID", s(&v.uuid)), ("Device", o(&path)), ("Primary", Val::B(true)), ("Includes", Val::Ao(Vec::new()))])]));
            }
            out.push((path, vec![("org.bluez.Device1", p)]));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn portal(&self) -> Ifaces {
        let v = |n| vec![("version", Val::U(n))];
        vec![
            ("org.freedesktop.portal.Settings", v(2)),
            ("org.freedesktop.portal.NetworkMonitor", v(3)),
            ("org.freedesktop.portal.Location", v(1)),
            ("org.freedesktop.portal.OpenURI", v(3)),
            ("org.freedesktop.portal.Notification", v(1)),
            ("org.freedesktop.portal.Inhibit", v(3)),
            ("org.freedesktop.portal.ProxyResolver", v(1)),
            ("org.freedesktop.portal.PowerProfileMonitor", vec![("version", Val::U(1)), ("power-saver-enabled", Val::B(false))]),
        ]
    }

    /// The description of an object, for programs that look before they call.
    pub(crate) fn introspect(&mut self, service: &str, path: &str, dark: bool) -> String {
        self.dark = dark;
        let mut out = String::from("<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>");
        let objects = self.objects(service);
        let args = |sig: &str, dir: &str| {
            let (mut out, mut rest) = (String::new(), sig);
            while !rest.is_empty() {
                let left = crate::dbus::skip_type(rest.as_bytes()).map_or(0, <[u8]>::len);
                out += &format!("<arg type=\"{}\" direction=\"{dir}\"/>", &rest[..rest.len() - left]);
                rest = &rest[rest.len() - left..];
            }
            out
        };
        for (name, props) in objects.iter().filter(|x| x.0 == path).flat_map(|x| &x.1) {
            out += &format!("<interface name=\"{name}\">");
            for (m, i, r) in METHODS.iter().filter(|m| m.0 == *name).flat_map(|m| m.1) {
                out += &format!("<method name=\"{m}\">{}{}</method>", args(i, "in"), args(r, "out"));
            }
            for (p, v) in props {
                out += &format!("<property name=\"{p}\" type=\"{}\" access=\"read\"/>", v.sig());
            }
            out += "</interface>";
        }
        out += &format!("<interface name=\"{PROPERTIES}\"><method name=\"Get\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"v\" direction=\"out\"/></method><method name=\"GetAll\"><arg type=\"s\" direction=\"in\"/><arg type=\"a{{sv}}\" direction=\"out\"/></method><method name=\"Set\"><arg type=\"s\" direction=\"in\"/><arg type=\"s\" direction=\"in\"/><arg type=\"v\" direction=\"in\"/></method><signal name=\"PropertiesChanged\"><arg type=\"s\"/><arg type=\"a{{sv}}\"/><arg type=\"as\"/></signal></interface>");
        let dir = format!("{}/", path.trim_end_matches('/'));
        let below: BTreeSet<&str> = objects.iter().filter_map(|x| x.0.strip_prefix(&dir)?.split('/').next()).filter(|n| !n.is_empty()).collect();
        // A device around here is nobody's business without permission: its name is not in the list.
        for n in below.into_iter().filter(|n| !n.starts_with("dev_")) {
            out += &format!("<node name=\"{n}\"/>");
        }
        out + "</node>"
    }

    // ---------------------------------------------------------------- calls

    /// Whether connection `conn` may know of the object `path`.
    fn sees(&self, conn: usize, service: &str, path: &str) -> bool {
        match service {
            BLUEZ => !path.starts_with("/org/bluez/hci0/") || self.may.contains(&(conn, Resource::Bluetooth)),
            GEOCLUE => path.strip_prefix("/org/freedesktop/GeoClue2/Client/").is_none_or(|n| n.split('/').next().and_then(|n| n.parse().ok()).and_then(|n: u32| self.clients.get(&n)).is_some_and(|c| c.conn == conn)),
            _ => true,
        }
    }

    pub(crate) fn call(&mut self, conn: usize, me: &str, to: &str, m: &Message) -> Vec<Reply> {
        let Some(service) = self.names.iter().copied().find(|n| *n == to) else { return Vec::new() };
        let mut out = Vec::new();
        if let Some(result) = self.serve(conn, me, service, m, &mut out) {
            out.insert(0, Reply::Answer { to: conn, serial: m.wants_reply(), service, result });
        }
        out
    }

    /// Answers a call. `None`: later.
    fn serve(&mut self, conn: usize, me: &str, service: &'static str, m: &Message, out: &mut Vec<Reply>) -> Option<Answer> {
        let (path, iface, member) = (m.path.as_deref().unwrap_or("/"), m.interface.as_deref().unwrap_or(""), m.member.as_deref().unwrap_or(""));
        let mut r = Reader::new(&m.body);
        let mut w = Writer::default();
        let bad = || Some(Err((BAD_ARGS, format!("wrong arguments for {member}"))));
        if (iface, member) == (OBJECT_MANAGER, "GetManagedObjects") && path == Self::root(service) {
            w.array(8, |w| for (p, i) in self.objects(service).iter().filter(|x| self.sees(conn, service, &x.0)) {
                w.align(8).str(p);
                write_ifaces(w, i);
            });
            return Some(Ok(("a{oa{sa{sv}}}", w)));
        }
        if iface == PROPERTIES {
            let Some(want) = r.str() else { return bad() };
            let object = self.objects(service).into_iter().find(|x| x.0 == path && self.sees(conn, service, path));
            let Some((_, ifaces)) = object else { return Some(Err((NO_OBJECT, format!("No such object path '{path}'")))) };
            let props: Vec<&(&str, Val)> = ifaces.iter().filter(|i| want.is_empty() || i.0 == want).flat_map(|i| &i.1).collect();
            return Some(match member {
                "Get" => {
                    let Some(name) = r.str() else { return bad() };
                    match props.iter().find(|p| p.0 == name) {
                        Some((_, v)) => {
                            v.variant(&mut w);
                            Ok(("v", w))
                        }
                        None => Err(("org.freedesktop.DBus.Error.UnknownProperty", format!("No such property '{name}'"))),
                    }
                }
                "GetAll" => {
                    dict(&mut w, props.iter().map(|(k, v)| (*k, v)));
                    Ok(("a{sv}", w))
                }
                "Set" => {
                    let (Some(name), Some(sig)) = (r.str(), r.sig()) else { return bad() };
                    return self.set(conn, me, service, m, path, name, sig, r);
                }
                _ => Err((UNKNOWN, format!("no method {member}"))),
            });
        }
        if !iface.is_empty() && !self.objects(service).iter().any(|x| x.0 == path && x.1.iter().any(|i| i.0 == iface)) && !path.starts_with("/org/freedesktop/portal/desktop/") {
            return Some(Err((NO_OBJECT, format!("No such interface '{iface}' on object at path {path}"))));
        }
        match service {
            NM => Some(self.nm_call(path, member, &mut r)),
            GEOCLUE => self.geoclue_call(conn, me, m, path, member, out),
            BLUEZ => self.bluez_call(conn, me, m, path, iface, member),
            UPOWER => Some(match member {
                "EnumerateDevices" => {
                    w.strings([""; 0]);
                    Ok(("ao", w))
                }
                "GetDisplayDevice" => {
                    w.str("/org/freedesktop/UPower/devices/DisplayDevice");
                    Ok(("o", w))
                }
                "GetCriticalAction" => {
                    w.str("PowerOff");
                    Ok(("s", w))
                }
                "Refresh" => Ok(("", w)),
                _ => Err((UNKNOWN, format!("no method {member}"))),
            }),
            _ => self.portal_call(conn, me, m, path, iface, member, out),
        }
    }

    /// `Properties.Set`
    #[allow(clippy::too_many_arguments)]
    fn set(&mut self, conn: usize, me: &str, service: &'static str, m: &Message, path: &str, name: &str, sig: &str, mut r: Reader) -> Option<Answer> {
        let done = || Some(Ok(("", Writer::default())));
        if service == GEOCLUE {
            let c = path.rsplit('/').next().and_then(|n| n.parse().ok()).and_then(|n: u32| self.clients.get_mut(&n));
            if let Some(c) = c {
                match (name, sig) {
                    ("DesktopId", "s") => c.desktop = r.str()?.into(),
                    ("RequestedAccuracyLevel", "u") => c.accuracy = r.u32()?,
                    ("DistanceThreshold", "u") => c.distance = r.u32()?,
                    ("TimeThreshold", "u") => c.time = r.u32()?,
                    _ => return Some(Err(("org.freedesktop.DBus.Error.PropertyReadOnly", format!("{name} cannot be set")))),
                }
                return done();
            }
        }
        if service == BLUEZ {
            match (name, sig) {
                ("Powered", "b") => {
                    let on = r.u32()? != 0;
                    if !self.may.contains(&(conn, Resource::Bluetooth)) {
                        self.ask(conn, Want::Permission(Resource::Bluetooth), Then::Again { conn, me: me.into(), service, call: m.clone() });
                        return None;
                    }
                    self.ask(conn, Want::Bluetooth(BtAsk::Power(on)), Then::Tell { conn, serial: m.wants_reply(), service, bytes: false });
                    return None;
                }
                // Nothing here depends on them.
                ("Alias" | "Trusted" | "Blocked" | "DiscoverableTimeout" | "PairableTimeout", _) => return done(),
                _ => {}
            }
        }
        Some(Err(("org.freedesktop.DBus.Error.PropertyReadOnly", format!("{name} cannot be set"))))
    }

    fn nm_call(&self, path: &str, member: &str, r: &mut Reader) -> Answer {
        let mut w = Writer::default();
        let n = self.world.net.as_ref();
        let device = n.map(|_| "/org/freedesktop/NetworkManager/Devices/1");
        match member {
            "GetDevices" | "GetAllDevices" => {
                w.strings(device);
                Ok(("ao", w))
            }
            "GetDeviceByIpIface" => match (r.str(), n, device) {
                (Some(i), Some(n), Some(d)) if i == n.name => {
                    w.str(d);
                    Ok(("o", w))
                }
                _ => Err(("org.freedesktop.NetworkManager.UnknownDevice", "No device found for the requested iface.".into())),
            },
            "state" => {
                w.u32(if n.is_some() { 70 } else { 20 });
                Ok(("u", w))
            }
            "CheckConnectivity" => {
                w.u32(if n.is_some() { 4 } else { 1 });
                Ok(("u", w))
            }
            "GetPermissions" => {
                w.array(8, |_| {});
                Ok(("a{ss}", w))
            }
            "ListConnections" => {
                w.strings(n.map(|_| "/org/freedesktop/NetworkManager/Settings/1"));
                Ok(("ao", w))
            }
            "GetConnectionByUuid" if n.is_some() => {
                w.str("/org/freedesktop/NetworkManager/Settings/1");
                Ok(("o", w))
            }
            "GetSettings" if path.ends_with("/Settings/1") => {
                write_ifaces(&mut w, &vec![
                    ("connection", vec![("id", s("Wired")), ("uuid", s("10057e57-0000-4000-8000-000000000001")), ("type", s("802-3-ethernet")), ("interface-name", s(n.map_or("", |n| &n.name)))]),
                    ("802-3-ethernet", Vec::new()),
                    ("ipv4", vec![("method", s("auto"))]),
                    ("ipv6", vec![("method", s("ignore"))]),
                ]);
                Ok(("a{sa{sv}}", w))
            }
            "Reload" => Ok(("", w)),
            _ => Err(("org.freedesktop.NetworkManager.PermissionDenied", format!("{member}: LoOS sets up the network itself"))),
        }
    }

    // ---------------------------------------------------------------- where

    fn geoclue_call(&mut self, conn: usize, me: &str, m: &Message, path: &str, member: &str, out: &mut Vec<Reply>) -> Option<Answer> {
        let mut w = Writer::default();
        let number = path.strip_prefix("/org/freedesktop/GeoClue2/Client/").and_then(|n| n.parse::<u32>().ok()).filter(|n| self.clients.get(n).is_some_and(|c| c.conn == conn));
        match (member, number) {
            ("GetClient" | "CreateClient", None) => {
                let old = if member == "GetClient" { self.clients.iter().find(|(_, c)| c.conn == conn).map(|c| *c.0) } else { None };
                let n = old.unwrap_or_else(|| {
                    let n = self.clients.keys().next_back().map_or(1, |n| n + 1);
                    self.clients.insert(n, Client { conn, desktop: String::new(), accuracy: 8, distance: 0, time: 0, active: false, told: 0 });
                    n
                });
                w.str(&format!("/org/freedesktop/GeoClue2/Client/{n}"));
                Some(Ok(("o", w)))
            }
            ("DeleteClient", None) => {
                let n = Reader::new(&m.body).str().and_then(|p| p.rsplit('/').next()?.parse::<u32>().ok());
                self.clients.retain(|k, c| Some(*k) != n || c.conn != conn);
                Some(Ok(("", w)))
            }
            ("AddAgent", None) => Some(Ok(("", w))),
            ("Start", Some(n)) => {
                if !self.may.contains(&(conn, Resource::Location)) {
                    self.ask(conn, Want::Permission(Resource::Location), Then::Again { conn, me: me.into(), service: GEOCLUE, call: m.clone() });
                    return None;
                }
                self.clients.get_mut(&n)?.active = true;
                self.tell_client(n, out);
                self.say_unset(conn, out);
                Some(Ok(("", w)))
            }
            ("Stop", Some(n)) => {
                let c = self.clients.get_mut(&n)?;
                (c.active, c.told) = (false, 0);
                Some(Ok(("", w)))
            }
            _ => Some(Err((UNKNOWN, format!("no method {member} here")))),
        }
    }
    /// Tells a client of GeoClue where the computer is.
    fn tell_client(&mut self, n: u32, out: &mut Vec<Reply>) {
        let there = self.world.place.is_some();
        let Some(c) = self.clients.get_mut(&n).filter(|c| c.active && there) else { return };
        let path = format!("/org/freedesktop/GeoClue2/Client/{n}");
        let old = if c.told == 0 { "/".to_string() } else { format!("{path}/Location/{}", c.told) };
        c.told += 1;
        let mut body = Writer::default();
        body.str(&old).str(&format!("{path}/Location/{}", c.told));
        out.push(Reply::Signal { to: Some(c.conn), service: GEOCLUE, path, interface: "org.freedesktop.GeoClue2.Client", member: "LocationUpdated", signature: "oo", body });
    }
    /// A program may know, but the user never said where they are: they should hear why it has nothing.
    fn say_unset(&mut self, conn: usize, out: &mut Vec<Reply>) {
        if self.world.place.is_none() && self.told_unset.insert(conn) {
            out.push(Reply::Note { app: "Location".into(), title: "No place is set".into(), body: "A program asked where this computer is. Choose a place in Settings, Privacy.".into() });
        }
    }
    fn tell_session(&self, session: &str, out: &mut Vec<Reply>) {
        let (Some(p), Some((conn, accuracy, true))) = (&self.world.place, self.sessions.get(session)) else { return };
        // The portal counts the steps differently: 1 country, 2 city, 3 neighbourhood, 4 street, 5 exact.
        let (lat, lon, far) = coarse(p, match accuracy { 1 => 1, 2 => 4, _ => 8 });
        let mut body = Writer::default();
        body.str(session);
        let v = [("Latitude", Val::D(lat)), ("Longitude", Val::D(lon)), ("Altitude", Val::D(f64::MIN)), ("Accuracy", Val::D(far)), ("Speed", Val::D(-1.0)), ("Heading", Val::D(-1.0)), ("Description", s(&p.name)), ("Timestamp", Val::Tt(p.since, 0))];
        dict(&mut body, v.iter().map(|(k, v)| (*k, v)));
        out.push(Reply::Signal { to: Some(*conn), service: PORTAL, path: PORTAL_PATH.into(), interface: "org.freedesktop.portal.Location", member: "LocationUpdated", signature: "oa{sv}", body });
    }

    // ---------------------------------------------------------------- the portal

    #[allow(clippy::too_many_arguments)]
    fn portal_call(&mut self, conn: usize, me: &str, m: &Message, path: &str, iface: &str, member: &str, out: &mut Vec<Reply>) -> Option<Answer> {
        const SPACE: &str = "org.freedesktop.appearance";
        let mut r = Reader::new(&m.body);
        let mut w = Writer::default();
        let bad = || Some(Err((BAD_ARGS, format!("wrong arguments for {member}"))));
        let up = self.world.net.is_some();
        let handle = |what: &str, options: &BTreeMap<String, Val>, key: &str, serial: u32| {
            let token = match options.get(key) {
                Some(Val::S(t)) if !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => t.clone(),
                _ => format!("t{serial}"),
            };
            format!("{PORTAL_PATH}/{what}/{}/{token}", me.trim_start_matches(':').replace('.', "_"))
        };
        match (iface.strip_prefix("org.freedesktop.portal.").unwrap_or(iface), member) {
            ("NetworkMonitor", "GetAvailable" | "CanReach") => {
                w.u32(up.into());
                Some(Ok(("b", w)))
            }
            ("NetworkMonitor", "GetMetered") => {
                w.u32(0);
                Some(Ok(("b", w)))
            }
            ("NetworkMonitor", "GetConnectivity") => {
                w.u32(if up { 4 } else { 1 });
                Some(Ok(("u", w)))
            }
            ("NetworkMonitor", "GetStatus") => {
                dict(&mut w, [("available", &Val::B(up)), ("metered", &Val::B(false)), ("connectivity", &Val::U(if up { 4 } else { 1 }))].into_iter());
                Some(Ok(("a{sv}", w)))
            }
            ("ProxyResolver", "Lookup") => {
                w.strings(["direct://"]);
                Some(Ok(("as", w)))
            }
            ("Location", "CreateSession") => {
                let Some(options) = options(&mut r) else { return bad() };
                let session = handle("session", &options, "session_handle_token", m.wants_reply());
                let accuracy = if let Some(Val::U(a)) = options.get("accuracy") { *a } else { 5 };
                self.sessions.insert(session.clone(), (conn, accuracy, false));
                w.str(&session);
                Some(Ok(("o", w)))
            }
            ("Location", "Start") => {
                let (Some(session), Some(_), Some(options)) = (r.str(), r.str(), options(&mut r)) else { return bad() };
                if self.sessions.get(session).is_none_or(|x| x.0 != conn) {
                    return Some(Err((DENIED, "Invalid session".into())));
                }
                let request = handle("request", &options, "handle_token", m.wants_reply());
                w.str(&request);
                if self.may.contains(&(conn, Resource::Location)) {
                    self.begin_session(conn, request, session.to_string(), true, out);
                } else {
                    self.ask(conn, Want::Permission(Resource::Location), Then::Session { conn, path: request, session: session.into() });
                }
                Some(Ok(("o", w)))
            }
            ("OpenURI", "OpenURI") => {
                let (Some(_), Some(uri), Some(options)) = (r.str(), r.str(), options(&mut r)) else { return bad() };
                let request = handle("request", &options, "handle_token", m.wants_reply());
                w.str(&request);
                if ["http://", "https://"].iter().any(|p| uri.len() > p.len() && uri.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p))) && !uri.contains(char::is_control) && uri.len() < 8192 {
                    self.ask(conn, Want::Open(uri.into()), Then::Request { conn, path: request });
                } else {
                    out.push(response(conn, request, 2));
                }
                Some(Ok(("o", w)))
            }
            ("Inhibit", "Inhibit") => {
                let (Some(_), Some(_), Some(options)) = (r.str(), r.u32(), options(&mut r)) else { return bad() };
                // LoOS does not fall asleep by itself, so there is nothing to keep it from.
                let request = handle("request", &options, "handle_token", m.wants_reply());
                w.str(&request);
                out.push(response(conn, request, 0));
                Some(Ok(("o", w)))
            }
            ("Notification", "AddNotification") => {
                let (Some(id), Some(n)) = (r.str(), options(&mut r)) else { return bad() };
                let text = |k: &str| if let Some(Val::S(t)) = n.get(k) { t.clone() } else { String::new() };
                out.push(Reply::Note { app: id.into(), title: text("title"), body: text("body") });
                Some(Ok(("", w)))
            }
            ("Notification", "RemoveNotification") => Some(Ok(("", w))),
            ("Request", "Close") => Some(Ok(("", w))),
            ("Session", "Close") => {
                if self.sessions.get(path).is_some_and(|x| x.0 == conn) {
                    self.sessions.remove(path);
                }
                Some(Ok(("", w)))
            }
            ("Settings", "Read" | "ReadOne") => {
                if (r.str(), r.str()) != (Some(SPACE), Some("color-scheme")) {
                    return Some(Err(("org.freedesktop.portal.Error.NotFound", "Requested setting not found".into())));
                }
                if member == "Read" {
                    w.sig("v");
                }
                w.sig("u").u32(if self.dark { 1 } else { 2 });
                Some(Ok(("v", w)))
            }
            ("Settings", "ReadAll") => {
                write_ifaces(&mut w, &vec![(SPACE, vec![("color-scheme", Val::U(if self.dark { 1 } else { 2 }))])]);
                Some(Ok(("a{sa{sv}}", w)))
            }
            _ => Some(Err(("org.freedesktop.DBus.Error.UnknownInterface", format!("no interface {iface} here")))),
        }
    }
    fn begin_session(&mut self, conn: usize, request: String, session: String, allowed: bool, out: &mut Vec<Reply>) {
        out.push(response(conn, request, if allowed { 0 } else { 1 }));
        if !allowed {
            return;
        }
        if let Some(x) = self.sessions.get_mut(&session) {
            x.2 = true;
        }
        self.tell_session(&session, out);
        self.say_unset(conn, out);
    }

    // ---------------------------------------------------------------- Bluetooth

    fn bluez_call(&mut self, conn: usize, me: &str, m: &Message, path: &str, iface: &str, member: &str) -> Option<Answer> {
        const FAILED: &str = "org.bluez.Error.Failed";
        let mut r = Reader::new(&m.body);
        let done = || Some(Ok(("", Writer::default())));
        match (iface, member) {
            // Agents help with pairing, which there is not.
            ("org.bluez.AgentManager1", _) | ("org.bluez.Adapter1", "SetDiscoveryFilter") | ("org.bluez.Device1", "CancelPairing") => return done(),
            ("org.bluez.Adapter1", "GetDiscoveryFilters") => {
                let mut w = Writer::default();
                w.strings(["UUIDs", "RSSI", "Transport"]);
                return Some(Ok(("as", w)));
            }
            ("org.bluez.Device1", "Pair") => return Some(Err(("org.bluez.Error.NotSupported", "LoOS cannot pair with devices yet".into()))),
            _ => {}
        }
        // Everything else tells about or uses what is around.
        if !self.may.contains(&(conn, Resource::Bluetooth)) {
            self.ask(conn, Want::Permission(Resource::Bluetooth), Then::Again { conn, me: me.into(), service: BLUEZ, call: m.clone() });
            return None;
        }
        if self.world.bt.adapter.as_ref().is_none_or(|a| !a.powered) {
            return Some(Err(("org.bluez.Error.NotReady", "Resource Not Ready".into())));
        }
        let addr = path.strip_prefix("/org/bluez/hci0/").and_then(path_address);
        let handle = |p: &str, what: &str| path.rsplit('/').next().and_then(|l| l.strip_prefix(what)).filter(|_| path.contains(p)).and_then(|h| u16::from_str_radix(h, 16).ok());
        let value = |a: Addr, h: u16| self.world.bt.devices.iter().find(|d| d.addr == a).into_iter().flat_map(|d| &d.services).flat_map(|v| &v.chars).find(|c| c.handle == h).map(|c| c.value);
        let mut bytes = false;
        let want = match (iface, member, addr) {
            ("org.bluez.Adapter1", "StartDiscovery", _) => {
                if !self.looking.insert(conn) {
                    return Some(Err(("org.bluez.Error.InProgress", "Operation already in progress".into())));
                }
                if self.looking.len() > 1 {
                    return done();
                }
                BtAsk::Discover(true)
            }
            ("org.bluez.Adapter1", "StopDiscovery", _) => {
                if !self.looking.remove(&conn) {
                    return Some(Err((FAILED, "No discovery started".into())));
                }
                if !self.looking.is_empty() {
                    return done();
                }
                BtAsk::Discover(false)
            }
            ("org.bluez.Adapter1", "RemoveDevice", _) => match r.str().and_then(|p| p.strip_prefix("/org/bluez/hci0/")).and_then(path_address) {
                Some(a) => BtAsk::Remove(a),
                None => return Some(Err(("org.bluez.Error.DoesNotExist", "Does Not Exist".into()))),
            },
            ("org.bluez.Device1", "Connect", Some(a)) => BtAsk::Connect(a),
            ("org.bluez.Device1", "Disconnect", Some(a)) => BtAsk::Disconnect(a),
            ("org.bluez.GattCharacteristic1" | "org.bluez.GattDescriptor1", _, Some(a)) => {
                let at = handle("/char", "char").and_then(|h| value(a, h)).or_else(|| handle("/desc", "desc"));
                let Some(at) = at else { return Some(Err((NO_OBJECT, "no such value".into()))) };
                match member {
                    "ReadValue" => {
                        bytes = true;
                        BtAsk::Read(a, at)
                    }
                    "WriteValue" => {
                        let Some(len) = r.u32().filter(|n| *n <= 512) else { return Some(Err(("org.bluez.Error.InvalidValueLength", "Invalid Length".into()))) };
                        let data = r.take(len as usize)?.to_vec();
                        let options = options(&mut r).unwrap_or_default();
                        BtAsk::Write(a, at, data, options.get("type") != Some(&s("command")))
                    }
                    "StartNotify" | "StopNotify" => {
                        let on = member == "StartNotify";
                        let key = (a, at, conn);
                        let others = self.listening.iter().any(|l| (l.0, l.1) == (a, at) && l.2 != conn);
                        if on { self.listening.insert(key); } else { self.listening.remove(&key); }
                        if others {
                            return done();
                        }
                        BtAsk::Notify(a, at, on)
                    }
                    _ => return Some(Err((UNKNOWN, format!("no method {member}")))),
                }
            }
            _ => return Some(Err((UNKNOWN, format!("no method {member}")))),
        };
        self.ask(conn, Want::Bluetooth(want), Then::Tell { conn, serial: m.wants_reply(), service: BLUEZ, bytes });
        None
    }
    /// A device sent a value that somebody listens to.
    pub(crate) fn value(&self, addr: Addr, at: u16, data: &[u8]) -> Vec<Reply> {
        let Some((service, c)) = self.world.bt.devices.iter().find(|d| d.addr == addr).and_then(|d| d.services.iter().find_map(|v| Some((v, v.chars.iter().find(|c| c.value == at)?)))) else { return Vec::new() };
        let path = format!("{}/service{:04x}/char{:04x}", device_path(&addr), service.handles.0, c.handle);
        let to: BTreeSet<usize> = self.listening.iter().filter(|l| (l.0, l.1) == (addr, at)).map(|l| l.2).collect();
        to.into_iter().map(|conn| changed(Some(conn), BLUEZ, path.clone(), "org.bluez.GattCharacteristic1", &[("Value", Val::Ay(data.to_vec()))])).collect()
    }

    // ---------------------------------------------------------------- what comes from outside

    /// The answer to a question of [`Self::take_asks`].
    pub(crate) fn asked(&mut self, token: u32, answer: Result<Vec<u8>, String>) -> Vec<Reply> {
        let mut out = Vec::new();
        match self.then.remove(&token) {
            None => {}
            Some(Then::Again { conn, me, service, call }) => {
                let what = if service == GEOCLUE { Resource::Location } else { Resource::Bluetooth };
                if answer.is_err() {
                    out.push(Reply::Answer { to: conn, serial: call.wants_reply(), service, result: Err((DENIED, "The user does not allow it".into())) });
                    return out;
                }
                self.may.insert((conn, what));
                if what == Resource::Bluetooth {
                    // What it could not see until now.
                    for (path, i) in self.objects(BLUEZ).into_iter().filter(|x| x.0.starts_with("/org/bluez/hci0/")) {
                        out.push(added(Some(conn), BLUEZ, &path, &i));
                    }
                }
                out.extend(self.call(conn, &me, service, &call));
            }
            Some(Then::Tell { conn, serial, service, bytes }) => out.push(Reply::Answer {
                to: conn,
                serial,
                service,
                result: match answer {
                    Ok(b) if bytes => {
                        let mut w = Writer::default();
                        Val::Ay(b).write(&mut w);
                        Ok(("ay", w))
                    }
                    Ok(_) => Ok(("", Writer::default())),
                    Err(why) => Err(("org.bluez.Error.Failed", why)),
                },
            }),
            Some(Then::Request { conn, path }) => out.push(response(conn, path, if answer.is_ok() { 0 } else { 2 })),
            Some(Then::Session { conn, path, session }) => {
                if answer.is_ok() {
                    self.may.insert((conn, Resource::Location));
                }
                self.begin_session(conn, path, session, answer.is_ok(), &mut out);
            }
        }
        out
    }

    /// Connection `id` is closed.
    pub(crate) fn gone(&mut self, id: usize) {
        self.may.retain(|m| m.0 != id);
        self.clients.retain(|_, c| c.conn != id);
        self.sessions.retain(|_, x| x.0 != id);
        self.told_unset.remove(&id);
        self.asks.retain(|a| a.conn != id);
        self.then.retain(|_, t| !matches!(t, Then::Again { conn, .. } | Then::Tell { conn, .. } | Then::Request { conn, .. } | Then::Session { conn, .. } if *conn == id));
        // Nobody is left who would stop it.
        if self.looking.remove(&id) && self.looking.is_empty() {
            self.ask(id, Want::Bluetooth(BtAsk::Discover(false)), Then::Tell { conn: id, serial: 0, service: BLUEZ, bytes: false });
        }
        let mine: Vec<(Addr, u16)> = self.listening.iter().filter(|l| l.2 == id).map(|l| (l.0, l.1)).collect();
        self.listening.retain(|l| l.2 != id);
        for (a, at) in mine {
            if !self.listening.iter().any(|l| (l.0, l.1) == (a, at)) {
                self.ask(id, Want::Bluetooth(BtAsk::Notify(a, at, false)), Then::Tell { conn: id, serial: 0, service: BLUEZ, bytes: false });
            }
        }
    }

    pub(crate) fn set_world(&mut self, world: &World) -> Vec<Reply> {
        if *world == self.world {
            return Vec::new();
        }
        let before: Vec<Vec<(String, Ifaces)>> = self.names.iter().map(|n| self.objects(n)).collect();
        let old = core::mem::replace(&mut self.world, world.clone());
        let mut out = Vec::new();
        for (service, before) in self.names.iter().copied().zip(before) {
            if service == GEOCLUE {
                continue; // its clients are told below, each what it may know
            }
            let (was, is): (BTreeMap<String, Ifaces>, BTreeMap<String, Ifaces>) = (before.into_iter().collect(), self.objects(service).into_iter().collect());
            // Devices around are only for those who may know of them.
            let to = |path: &str| -> Vec<Option<usize>> {
                if service == BLUEZ && path.starts_with("/org/bluez/hci0/") { self.may.iter().filter(|m| m.1 == Resource::Bluetooth).map(|m| Some(m.0)).collect() } else { vec![None] }
            };
            for (path, ifaces) in was.iter().filter(|x| !is.contains_key(x.0)) {
                for to in to(path) {
                    let mut body = Writer::default();
                    body.str(path).strings(ifaces.iter().map(|i| i.0));
                    out.push(Reply::Signal { to, service, path: Self::root(service).into(), interface: OBJECT_MANAGER, member: "InterfacesRemoved", signature: "oas", body });
                }
            }
            for (path, ifaces) in &is {
                match was.get(path) {
                    None => out.extend(to(path).into_iter().map(|to| added(to, service, path, ifaces))),
                    Some(old) => {
                        for (name, props) in ifaces {
                            let had = old.iter().find(|i| i.0 == *name).map_or(&[][..], |i| &i.1);
                            let new: Props = props.iter().filter(|p| !had.contains(p)).cloned().collect();
                            if !new.is_empty() {
                                out.extend(to(path).into_iter().map(|to| changed(to, service, path.clone(), name, &new)));
                            }
                        }
                    }
                }
            }
        }
        let has = |n: &str| self.names.contains(&n);
        if old.net.is_some() != self.world.net.is_some() {
            if has(PORTAL) {
                out.push(Reply::Signal { to: None, service: PORTAL, path: PORTAL_PATH.into(), interface: "org.freedesktop.portal.NetworkMonitor", member: "changed", signature: "", body: Writer::default() });
            }
            if has(NM) {
                let mut body = Writer::default();
                body.u32(if self.world.net.is_some() { 70 } else { 20 });
                out.push(Reply::Signal { to: None, service: NM, path: NM_ROOT.into(), interface: NM, member: "StateChanged", signature: "u", body });
            }
        }
        if old.place != self.world.place {
            self.told_unset.clear();
            for n in self.clients.keys().copied().collect::<Vec<_>>() {
                self.tell_client(n, &mut out);
            }
            for x in self.sessions.keys().cloned().collect::<Vec<_>>() {
                self.tell_session(&x, &mut out);
            }
        }
        out
    }
}

/// How exactly a program is told: no more than it asked for (GeoClue's steps: 1 country, 4 city, 5 neighbourhood, 6 street,
/// 8 exact). Degrees north and east, metres.
fn coarse(p: &Place, level: u32) -> (f64, f64, f64) {
    let (step, least) = match level {
        0..=1 => (1_000_000, 100_000),
        2..=4 => (100_000, 10_000),
        _ => (1, 0),
    };
    let round = |v: i32| f64::from((v + v.signum() * step / 2) / step * step) / 1_000_000.0;
    (round(p.lat), round(p.lon), f64::from(p.accuracy.max(least)))
}

/// `Request.Response`: 0 done, 1 the user said no, 2 it did not work.
fn response(conn: usize, path: String, code: u32) -> Reply {
    let mut body = Writer::default();
    body.u32(code).array(8, |_| {});
    Reply::Signal { to: Some(conn), service: PORTAL, path, interface: "org.freedesktop.portal.Request", member: "Response", signature: "ua{sv}", body }
}
fn added(to: Option<usize>, service: &'static str, path: &str, ifaces: &Ifaces) -> Reply {
    let mut body = Writer::default();
    body.str(path);
    write_ifaces(&mut body, ifaces);
    Reply::Signal { to, service, path: Apis::root(service).into(), interface: OBJECT_MANAGER, member: "InterfacesAdded", signature: "oa{sa{sv}}", body }
}
fn changed(to: Option<usize>, service: &'static str, path: String, iface: &str, props: &[(&'static str, Val)]) -> Reply {
    let mut body = Writer::default();
    body.str(iface);
    dict(&mut body, props.iter().map(|(k, v)| (*k, v)));
    body.strings([""; 0]);
    Reply::Signal { to, service, path, interface: PROPERTIES, member: "PropertiesChanged", signature: "sa{sv}as", body }
}

/// The options of a portal call (`a{sv}`), those of the kinds that matter here.
fn options(r: &mut Reader) -> Option<BTreeMap<String, Val>> {
    let len = r.u32()? as usize;
    r.align(8);
    let end = r.at() + len;
    let mut out = BTreeMap::new();
    while r.at() < end {
        r.align(8);
        let key = r.str()?.to_string();
        let sig = r.sig()?;
        match sig {
            "s" => drop(out.insert(key, Val::S(r.str()?.into()))),
            "b" => drop(out.insert(key, Val::B(r.u32()? != 0))),
            "u" => drop(out.insert(key, Val::U(r.u32()?))),
            _ => drop(r.skip(sig.as_bytes(), 0)?),
        }
    }
    Some(out)
}

fn device_path(a: &Addr) -> String {
    format!("{ADAPTER}/dev_{}", address(a).replace(':', "_"))
}
/// The address in `dev_AA_BB_CC_DD_EE_FF/...`.
fn path_address(p: &str) -> Option<Addr> {
    let mut a = [0; 6];
    let mut parts = p.split('/').next()?.strip_prefix("dev_")?.split('_');
    for b in &mut a {
        *b = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    parts.next().is_none().then_some(a)
}
/// The usual picture for a device.
fn icon(d: &Device) -> Option<&'static str> {
    match (d.class >> 8 & 0x1f, d.appearance >> 6) {
        (1, _) | (_, 2) => Some("computer"),
        (2, _) | (_, 1) => Some("phone"),
        (4, _) | (_, 0x25) => Some("audio-headphones"),
        (_, 0x0f) => match d.appearance {
            0x3c1 => Some("input-keyboard"),
            0x3c2 => Some("input-mouse"),
            0x3c3 | 0x3c4 => Some("input-gaming"),
            _ => None,
        },
        (5, _) => match d.class >> 6 & 3 {
            1 => Some("input-keyboard"),
            2 => Some("input-mouse"),
            _ => None,
        },
        (6, _) => Some("printer"),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
