//! Which modules may run. A signature that leads to the pinned LoOS root is always enough. Without one a module only
//! loads after the system has started, and only while the user has explicitly allowed it: `loos signing disable` for the
//! rest of the session, or `--unsigned` for one load. Nothing about this is stored: every start enforces signatures.
//!
//! A signature that is there but wrong (another signer, changed contents, expired) is refused in every mode: allowing
//! unsigned modules is not a reason to run one that somebody tampered with.
use crate::kprintln;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, Ordering};
use loos_security::codesign;
use loos_security::Error;

/// Start-up is over. Before that nothing can relax the policy.
static STARTED: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "none")]
extern "C" {
    fn rtc_unix() -> u64;
}

pub(crate) fn boot_done() {
    STARTED.store(true, Ordering::Relaxed);
}

/// Whether signatures are required now.
pub fn required() -> bool {
    !codesign::allow_unsigned()
}

const EARLY: &str = "the system is still starting: only signed modules load now";

/// Stops requiring signatures until the next start.
pub fn disable() -> Result<(), &'static str> {
    if !STARTED.load(Ordering::Relaxed) {
        return Err(EARLY);
    }
    codesign::set_allow_unsigned(true);
    kprintln!("signing: DISABLED for this session: unsigned modules can load and have full control of the machine");
    Ok(())
}

pub fn enable() {
    if !required() {
        kprintln!("signing: required again");
    }
    codesign::set_allow_unsigned(false);
}

/// What vouches for a module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trust {
    /// Signed; by whom.
    Signed(String),
    /// Loaded because the user allowed it.
    Unsigned,
}

/// The time to check certificates at. A clock that was reset (empty battery) must not stop a machine from starting, so
/// it is never earlier than the signature itself.
pub fn sync_clock(image: &[u8]) {
    // Host builds, which only check that this compiles, have the machine's own clock.
    #[cfg(target_os = "none")]
    {
        // SAFETY: reads the CMOS clock.
        let rtc = unsafe { rtc_unix() } as i64;
        codesign::set_wall_clock(rtc.max(codesign::claimed_time(image).unwrap_or(0) as i64));
    }
    #[cfg(not(target_os = "none"))]
    let _ = image;
}

/// Decides about the module in `bytes`. `once`: the user asked for this one to load unsigned.
pub fn check(bytes: &[u8], once: bool) -> Result<Trust, String> {
    sync_clock(bytes);
    let why = match codesign::verify_pinned(bytes) {
        Ok(v) => return Ok(Trust::Signed(v.publisher)),
        Err(_) if codesign::is_unsigned_image(bytes) => {
            return match (required() && !once, STARTED.load(Ordering::Relaxed)) {
                (false, true) => Ok(Trust::Unsigned),
                (_, false) => Err(alloc::format!("it is not signed; {EARLY}")),
                (true, true) => Err("it is not signed. Only if you trust its source: `loos module load --unsigned <name>`".into()),
            };
        }
        Err(Error::BadSignature) => "it was changed after it was signed",
        Err(Error::Untrusted) => "its signer is not trusted: the certificate does not lead to the LoOS root, or has expired",
        Err(_) => "its signature is damaged",
    };
    Err(why.into())
}
