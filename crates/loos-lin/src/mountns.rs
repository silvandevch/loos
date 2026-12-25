//! Per-process mount namespace model.
//!
//! A namespace is a list of mounts, each showing a folder or file of the system ([`LinFs`](crate::fs::LinFs) path) at a
//! place. Without mounts every path is what it says, which is how ordinary programs see the system.

use crate::fs::{DirEnt, Kind, LinFs, Stat};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One mount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Where it is in the namespace (`/proc`, `/usr`, ...).
    pub target: String,
    /// What it shows: a path of the system, or a pseudo tree (`/proc`, `/dev`, `/sys`).
    pub source: String,
    /// Filesystem name as given to `mount(2)`.
    pub fstype: String,
    /// `MS_*` flags: 1 is read-only.
    pub flags: u64,
}

/// A mount namespace.
#[derive(Clone, Debug, Default)]
pub struct MountNs {
    /// Mounts, those with the longest target first, and of several at one place the newest: the first that fits is it.
    pub entries: Vec<Mount>,
    /// `pivot_root(".", ".")` left the old root at the place of the new one, for `umount` to take away.
    pub(crate) old_root_here: bool,
}

/// `path` as seen from folder `dir`, if it is in there.
fn inside<'a>(path: &'a str, dir: &str) -> Option<&'a str> {
    match path.strip_prefix(dir.trim_end_matches('/')) {
        Some("") => Some("/"),
        Some(r) if r.starts_with('/') => Some(r),
        _ => None,
    }
}

impl MountNs {
    /// True when no mount exists (translation is the identity).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Mounts `source` at `target`, over what is there.
    pub fn set(&mut self, target: &str, source: &str, fstype: &str, flags: u64) {
        let target = normalize(target);
        let at = self.entries.iter().position(|m| m.target.len() <= target.len()).unwrap_or(self.entries.len());
        self.entries.insert(at, Mount { target, source: normalize(source), fstype: fstype.to_string(), flags });
    }

    /// Shows what is at `from` at `target` too, with everything mounted in it if `all`.
    pub fn bind(&mut self, from: &str, target: &str, all: bool) {
        let (from, target) = (normalize(from), normalize(target));
        let at = self.mount_of(&from).map_or(("bind".to_string(), 0), |m| (m.fstype.clone(), m.flags));
        let source = self.translate(&from);
        let below: Vec<Mount> = self.entries.iter().rev().filter(|m| all && m.target != from).filter_map(|m| Some(Mount { target: join(&target, inside(&m.target, &from)?), ..m.clone() })).collect();
        self.set(&target, &source, &at.0, at.1);
        below.into_iter().for_each(|m| self.set(&m.target, &m.source, &m.fstype, m.flags));
    }

    /// Takes away the newest mount at `target`, and those in it.
    pub fn remove(&mut self, target: &str) -> bool {
        let target = normalize(target);
        if target == "/" && core::mem::take(&mut self.old_root_here) {
            return true;
        }
        let Some(at) = self.entries.iter().position(|m| m.target == target) else { return false };
        self.entries.remove(at);
        self.entries.retain(|m| m.target == target || inside(&m.target, &target).is_none());
        true
    }

    /// Changes the flags of the mount at `target`.
    pub fn remount(&mut self, target: &str, flags: u64) -> bool {
        let target = normalize(target);
        self.entries.iter_mut().find(|m| m.target == target).map(|m| m.flags = flags).is_some()
    }

    /// `pivot_root`: the mount at `new` becomes the root, and the old root goes to `old`, which is in there. False if `new`
    /// is not a mount. [`Self::moved`] says where paths are afterwards.
    pub fn pivot(&mut self, new: &str, old: &str) -> bool {
        let new = normalize(new);
        let Some(old) = inside(&normalize(old), &new).map(String::from) else { return false };
        if new == "/" || !self.entries.iter().any(|m| m.target == new) {
            return false;
        }
        let mut was = core::mem::take(&mut self.entries);
        if !was.iter().any(|m| m.target == "/") {
            was.push(Mount { target: "/".into(), source: "/".into(), fstype: "btrfs".into(), flags: 0 });
        }
        for m in was.into_iter().rev() {
            if let Some(target) = moved(&m.target, &new, &old) {
                self.set(&target, &m.source, &m.fstype, m.flags);
            }
        }
        self.old_root_here = old == "/";
        true
    }

    /// What is left for a process whose root is `dir`, which is `real` in the system.
    pub fn rooted(&self, dir: &str, real: &str) -> MountNs {
        let mut ns = MountNs::default();
        ns.set("/", real, "chroot", self.mount_of(dir).map_or(0, |m| m.flags));
        for m in self.entries.iter().rev() {
            if let Some(t) = inside(&m.target, dir).filter(|t| *t != "/") {
                ns.set(t, &m.source, &m.fstype, m.flags);
            }
        }
        ns
    }

    /// The mount that `path` is on.
    fn mount_of(&self, path: &str) -> Option<&Mount> {
        self.entries.iter().find(|m| inside(path, &m.target).is_some())
    }

    /// Nothing can be changed at `path`.
    pub fn read_only(&self, path: &str) -> bool {
        self.mount_of(&normalize(path)).is_some_and(|m| m.flags & 1 != 0)
    }

    /// Translates an absolute namespace path to the underlying path.
    pub fn translate(&self, path: &str) -> String {
        let p = normalize(path);
        match self.mount_of(&p) {
            Some(m) => join(&m.source, inside(&p, &m.target).unwrap_or("/")),
            None => p,
        }
    }

    /// `/proc/PID/mountinfo`, or with `short` `/proc/PID/mounts`.
    pub fn text(&self, short: bool) -> String {
        let mut list: Vec<Mount> = self.entries.iter().rev().cloned().collect();
        if !list.iter().any(|m| m.target == "/") {
            list.insert(0, Mount { target: "/".into(), source: "/".into(), fstype: "btrfs".into(), flags: 0 });
        }
        let mut out = String::new();
        for (i, m) in list.iter().enumerate() {
            let mut options = String::from(if m.flags & 1 != 0 { "ro" } else { "rw" });
            [(2, ",nosuid"), (4, ",nodev"), (8, ",noexec")].iter().filter(|f| m.flags & f.0 != 0).for_each(|f| options += f.1);
            let place = m.target.replace('\\', "\\134").replace(' ', "\\040");
            let fs = if matches!(m.fstype.as_str(), "bind" | "chroot") { "btrfs" } else { &m.fstype };
            if short {
                out += &alloc::format!("{fs} {place} {fs} {options},relatime 0 0\n");
            } else {
                // The one it is on: the last before it that holds its place.
                let parent = list[..i].iter().rposition(|q| inside(&m.target, &q.target).is_some()).map_or(1, |p| p + 100);
                out += &alloc::format!("{} {parent} 0:{} / {place} {options},relatime - {fs} {fs} rw\n", i + 100, i + 40);
            }
        }
        out
    }
}

/// Where `path` is after [`MountNs::pivot`] to `new` with the old root at `old` (as seen from `new`); `None` if it has no
/// name any more.
pub fn moved(path: &str, new: &str, old: &str) -> Option<String> {
    match inside(path, new) {
        Some(p) => Some(p.into()),
        None => (old != "/").then(|| join(old, path)),
    }
}

/// A file system as a namespace sees it: every path is translated on the way in, so symlinks and
/// program interpreters resolve inside the namespace too.
pub(crate) struct NsFs<'a> {
    pub fs: &'a mut dyn LinFs,
    pub ns: &'a MountNs,
}

impl LinFs for NsFs<'_> {
    fn lstat(&mut self, p: &str) -> Result<Stat, i64> {
        let real = self.ns.translate(p);
        if ["/proc", "/dev", "/sys"].iter().any(|d| inside(&real, d).is_some()) && inside(&real, "/dev/shm").is_none() {
            // No file system knows these; on the way through a path they are folders.
            return Ok(Stat { ino: 1, kind: Kind::Dir, mode: 0o555, size: 0, nlink: 1, uid: 0, gid: 0, mtime: 0, rdev: 0 });
        }
        self.fs.lstat(&real)
    }
    fn read(&mut self, p: &str, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
        self.fs.read(&self.ns.translate(p), off, buf)
    }
    fn write(&mut self, p: &str, off: u64, data: &[u8]) -> Result<usize, i64> {
        self.fs.write(&self.ns.translate(p), off, data)
    }
    fn create(&mut self, p: &str, mode: u32) -> Result<(), i64> {
        self.fs.create(&self.ns.translate(p), mode)
    }
    fn truncate(&mut self, p: &str, len: u64) -> Result<(), i64> {
        self.fs.truncate(&self.ns.translate(p), len)
    }
    fn mkdir(&mut self, p: &str, mode: u32) -> Result<(), i64> {
        self.fs.mkdir(&self.ns.translate(p), mode)
    }
    fn remove(&mut self, p: &str, dir: bool) -> Result<(), i64> {
        self.fs.remove(&self.ns.translate(p), dir)
    }
    fn rename(&mut self, from: &str, to: &str) -> Result<(), i64> {
        self.fs.rename(&self.ns.translate(from), &self.ns.translate(to))
    }
    fn readlink(&mut self, p: &str) -> Result<String, i64> {
        self.fs.readlink(&self.ns.translate(p))
    }
    fn symlink(&mut self, target: &str, p: &str) -> Result<(), i64> {
        self.fs.symlink(target, &self.ns.translate(p))
    }
    fn list(&mut self, p: &str) -> Result<Vec<DirEnt>, i64> {
        self.fs.list(&self.ns.translate(p))
    }
    fn chmod(&mut self, p: &str, mode: u32) -> Result<(), i64> {
        self.fs.chmod(&self.ns.translate(p), mode)
    }
    fn link(&mut self, from: &str, to: &str) -> Result<(), i64> {
        self.fs.link(&self.ns.translate(from), &self.ns.translate(to))
    }
}

fn join(base: &str, rel: &str) -> String {
    if rel.is_empty() || rel == "/" {
        normalize(base)
    } else {
        normalize(&alloc::format!("{}/{}", base.trim_end_matches('/'), rel))
    }
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    alloc::format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_longest_bind() {
        let mut ns = MountNs::default();
        ns.set("/usr", "/base/usr", "bind", 1);
        ns.set("/usr/lib", "/overlay/lib", "bind", 0);
        assert_eq!(ns.translate("/usr/bin/sh"), "/base/usr/bin/sh");
        assert_eq!(ns.translate("/usr/lib/libc.so"), "/overlay/lib/libc.so");
        assert_eq!(ns.translate("/etc/passwd"), "/etc/passwd");
        assert_eq!(ns.translate("/usrlocal"), "/usrlocal");
        assert!(ns.read_only("/usr/bin") && !ns.read_only("/usr/lib/x") && !ns.read_only("/etc"));
    }

    #[test]
    fn mounts_stack() {
        let mut ns = MountNs::default();
        ns.set("/a", "/one", "bind", 0);
        ns.set("/a/b", "/in", "bind", 0);
        ns.set("/a", "/two", "tmpfs", 0);
        assert_eq!(ns.translate("/a/x"), "/two/x");
        assert!(ns.remove("/a"));
        assert_eq!(ns.translate("/a/x"), "/one/x");
        assert!(ns.remove("/a") && !ns.remove("/a") && ns.is_empty());
    }

    /// What bubblewrap does to get a root of its own.
    #[test]
    fn a_sandbox_is_built_by_pivoting_twice() {
        let mut ns = MountNs::default();
        ns.set("/tmp", "/run/stage/1", "tmpfs", 0);
        ns.bind("/tmp/newroot", "/tmp/newroot", true);
        assert!(ns.pivot("/tmp", "/tmp/oldroot"));
        assert_eq!((ns.translate("/oldroot/usr"), ns.translate("/newroot/x")), ("/usr".into(), "/run/stage/1/newroot/x".into()));
        ns.bind("/oldroot/usr", "/newroot/usr", true);
        assert!(ns.remount("/newroot/usr", 1));
        assert!(ns.text(false).lines().any(|l| l.contains(" /newroot/usr ro,")), "{}", ns.text(false));
        ns.bind("/oldroot/dev/null", "/newroot/dev/null", false);
        assert!(ns.remove("/oldroot"));
        assert!(ns.pivot("/newroot", "/newroot"));
        assert!(ns.remove("/"), "the old root, which was left here");
        assert_eq!((ns.translate("/usr/bin"), ns.translate("/dev/null"), ns.translate("/etc")), ("/usr/bin".into(), "/dev/null".into(), "/run/stage/1/newroot/etc".into()));
        assert!(ns.read_only("/usr/bin") && !ns.read_only("/etc"));
        assert_eq!(moved("/newroot/usr", "/newroot", "/"), Some("/usr".into()));
        assert_eq!(moved("/etc", "/newroot", "/"), None);
    }
}
