//! Minimal Windows INF parsing, enough to turn a real driver package
//! (`.inf` + `.sys` + `.cat`) into a LoOS [`DriverInfo`] the manager can
//! download, verify and offer — the Windows half of "get the real driver".
//!
//! Supported subset (everything a driver package needs to match hardware):
//! `[Version]` Provider/Class/ClassGUID, `[Manufacturer]` → models sections,
//! model lines with hardware IDs, the install section's
//! `[…NT.Services]` `AddService` with its `ServiceBinary`. Anything else is
//! ignored, like an old Windows reading a newer INF.

use crate::pe;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use loos_drivers::manager::sha256_hex;
use loos_drivers::{BusKind, Capabilities, DeviceClass, DriverInfo, DriverKind, Tier};

/// One hardware model line from a `[...]` models section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfModel {
    /// Display name from the INF (`"Realtek PCIe GbE Family Controller"`).
    pub device_name: String,
    /// Hardware IDs (`PCI\VEN_10EC&DEV_8168&SUBSYS_…`).
    pub hardware_ids: Vec<String>,
    /// Install section name (`RtkOOP.NDI`).
    pub install_section: String,
}

/// The parts of an INF LoOS uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inf {
    /// `[Version] Provider`.
    pub provider: String,
    /// `[Version] Class` (`Net`, `Display`, …).
    pub class: String,
    /// `[Version] ClassGUID`.
    pub class_guid: String,
    /// Every model line, in file order.
    pub models: Vec<InfModel>,
    /// Service binary file name (`rtk64.sys`), when an `AddService` names one.
    pub service_binary: Option<String>,
    /// Display name for the service, when present.
    pub service_name: Option<String>,
}

fn strip_comment(line: &str) -> &str {
    match line.find(';') {
        Some(i) => &line[..i],
        None => line,
    }
}

/// Split an INF line on top-level commas (quoted strings keep their commas).
pub fn split_csv(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ',' if !quoted => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].replace("\"\"", "\"")
    } else {
        t.to_string()
    }
}

/// Parse the LoOS subset of an INF.
pub fn parse_inf(text: &str) -> Result<Inf, String> {
    // sections: name -> raw lines
    let mut sections: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let Some(end) = line.find(']') else { continue };
            let name = line[1..end].trim().to_string();
            current = Some(name.clone());
            sections.entry(name).or_default();
            continue;
        }
        if let Some(cur) = &current {
            sections.entry(cur.clone()).or_default().push(line.to_string());
        }
    }
    let get = |name: &str| sections.get(name).cloned().unwrap_or_default();
    let find_key = |lines: &[String], key: &str| -> Option<String> {
        for l in lines {
            if let Some((k, v)) = l.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    return Some(split_csv(v).into_iter().next().map(|x| unquote(&x)).unwrap_or_default());
                }
            }
        }
        None
    };

    let version = get("Version");
    let provider = find_key(&version, "Provider").unwrap_or_default();
    let class = find_key(&version, "Class").unwrap_or_default();
    let class_guid = find_key(&version, "ClassGUID").unwrap_or_default();

    // Manufacturer rows point at models sections: `Name=ModelsBase,NTamd64`,
    // and the section itself is `[ModelsBase.NTamd64]` (or just `[ModelsBase]`).
    let mut models_sections: Vec<String> = Vec::new();
    for line in get("Manufacturer") {
        if let Some((_, v)) = line.split_once('=') {
            if let Some(first) = split_csv(v).into_iter().next() {
                let base = unquote(&first);
                let base_l = base.to_ascii_lowercase();
                let mut found = false;
                for key in sections.keys() {
                    let kl = key.to_ascii_lowercase();
                    if kl == base_l || kl.starts_with(&format!("{base_l}.")) {
                        models_sections.push(key.clone());
                        found = true;
                    }
                }
                if !found {
                    models_sections.push(base);
                }
            }
        }
    }
    if models_sections.is_empty() {
        // Single-section INFs sometimes put models under [Models] directly.
        for name in sections.keys() {
            if name.eq_ignore_ascii_case("Models") {
                models_sections.push(name.clone());
            }
        }
    }

    let mut models = Vec::new();
    for sec in &models_sections {
        for line in get(sec) {
            // `"Device name"=InstallSec,HWID1,HWID2,...[,CompatID...]`
            let Some((lhs, rhs)) = line.split_once('=') else { continue };
            let fields = split_csv(rhs);
            if fields.is_empty() {
                continue;
            }
            let install = unquote(&fields[0]);
            // Heuristic: hardware IDs contain a backslash (PCI\VEN_…). IDs
            // after the first non-HWID are compatible IDs; the manager
            // matches the first (most specific) one — keep all HWIDs.
            let hardware_ids: Vec<String> = fields[1..].iter().map(|f| unquote(f)).filter(|f| f.contains('\\')).collect();
            if hardware_ids.is_empty() {
                continue;
            }
            models.push(InfModel { device_name: unquote(lhs), hardware_ids, install_section: install });
        }
    }

    // Service binary: [Install.NT.Services] AddService = Name, flags, "Display", svc section...
    // and [svc-install section] ServiceBinary = %12%\name.sys
    let mut service_binary = None;
    let mut service_name = None;
    for (sec_name, lines) in &sections {
        if !sec_name.to_ascii_lowercase().ends_with(".services") {
            continue;
        }
        for line in lines {
            let Some((k, v)) = line.split_once('=') else { continue };
            if !k.trim().eq_ignore_ascii_case("AddService") {
                continue;
            }
            let fields = split_csv(v);
            // AddService = ServiceName, Flags, ServiceInstallSection[, DisplayName...]
            if fields.len() > 3 {
                let disp = unquote(&fields[3]);
                if !disp.is_empty() {
                    service_name = Some(disp);
                }
            }
            if fields.len() > 2 {
                let svc_sec = unquote(&fields[2]);
                for sl in get(&svc_sec) {
                    if let Some((sk, sv)) = sl.split_once('=') {
                        if sk.trim().eq_ignore_ascii_case("ServiceBinary") {
                            let bin = unquote(&split_csv(sv).into_iter().next().unwrap_or_default());
                            // %12% is system32\drivers; take the file name.
                            let file = bin.rsplit(['\\', '/']).next().unwrap_or("").to_string();
                            if !file.is_empty() {
                                service_binary = Some(file);
                            }
                        }
                        if sk.trim().eq_ignore_ascii_case("DisplayName") {
                            if service_name.is_none() {
                                service_name = Some(unquote(&split_csv(sv).into_iter().next().unwrap_or_default()));
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(Inf { provider, class, class_guid, models, service_binary, service_name })
}

/// Device class from an INF `Class=` value.
pub fn class_of(inf_class: &str) -> DeviceClass {
    match inf_class.trim().to_ascii_lowercase().as_str() {
        "net" | "network" => DeviceClass::Network,
        "display" => DeviceClass::Display,
        "media" | "audio" => DeviceClass::Audio,
        "hidclass" | "keyboard" | "mouse" => DeviceClass::Input,
        "storage" | "scsiadapter" | "hdc" => DeviceClass::Storage,
        "system" | "usb" => DeviceClass::Bus,
        _ => DeviceClass::Other,
    }
}

/// Parse one INF hardware ID (`PCI\VEN_10EC&DEV_8168&SUBSYS_12348086&REV_07`,
/// `USB\VID_046D&PID_C31C`, `ACPI\PNP0F13`) into match fields.
pub fn parse_hwid(hwid: &str) -> Option<(BusKind, u16, u16, u32)> {
    let up = hwid.trim().to_ascii_uppercase();
    let hex = |tag: &str| -> Option<u32> {
        let i = up.find(tag)? + tag.len();
        let digits: String = up[i..].chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        u32::from_str_radix(&digits, 16).ok()
    };
    if up.starts_with("PCI\\") {
        let vendor = hex("VEN_")? as u16;
        let device = hex("DEV_")? as u16;
        // SUBSYS_xxxxxxxx packs id<<16 | vendor as written; DriverInfo
        // stores vendor<<16 | id, so swap the halves.
        let subsystem = hex("SUBSYS_").map_or(0, |v| ((v & 0xffff) << 16) | (v >> 16));
        Some((BusKind::Pci, vendor, device, subsystem))
    } else if up.starts_with("USB\\") {
        Some((BusKind::Usb, hex("VID_")? as u16, hex("PID_")? as u16, 0))
    } else {
        None
    }
}

/// Build the downloadable [`DriverInfo`] for a Windows driver package:
/// INF + `.sys` bytes from `mirror`. The SHA-256 is computed over the real
/// `.sys` bytes, so the manager's verification is genuine end to end.
/// Uses the first model line that parses; returns `Err` with a plain reason.
pub fn windows_driver_info(inf_text: &str, mirror: &str, sys_bytes: &[u8]) -> Result<(DriverInfo, pe::Assessment), String> {
    let inf = parse_inf(inf_text)?;
    let Some(model) = inf.models.first() else {
        return Err("the INF has no hardware model lines LoOS understands".to_string());
    };
    let Some(hwid) = model.hardware_ids.first().and_then(|h| parse_hwid(h)) else {
        return Err("the INF's hardware IDs are not PCI/USB IDs LoOS can match".to_string());
    };
    let (bus, vendor_id, device_id, subsystem) = hwid;
    let class = class_of(&inf.class);
    let sys_name = inf.service_binary.clone().unwrap_or_else(|| "driver.sys".to_string());
    let stem = sys_name.trim_end_matches(".sys").trim_end_matches(".SYS").to_ascii_lowercase();
    let id = format!("win-{stem}");
    let assessment = pe::assess(
        &pe::parse(sys_bytes).map_err(|e| format!("{sys_name}: {e}"))?,
        crate::nt::KNOWN_IMPORTS,
    );
    let name = if model.device_name.is_empty() { sys_name.clone() } else { model.device_name.clone() };
    let info = DriverInfo {
        id,
        name,
        vendor: if inf.provider.is_empty() { "Windows driver package".to_string() } else { inf.provider },
        version: "1.0.0".to_string(),
        class,
        kind: DriverKind::WindowsSys,
        tier: Tier::Vendor,
        bus,
        vendor_id,
        device_id,
        subsystem,
        class_base: 0xff,
        class_sub: 0xff,
        acpi_hid: String::new(),
        is_generic: false,
        capabilities: Capabilities::default(),
        description: format!("{}: {}", assessment.kind.label(), assessment.plain),
        download_url: format!("{}/{}", mirror.trim_end_matches('/'), sys_name),
        size_bytes: sys_bytes.len() as u64,
        sha256: sha256_hex(sys_bytes),
        signature: assessment.signature.as_ref().map(|s| s.signer.clone()).unwrap_or_default(),
        signature_verified: assessment.signature.as_ref().map(|s| s.verified).unwrap_or(false),
        needs_reboot: true,
        needs_firmware: false,
        license: "Proprietary (Windows driver)".to_string(),
    };
    Ok((info, assessment))
}

#[cfg(test)]
mod tests {
    use super::*;

    const INF: &str = r#"
; Realtek-style package (abridged)
[Version]
Signature="$WINDOWS NT$"
Class=Net
ClassGUID={4d36e972-e325-11ce-bfc1-08002be10318}
Provider=%ManufacturerName%
DriverVer=01/02/2024,10.71.324.2024

[Manufacturer]
%ManufacturerName%=Realtek,NTamd64

[Realtek.NTamd64]
"Realtek PCIe GbE Family Controller"=RTL8153.Install,PCI\VEN_10EC&DEV_8168&SUBSYS_012310EC&REV_07,PCI\VEN_10EC&DEV_8168

[RTL8153.Install.NT.Services]
AddService = RTK64,2,RTL8153.ServiceInstall

[RTL8153.ServiceInstall]
DisplayName = %RTL8153.ServiceName%
ServiceType = 1
ServiceBinary = %12%\rtk64.sys

[Strings]
ManufacturerName="Realtek"
"#;

    #[test]
    fn parses_models_and_service() {
        let inf = parse_inf(INF).unwrap();
        assert_eq!(inf.class, "Net");
        assert_eq!(inf.models.len(), 1);
        assert_eq!(inf.models[0].device_name, "Realtek PCIe GbE Family Controller");
        assert_eq!(inf.models[0].hardware_ids[0], "PCI\\VEN_10EC&DEV_8168&SUBSYS_012310EC&REV_07");
        assert_eq!(inf.service_binary.as_deref(), Some("rtk64.sys"));
        assert_eq!(class_of("Net"), DeviceClass::Network);
        assert_eq!(parse_hwid("PCI\\VEN_10EC&DEV_8168&SUBSYS_012310EC&REV_07"), Some((BusKind::Pci, 0x10ec, 0x8168, 0x10ec_0123)));
        assert_eq!(parse_hwid("USB\\VID_046D&PID_C31C"), Some((BusKind::Usb, 0x046d, 0xc31c, 0)));
    }
}
