//! Per-process mount namespace model.
//!
//! A namespace is a list of bind-like mappings. Linux paths are translated to an underlying
//! [`LinFs`](crate::fs::LinFs) path before resolution; with no mappings the translation is the
//! identity, so every existing program behaves exactly as before.

use crate::fs::{DirEnt, LinFs, Stat};
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One mount mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    /// Mountpoint inside the namespace (`/proc`, `/usr`, ...).
    pub target: String,
    /// Underlying backend path, or a pseudo tree (`/proc`, `/dev`, `/sys`).
    pub source: String,
    /// Filesystem name as given to `mount(2)`.
    pub fstype: String,
    /// `MS_*` flags.
    pub flags: u64,
}

/// A process mount namespace.
#[derive(Clone, Debug, Default)]
pub struct MountNs {
    /// Mappings; the longest target prefix wins.
    pub entries: Vec<Mount>,
    /// Counter for tmpfs staging directories.
    pub next_stage: u32,
}

impl MountNs {
    /// True when no mapping exists (translation is the identity).
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds/replaces a mapping for `target`.
    pub fn set(&mut self, target: &str, source: &str, fstype: &str, flags: u64) {
        let target = normalize(target);
        self.entries.retain(|m| m.target != target);
        self.entries.push(Mount { target, source: normalize(source), fstype: fstype.to_string(), flags });
        // Longest target first, so nested binds resolve correctly.
        self.entries.sort_by(|a, b| b.target.len().cmp(&a.target.len()));
    }

    /// Removes the mapping at `target` (exact match, as `umount2` uses).
    pub fn remove(&mut self, target: &str) -> bool {
        let target = normalize(target);
        let before = self.entries.len();
        self.entries.retain(|m| m.target != target);
        self.entries.len() != before
    }

    /// Translates an absolute namespace path to the underlying path.
    pub fn translate(&self, path: &str) -> String {
        let p = normalize(path);
        for m in &self.entries {
            if m.target == "/" {
                return join(&m.source, p.trim_start_matches('/'));
            }
            if p == m.target {
                return m.source.clone();
            }
            if let Some(rest) = p.strip_prefix(&m.target).filter(|r| r.starts_with('/')) {
                return join(&m.source, rest.trim_start_matches('/'));
            }
        }
        p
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
        self.fs.lstat(&self.ns.translate(p))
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
    if rel.is_empty() {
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
        ns.set("/usr", "/base/usr", "bind", 0x1000);
        ns.set("/usr/lib", "/overlay/lib", "bind", 0x1000);
        assert_eq!(ns.translate("/usr/bin/sh"), "/base/usr/bin/sh");
        assert_eq!(ns.translate("/usr/lib/libc.so"), "/overlay/lib/libc.so");
        assert_eq!(ns.translate("/etc/passwd"), "/etc/passwd");
    }

    #[test]
    fn root_pivot_maps_everything() {
        let mut ns = MountNs::default();
        ns.set("/", "/newroot", "bind", 0x1000);
        assert_eq!(ns.translate("/usr/bin"), "/newroot/usr/bin");
        assert!(ns.remove("/"));
        assert_eq!(ns.translate("/usr/bin"), "/usr/bin");
    }
}
