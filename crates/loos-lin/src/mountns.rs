//! Per-process mount namespace model.
//!
//! A namespace is a list of bind-like mappings. Linux paths are translated to an underlying
//! [`LinFs`](crate::fs::LinFs) path before resolution; with no mappings the translation is the
//! identity, so every existing program behaves exactly as before.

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
