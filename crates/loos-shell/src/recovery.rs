//! The recovery screen of the recovery media (`recovery` on the command line): repairs an installed LoOS. The disk
//! work goes through a [`RecoveryBackend`].
use crate::draw::Rect;
use crate::gfx::{alpha, Face};
use crate::installer::ShellInstaller;
use crate::stage::{self, Kind};
use crate::ui::UiCtx;
use alloc::string::String;
use alloc::vec::Vec;

/// A repair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Loader,
    KernelFromMedia,
    KernelPrevious,
    KernelDownload,
    Settings,
    BootOptions,
    Rebuild,
}

const ACTIONS: [(Action, &str, &str); 7] = [
    (Action::Loader, "Reinstall the boot loader", "Puts this recovery media's boot loader on the disk. Use it when the computer no longer starts LoOS."),
    (Action::KernelFromMedia, "Reinstall LoOS from this media", "Puts this recovery media's kernel and desktop on the disk. The one there now is kept as the previous one."),
    (Action::KernelPrevious, "Go back to the previous version", "Swaps back to the kernel and desktop that ran before the last update or repair."),
    (Action::KernelDownload, "Download the latest version", "Fetches the newest signed release from the update server. Needs a network cable."),
    (Action::Settings, "Reset settings to default", "Appearance and behavior go back to their defaults. Accounts and files are kept."),
    (Action::BootOptions, "Reset boot options", "Writes the standard boot options again, dropping a video mode or other words added to them."),
    (Action::Rebuild, "Rebuild the boot partition", "For a boot partition that cannot be read. Erases and rewrites it. Files are kept; accounts and settings are replaced by one account, user, with no password."),
];

/// An installation found on a disk.
pub struct Install {
    /// The disk it is on.
    pub name: String,
    /// What is right and wrong with it, a line each.
    pub status: Vec<String>,
}

/// What the kernel provides.
pub struct RecoveryBackend {
    pub installs: fn() -> Vec<Install>,
    pub run: fn(usize, Action) -> Result<String, String>,
    pub reboot: fn(),
}

pub struct Recovery {
    be: &'static RecoveryBackend,
    installs: Vec<Install>,
    selected: usize,
    chosen: Option<usize>,
    running: bool,
    /// The repair under way.
    job: Option<crate::work::Job<Result<String, String>>>,
    message: String,
    failed: bool,
}

impl Recovery {
    pub fn new(be: &'static RecoveryBackend) -> Self {
        Recovery { be, installs: (be.installs)(), selected: 0, chosen: None, running: false, job: None, message: String::new(), failed: false }
    }

    /// Starts the confirmed repair, once the screen saying so is up, and takes in its result. True if there is one.
    pub fn run(&mut self) -> bool {
        let Some(i) = self.chosen.filter(|_| self.running) else { return false };
        let (run, which) = (self.be.run, self.selected);
        let job = self.job.get_or_insert_with(|| crate::work::start("repair", true, move |_| crate::work::inside(|| run(which, ACTIONS[i].0))));
        let Some(result) = job.take() else { return false };
        self.job = None;
        self.failed = result.is_err();
        self.message = result.unwrap_or_else(|e| e);
        (self.running, self.chosen) = (false, None);
        self.installs = (self.be.installs)();
        self.selected = self.selected.min(self.installs.len().saturating_sub(1));
        true
    }
}

pub(crate) fn frame(r: &mut Recovery, shared: &mut ShellInstaller, u: &mut UiCtx, w: i32, h: i32) {
    shared.repaint = false; // set again below when a click changes what is shown
    shared.stage.theme = stage::theme_for(false, stage::accent(false, 0));
    let t = shared.stage.theme;
    u.theme = &t;
    shared.stage.backdrop(u.fb);
    // SAFETY: dropped with this frame.
    let Some(mut g) = (unsafe { shared.stage.g(u) }) else { return };
    let (cw, ch) = ((w - 24).min(940), (h - 24).min(620));
    let card = Rect::new((w - cw) / 2, (h - ch) / 2, cw, ch);
    stage::tile(&mut g, &t, card);
    let (x, mut y) = (card.x + 32, card.y + 24);
    stage::say(u, &mut g, x, y, "LoOS Recovery", t.text, Face::Semi, 26);
    y += 48;

    // Left: what was found. Right: what can be done.
    let col = (cw - 96) / 2;
    let right = x + col + 32;
    let mut ly = y;
    if r.installs.is_empty() {
        ly += stage::para(u, &mut g, x, ly, col, "No installed LoOS was found on any disk. If there should be one, check that the disk is connected and restart.", t.warning, 14, false);
    }
    for (i, install) in r.installs.iter().enumerate() {
        let kind = if i == r.selected { Kind::Primary } else { Kind::Plain };
        if stage::button(u, &mut g, &t, Rect::new(x, ly, col, 36), &install.name, kind, false) && !r.running {
            (r.selected, r.chosen, shared.repaint) = (i, None, true);
        }
        ly += 46;
    }
    if let Some(install) = r.installs.get(r.selected) {
        for line in &install.status {
            ly += stage::para(u, &mut g, x, ly, col, line, t.text, 14, false) + 4;
        }
    }

    let mut ry = y;
    for (i, (_, label, _)) in ACTIONS.iter().enumerate() {
        let kind = match (r.installs.is_empty() || r.running, r.chosen == Some(i)) {
            (true, _) => Kind::Disabled,
            (_, true) => Kind::Primary,
            _ => Kind::Plain,
        };
        if stage::button(u, &mut g, &t, Rect::new(right, ry, col, 36), label, kind, false) {
            (r.chosen, shared.repaint) = (Some(i), true);
            r.message.clear();
        }
        ry += 44;
    }

    let by = card.y + ch - 150;
    g.round(Rect::new(x, by - 10, cw - 64, 1), 0, alpha(t.text, 30));
    if r.running {
        stage::say(u, &mut g, x, by, "Working. Do not turn the computer off.", t.warning, Face::Semi, 16);
    } else if let Some(i) = r.chosen {
        stage::para(u, &mut g, x, by, cw - 64, ACTIONS[i].2, t.text, 14, false);
        let kind = if ACTIONS[i].0 == Action::Rebuild { Kind::Danger } else { Kind::Primary };
        if stage::button(u, &mut g, &t, Rect::new(x, by + 56, 160, 38), "Do it", kind, false) {
            (r.running, shared.repaint) = (true, true);
        }
        if stage::button(u, &mut g, &t, Rect::new(x + 172, by + 56, 120, 38), "Cancel", Kind::Plain, false) {
            (r.chosen, shared.repaint) = (None, true);
        }
    } else if !r.message.is_empty() {
        stage::para(u, &mut g, x, by, cw - 64, &r.message, if r.failed { t.danger } else { t.text }, 16, false);
    }
    let restart = Rect::new(card.x + cw - 32 - 200, card.y + ch - 56, 200, 38);
    if stage::button(u, &mut g, &t, restart, "Restart computer", Kind::Plain, false) && !r.running {
        (r.be.reboot)();
    }
}
