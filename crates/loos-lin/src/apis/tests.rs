use super::*;
use loos_bluetooth::{uuid16, Adapter, Char, Service};

const OM: &str = OBJECT_MANAGER;

fn world() -> World {
    World {
        net: Some(Net { name: "eth0".into(), driver: "virtio".into(), mac: [2, 0, 0, 0, 0, 1], ip: [10, 0, 2, 15], prefix: 24, gateway: [10, 0, 2, 2], dns: [10, 0, 2, 3] }),
        place: Some(Place { lat: 47_376_887, lon: -8_541_694, accuracy: 3000, name: "Zürich".into(), since: 1_700_000_000 }),
        battery: None,
        bt: View {
            adapter: Some(Adapter { addr: [1, 2, 3, 4, 5, 6], powered: true, discovering: false }),
            devices: vec![Device {
                addr: [0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff],
                le: true,
                name: Some("Pulse".into()),
                connected: true,
                resolved: true,
                services: vec![Service { handles: (1, 5), uuid: uuid16(0x180d), chars: vec![Char { handle: 2, value: 3, props: 0x12, uuid: uuid16(0x2a37), descs: vec![(4, uuid16(0x2902))], notifying: false }] }],
                ..Device::default()
            }],
        },
    }
}
const DEV: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF";
const CHAR: &str = "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF/service0001/char0002";

struct T(Apis, u32);
impl T {
    fn new(session: bool) -> Self {
        let mut a = Apis::new(session);
        a.set_world(&world());
        T(a, 0)
    }
    fn call(&mut self, conn: usize, to: &str, path: &str, iface: &str, member: &str, sig: &str, fill: impl FnOnce(&mut Writer)) -> Vec<Reply> {
        let mut w = Writer::default();
        fill(&mut w);
        self.1 += 1;
        self.0.call(conn, &format!(":1.{conn}"), to, &Message::a_call(self.1, path, iface, member, sig, w))
    }
    /// The body of the answer, or the error.
    fn get(&mut self, conn: usize, to: &str, path: &str, iface: &str, member: &str, sig: &str, fill: impl FnOnce(&mut Writer)) -> Result<Vec<u8>, &'static str> {
        answer(self.call(conn, to, path, iface, member, sig, fill))
    }
    fn property(&mut self, conn: usize, to: &str, path: &str, iface: &str, name: &str) -> Result<Vec<u8>, &'static str> {
        self.get(conn, to, path, PROPERTIES, "Get", "ss", |w| drop(w.str(iface).str(name)))
    }
    fn permit(&mut self, yes: bool) -> Vec<Reply> {
        let a = self.0.take_asks();
        assert!(matches!(a[..], [Ask { want: Want::Permission(_), .. }]), "{a:?}");
        self.0.asked(a[0].token, if yes { Ok(Vec::new()) } else { Err(String::new()) })
    }
}
fn answer(r: Vec<Reply>) -> Result<Vec<u8>, &'static str> {
    r.into_iter().find_map(|r| if let Reply::Answer { result, .. } = r { Some(result.map(|a| a.1 .0).map_err(|e| e.0)) } else { None }).expect("an answer")
}
fn signals(r: &[Reply]) -> Vec<(Option<usize>, &str, &str)> {
    r.iter().filter_map(|r| if let Reply::Signal { to, path, member, .. } = r { Some((*to, path.as_str(), *member)) } else { None }).collect()
}
fn has(b: &[u8], text: &str) -> bool {
    b.windows(text.len()).any(|w| w == text.as_bytes())
}
/// The two numbers after `Latitude` and `Longitude`.
fn position(b: &[u8]) -> (f64, f64) {
    let after = |k: &str| {
        let at = b.windows(k.len()).position(|w| w == k.as_bytes()).unwrap() + k.len();
        f64::from_le_bytes(b[(at + 4).next_multiple_of(8)..][..8].try_into().unwrap())
    };
    (after("Latitude"), after("Longitude"))
}

#[test]
fn the_network_is_there_or_not() {
    let mut t = T::new(false);
    let all = t.get(1, NM, "/org/freedesktop", OM, "GetManagedObjects", "", |_| {}).unwrap();
    assert!(["10.0.2.15", "10.0.2.2", "10.0.2.0", "02:00:00:00:00:01", "eth0"].iter().all(|x| has(&all, x)));
    assert_eq!(t.property(1, NM, NM_ROOT, NM, "State").unwrap(), [1, b'u', 0, 0, 70, 0, 0, 0]);
    assert_eq!(t.property(1, NM, NM_ROOT, NM, "Nonsense"), Err("org.freedesktop.DBus.Error.UnknownProperty"));
    assert_eq!(t.property(1, NM, "/nowhere", NM, "State"), Err(NO_OBJECT));
    assert!(t.get(1, NM, NM_ROOT, NM, "Enable", "b", |w| drop(w.u32(0))).is_err(), "programs do not switch it off");
    let r = t.0.set_world(&World { net: None, ..world() });
    let s = signals(&r);
    assert!(s.contains(&(None, NM_ROOT, "StateChanged")) && s.contains(&(None, NM_ROOT, "PropertiesChanged")) && s.iter().filter(|s| s.2 == "InterfacesRemoved").count() == 4, "{s:?}");
    assert_eq!(t.get(1, NM, NM_ROOT, NM, "state", "", |_| {}).unwrap(), 20u32.to_le_bytes());
    assert!(t.0.set_world(&World { net: None, ..world() }).is_empty(), "nothing new");

    let mut p = T::new(true);
    let up = |p: &mut T| p.get(1, PORTAL, PORTAL_PATH, "org.freedesktop.portal.NetworkMonitor", "GetConnectivity", "", |_| {}).unwrap()[0];
    assert_eq!(up(&mut p), 4);
    assert_eq!(signals(&p.0.set_world(&World::default())), [(None, PORTAL_PATH, "changed")]);
    assert_eq!(up(&mut p), 1);
}

#[test]
fn where_the_computer_is_only_with_permission() {
    let mut t = T::new(true);
    let begin = |t: &mut T, conn: usize, accuracy: u32| {
        let r = t.get(conn, PORTAL, PORTAL_PATH, "org.freedesktop.portal.Location", "CreateSession", "a{sv}", |w| drop(w.array(8, |w| {
            w.align(8).str("session_handle_token").sig("s").str("abc");
            w.align(8).str("accuracy").sig("u").u32(accuracy);
        }))).unwrap();
        let session = Reader::new(&r).str().unwrap().to_string();
        assert_eq!(session, format!("{PORTAL_PATH}/session/1_{conn}/abc"));
        let r = t.call(conn, PORTAL, PORTAL_PATH, "org.freedesktop.portal.Location", "Start", "osa{sv}", |w| drop(w.str(&session).str("").array(8, |w| drop(w.align(8).str("handle_token").sig("s").str("go")))));
        (session, r)
    };
    let (_, r) = begin(&mut t, 1, 5);
    assert_eq!(signals(&r), [], "first the user is asked");
    let r = t.permit(true);
    assert_eq!(signals(&r), [(Some(1), "/org/freedesktop/portal/desktop/request/1_1/go", "Response"), (Some(1), PORTAL_PATH, "LocationUpdated")]);
    let Reply::Signal { body, .. } = &r[1] else { panic!() };
    assert_eq!(position(&body.0), (47.376887, -8.541694));
    // Another asks for the city only, and gets no more.
    begin(&mut t, 2, 2);
    let r = t.permit(true);
    let Reply::Signal { body, .. } = &r[1] else { panic!() };
    assert_eq!(position(&body.0), (47.4, -8.5));
    // A third may not.
    let (session, _) = begin(&mut t, 3, 5);
    let r = t.permit(false);
    let Reply::Signal { body, .. } = &r[0] else { panic!() };
    assert_eq!((r.len(), body.0[0]), (1, 1));
    // Somebody else's session is not theirs.
    assert_eq!(t.get(1, PORTAL, PORTAL_PATH, "org.freedesktop.portal.Location", "Start", "osa{sv}", |w| drop(w.str(&session).str("").array(8, |_| {}))), Err(DENIED));
    // The place changes: only those who may hear of it.
    let mut w = world();
    w.place.as_mut().unwrap().lat = 0;
    assert_eq!(signals(&t.0.set_world(&w)).iter().map(|s| s.0).collect::<Vec<_>>(), [Some(1), Some(2)]);
    t.0.gone(1);
    assert_eq!(signals(&t.0.set_world(&world())).len(), 1);
}

#[test]
fn geoclue_asks_too_and_says_when_nothing_is_set() {
    let mut t = T::new(false);
    let manager = "/org/freedesktop/GeoClue2/Manager";
    let r = t.get(1, GEOCLUE, manager, "org.freedesktop.GeoClue2.Manager", "GetClient", "", |_| {}).unwrap();
    let path = Reader::new(&r).str().unwrap().to_string();
    let client = "org.freedesktop.GeoClue2.Client";
    assert_eq!(t.property(2, GEOCLUE, &path, client, "Active"), Err(NO_OBJECT), "another program's");
    t.get(1, GEOCLUE, &path, PROPERTIES, "Set", "ssv", |w| drop(w.str(client).str("DesktopId").sig("s").str("maps"))).unwrap();
    assert!(t.call(1, GEOCLUE, &path, client, "Start", "", |_| {}).is_empty());
    let r = t.permit(true);
    assert_eq!(signals(&r), [(Some(1), path.as_str(), "LocationUpdated")]);
    answer(r).unwrap();
    let at = format!("{path}/Location/1");
    assert!(has(&t.get(1, GEOCLUE, &at, PROPERTIES, "GetAll", "s", |w| drop(w.str(""))).unwrap(), "Zürich"));
    assert_eq!(t.get(2, GEOCLUE, &at, PROPERTIES, "GetAll", "s", |w| drop(w.str(""))), Err(NO_OBJECT));
    // Nobody said where: the program gets nothing, and the user hears why, once.
    t.0.set_world(&World { place: None, ..world() });
    for n in [1, 0] {
        t.get(1, GEOCLUE, &path, client, "Stop", "", |_| {}).unwrap();
        let r = t.call(1, GEOCLUE, &path, client, "Start", "", |_| {});
        assert_eq!((signals(&r).len(), r.iter().filter(|r| matches!(r, Reply::Note { .. })).count()), (0, n));
    }
}

#[test]
fn bluetooth_devices_are_nobodys_business_at_first() {
    let mut t = T::new(false);
    let seen = |t: &mut T, conn| t.get(conn, BLUEZ, "/", OM, "GetManagedObjects", "", |_| {}).unwrap();
    let all = seen(&mut t, 1);
    assert!(has(&all, "01:02:03:04:05:06") && !has(&all, "Pulse"), "the adapter, but no device");
    assert_eq!(t.property(1, BLUEZ, DEV, "org.bluez.Device1", "Name"), Err(NO_OBJECT));
    assert!(!t.0.introspect(BLUEZ, ADAPTER, true).contains("dev_"));
    assert!(t.call(1, BLUEZ, ADAPTER, "org.bluez.Adapter1", "StartDiscovery", "", |_| {}).is_empty());
    let r = t.permit(true);
    assert!(signals(&r).contains(&(Some(1), "/", "InterfacesAdded")));
    let a = t.0.take_asks();
    assert_eq!(a[0].want, Want::Bluetooth(BtAsk::Discover(true)));
    answer(t.0.asked(a[0].token, Ok(Vec::new()))).unwrap();
    assert!(has(&seen(&mut t, 1), "Pulse") && !has(&seen(&mut t, 2), "Pulse"));
    // It reads a value, and listens to one.
    let mut run = |t: &mut T, path: &str, iface: &str, member: &str, sig: &str, fill: &dyn Fn(&mut Writer), want: BtAsk, got: Result<Vec<u8>, String>| {
        assert!(t.call(1, BLUEZ, path, iface, member, sig, |w| fill(w)).is_empty());
        let a = t.0.take_asks();
        assert_eq!(a[0].want, Want::Bluetooth(want));
        answer(t.0.asked(a[0].token, got))
    };
    let d = world().bt.devices[0].addr;
    let gatt = "org.bluez.GattCharacteristic1";
    let none = |w: &mut Writer| drop(w.array(8, |_| {}));
    assert_eq!(run(&mut t, CHAR, gatt, "ReadValue", "a{sv}", &none, BtAsk::Read(d, 3), Ok(vec![7, 8])).unwrap(), [2, 0, 0, 0, 7, 8]);
    assert_eq!(run(&mut t, CHAR, gatt, "ReadValue", "a{sv}", &none, BtAsk::Read(d, 3), Err("no".into())), Err("org.bluez.Error.Failed"));
    let write = |w: &mut Writer| drop(w.array(1, |w| w.0.extend([1, 2, 3])).array(8, |w| drop(w.align(8).str("type").sig("s").str("command"))));
    run(&mut t, CHAR, gatt, "WriteValue", "aya{sv}", &write, BtAsk::Write(d, 3, vec![1, 2, 3], false), Ok(Vec::new())).unwrap();
    run(&mut t, CHAR, gatt, "StartNotify", "", &|_| {}, BtAsk::Notify(d, 3, true), Ok(Vec::new())).unwrap();
    assert_eq!(signals(&t.0.value(d, 3, &[0, 72])), [(Some(1), CHAR, "PropertiesChanged")]);
    assert_eq!(t.get(1, BLUEZ, DEV, "org.bluez.Device1", "Pair", "", |_| {}), Err("org.bluez.Error.NotSupported"));
    // The program ends: nobody looks or listens any more.
    t.0.gone(1);
    let left: Vec<Want> = t.0.take_asks().into_iter().map(|a| a.want).collect();
    assert_eq!(left, [Want::Bluetooth(BtAsk::Discover(false)), Want::Bluetooth(BtAsk::Notify(d, 3, false))]);
    assert!(t.0.value(d, 3, &[0, 72]).is_empty());
    // One that may not hears nothing of devices that come and go.
    t.call(2, BLUEZ, ADAPTER, "org.bluez.Adapter1", "StartDiscovery", "", |_| {});
    assert_eq!(answer(t.permit(false)), Err(DENIED));
    let mut w = world();
    w.bt.devices.clear();
    assert!(signals(&t.0.set_world(&w)).is_empty());
}

#[test]
fn links_open_and_nothing_else_does() {
    let mut t = T::new(true);
    let mut open = |uri: &str| {
        let r = t.call(1, PORTAL, PORTAL_PATH, "org.freedesktop.portal.OpenURI", "OpenURI", "ssa{sv}", |w| drop(w.str("").str(uri).array(8, |_| {})));
        let refused = signals(&r).iter().any(|s| s.2 == "Response");
        (t.0.take_asks().into_iter().map(|a| a.want).next(), refused)
    };
    assert_eq!(open("https://example.com/a?b"), (Some(Want::Open("https://example.com/a?b".into())), false));
    for bad in ["file:///etc/passwd", "javascript:alert(1)", "https://", "https://a\nb", "/usr/bin/sh", ""] {
        assert_eq!(open(bad), (None, true), "{bad:?}");
    }
}

#[test]
fn describes_itself() {
    let mut t = T::new(false);
    let x = t.0.introspect(NM, NM_ROOT, true);
    assert!(x.contains("<method name=\"GetDeviceByIpIface\"><arg type=\"s\" direction=\"in\"/><arg type=\"o\" direction=\"out\"/></method>") && x.contains("<property name=\"State\" type=\"u\" access=\"read\"/>") && x.contains("<node name=\"Devices\"/>"), "{x}");
    let x = t.0.introspect(BLUEZ, ADAPTER, true);
    assert!(x.contains("<method name=\"SetDiscoveryFilter\"><arg type=\"a{sv}\" direction=\"in\"/></method>"));
    assert!(T::new(true).0.introspect(PORTAL, PORTAL_PATH, true).contains("NetworkMonitor"));
}
