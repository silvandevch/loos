//! The desktop's text clipboard: one value shared by shell text fields, Start, Notepad, Files (paths) and, through
//! the compat layer, Linux / Wine / macOS programs. Single-threaded shell: a plain global, like the taskbar height.

use alloc::vec::Vec;

static mut TEXT: Option<Vec<u8>> = None;
static mut GEN: u32 = 0;
/// Recent clipboard texts, newest first (Super+V), at most [`HISTORY_MAX`], each at most [`ITEM_MAX`] bytes.
static mut HIST: Vec<Vec<u8>> = Vec::new();
/// Pinned entries: kept by "Clear all" and never pushed out.
static mut PINNED: Vec<Vec<u8>> = Vec::new();
pub const HISTORY_MAX: usize = 25;
pub const ITEM_MAX: usize = 64 * 1024;

/// Puts text on the clipboard (empty text clears it).
pub fn set(text: &[u8]) {
    // SAFETY: the shell runs on one thread; no reference to the globals outlives a call.
    unsafe {
        *core::ptr::addr_of_mut!(TEXT) = (!text.is_empty()).then(|| text.to_vec());
        *core::ptr::addr_of_mut!(GEN) = (*core::ptr::addr_of!(GEN)).wrapping_add(1);
        if !text.is_empty() && text.len() <= ITEM_MAX && !text.iter().all(u8::is_ascii_whitespace) {
            let h = &mut *core::ptr::addr_of_mut!(HIST);
            h.retain(|t| t != text); // copying it again moves it to the top
            h.insert(0, text.to_vec());
            let pins = &*core::ptr::addr_of!(PINNED);
            while h.len() > HISTORY_MAX {
                // the oldest unpinned entry goes
                let Some(i) = h.iter().rposition(|t| !pins.contains(t)) else { break };
                h.remove(i);
            }
        }
    }
}

/// The history, newest first.
pub fn history() -> Vec<Vec<u8>> {
    // SAFETY: as in `set`.
    unsafe { (*core::ptr::addr_of!(HIST)).clone() }
}

/// Forgets history entry `i` (the clipboard itself keeps its value).
pub fn forget(i: usize) {
    // SAFETY: as in `set`.
    let h = unsafe { &mut *core::ptr::addr_of_mut!(HIST) };
    if i < h.len() {
        let t = h.remove(i);
        // SAFETY: as in `set`.
        unsafe { (*core::ptr::addr_of_mut!(PINNED)).retain(|p| *p != t) };
    }
}

/// Forgets the history except pinned entries; `pins_too` forgets those as well.
pub fn forget_all_but_pinned(pins_too: bool) {
    // SAFETY: as in `set`.
    unsafe {
        let pins = &mut *core::ptr::addr_of_mut!(PINNED);
        if pins_too {
            pins.clear();
        }
        (*core::ptr::addr_of_mut!(HIST)).retain(|t| pins.contains(t));
    }
}

/// Forgets everything, pins included.
pub fn forget_all() {
    forget_all_but_pinned(true);
}

/// Whether history entry text `t` is pinned.
pub fn is_pinned(t: &[u8]) -> bool {
    // SAFETY: as in `set`.
    unsafe { (*core::ptr::addr_of!(PINNED)).iter().any(|p| p == t) }
}

/// Pins or unpins history entry `i`.
pub fn toggle_pin(i: usize) {
    // SAFETY: as in `set`.
    unsafe {
        let Some(t) = (&*core::ptr::addr_of!(HIST)).get(i).cloned() else { return };
        let pins = &mut *core::ptr::addr_of_mut!(PINNED);
        if let Some(k) = pins.iter().position(|p| *p == t) {
            pins.remove(k);
        } else {
            pins.push(t);
        }
    }
}

/// The clipboard's text, if any.
pub fn get() -> Option<Vec<u8>> {
    // SAFETY: as in `set`.
    unsafe { (*core::ptr::addr_of!(TEXT)).clone() }
}

/// Bumped on every change: the compat bridge compares it to know when programs must be told.
pub fn generation() -> u32 {
    // SAFETY: as in `set`.
    unsafe { *core::ptr::addr_of!(GEN) }
}

#[cfg(test)]
mod tests {
    use crate::compositor::MOD_CTRL;
    use crate::desktop::tests::desk;

    #[test]
    fn start_copies_its_sum_and_files_copy_paths_as_text() {
        let _g = crate::test_lock();
        let (mut d, _b) = desk(1280, 720);
        crate::launcher::open(&mut d.launcher);
        for c in "6*7".chars() {
            crate::launcher::char_event(&mut d.launcher, c as u32);
        }
        d.key(b'c' as u32, 0, MOD_CTRL, true);
        assert_eq!(super::get().as_deref(), Some(&b"42"[..]));
        // paste into the search: the clipboard's first line
        super::set(b"notepad\nsecond line");
        crate::launcher::open(&mut d.launcher);
        let g = super::generation();
        d.key(b'v' as u32, 0, MOD_CTRL, true);
        assert_eq!(&d.launcher.query[..d.launcher.nq as usize], b"notepad");
        assert_eq!(super::generation(), g, "pasting does not change the clipboard");
        crate::launcher::close(&mut d.launcher);
        // Files: Copy puts the selected paths on the text clipboard too
        crate::filemgr::refresh(&mut d.files);
        assert!(d.files.nview > 0);
        d.files.cursor = 0;
        crate::filemgr::copy(&mut d.files, false);
        let t = super::get().unwrap();
        assert!(t.starts_with(b"/home/user/"), "{}", alloc::string::String::from_utf8_lossy(&t));
    }
}
