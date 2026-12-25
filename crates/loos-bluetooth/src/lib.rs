//! Bluetooth, the part above the radio: finds devices, connects to Low Energy ones, and reads, writes and listens to their
//! values (GATT). [`host::Host`] is given what the adapter says and says what the adapter is to get; it knows nothing of USB
//! or programs. Written from the Bluetooth Core Specification 5.4.
//!
//! Not there: pairing, and with it everything that needs an encrypted link (keyboards, headphones), and connections to
//! Classic devices, which are only found.
#![no_std]
extern crate alloc;

pub mod host;
pub use host::{Host, Packet};

use alloc::string::String;
use alloc::vec::Vec;

/// The command that makes an adapter forget everything, as it goes out.
pub const RESET_PACKET: [u8; 3] = [0x03, 0x0c, 0];

/// A device's address, as it is read: the first byte first.
pub type Addr = [u8; 6];

/// The adapter and what it knows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// `None` without an adapter, or while it starts.
    pub adapter: Option<Adapter>,
    /// Devices found or connected.
    pub devices: Vec<Device>,
}

/// This computer's side.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Adapter {
    /// Its address.
    pub addr: Addr,
    /// It is switched on.
    pub powered: bool,
    /// It looks for devices.
    pub discovering: bool,
}

/// A device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// Its address, and whether that is a random one.
    pub addr: Addr,
    /// See `addr`.
    pub random: bool,
    /// It speaks Low Energy (otherwise only Classic, and cannot be connected to).
    pub le: bool,
    /// What it calls itself.
    pub name: Option<String>,
    /// What kind of thing it is (Classic).
    pub class: u32,
    /// The same for Low Energy.
    pub appearance: u16,
    /// How well it is heard, dBm.
    pub rssi: Option<i16>,
    /// The strength it says it sends with, dBm.
    pub tx_power: Option<i8>,
    /// Services it announces or has.
    pub uuids: Vec<String>,
    /// What manufacturers put in announcements, by company.
    pub manufacturer: Vec<(u16, Vec<u8>)>,
    /// Data of services in announcements.
    pub service_data: Vec<(String, Vec<u8>)>,
    /// There is a connection.
    pub connected: bool,
    /// `services` is complete.
    pub resolved: bool,
    /// What it has, once connected.
    pub services: Vec<Service>,
}

/// A service of a device.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Service {
    /// Its first and last handle.
    pub handles: (u16, u16),
    /// What it is.
    pub uuid: String,
    /// Its values.
    pub chars: Vec<Char>,
}

/// A value a device has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Char {
    /// Where it is declared.
    pub handle: u16,
    /// Where the value is.
    pub value: u16,
    /// What can be done with it: bit 1 read, 2 write without response, 3 write, 4 notify, 5 indicate.
    pub props: u8,
    /// What it is.
    pub uuid: String,
    /// More about it: handle and kind.
    pub descs: Vec<(u16, String)>,
    /// Somebody listens to it.
    pub notifying: bool,
}

/// Something a program wants of Bluetooth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    /// Switch the adapter on or off.
    Power(bool),
    /// Look for devices, or stop.
    Discover(bool),
    /// Connect to a device and find out what it has.
    Connect(Addr),
    /// End the connection.
    Disconnect(Addr),
    /// Forget the device.
    Remove(Addr),
    /// Read the value at a handle.
    Read(Addr, u16),
    /// Write it; with `true` the device confirms.
    Write(Addr, u16, Vec<u8>, bool),
    /// Listen to the value at a handle, or stop.
    Notify(Addr, u16, bool),
}

/// The full form of a short UUID.
pub fn uuid16(v: u32) -> String {
    alloc::format!("{v:08x}-0000-1000-8000-00805f9b34fb")
}
/// A UUID from its bytes, which are the other way round.
pub fn uuid(b: &[u8]) -> Option<String> {
    Some(match b.len() {
        2 => uuid16(u16::from_le_bytes([b[0], b[1]]).into()),
        4 => uuid16(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        16 => {
            let mut s = String::new();
            for (i, x) in b.iter().rev().enumerate() {
                if matches!(i, 4 | 6 | 8 | 10) {
                    s.push('-');
                }
                s += &alloc::format!("{x:02x}");
            }
            s
        }
        _ => return None,
    })
}
/// `AA:BB:CC:DD:EE:FF`
pub fn address(a: &Addr) -> String {
    a.iter().map(|b| alloc::format!("{b:02X}")).collect::<Vec<_>>().join(":")
}
