//! Snap package model over the SquashFS reader.
//!
//! A `.snap` is a SquashFS image. This module identifies it, reads `meta/snap.yaml`, finds the
//! app commands, and extracts the tree through a [`loos_fs::squashfs::Sink`]. Store metadata,
//! SHA3-384 verification and the confinement/runtime launcher are layered above it.

use crate::Error;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use loos_fs::squashfs::{Sink, Squashfs};
use loos_fs::{BlockDev, FsError};

/// One installed app command inside a snap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapApp {
    /// App name (`hello-world`).
    pub name: String,
    /// Command path relative to the snap root (`bin/echo`).
    pub command: String,
}

/// An image in pieces, all of the length of the first but the last: big ones find no place in one.
struct Pieces(Vec<Vec<u8>>);
impl BlockDev for Pieces {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> loos_fs::Result<()> {
        let one = self.0.first().map_or(0, Vec::len).max(1);
        let (mut at, mut done) = (usize::try_from(offset).map_err(|_| FsError::Io)?, 0);
        while done < buf.len() {
            let piece = self.0.get(at / one).and_then(|p| p.get(at % one..)).filter(|p| !p.is_empty()).ok_or(FsError::Io)?;
            let n = piece.len().min(buf.len() - done);
            buf[done..done + n].copy_from_slice(&piece[..n]);
            (at, done) = (at + n, done + n);
        }
        Ok(())
    }
    fn write_at(&mut self, _: u64, _: &[u8]) -> loos_fs::Result<()> {
        Err(FsError::ReadOnly)
    }
    fn flush(&mut self) -> loos_fs::Result<()> {
        Ok(())
    }
    fn len(&self) -> u64 {
        self.0.iter().map(|p| p.len() as u64).sum()
    }
}

/// A parsed Snap package.
pub struct Snap {
    fs: Squashfs<Pieces>,
    meta: String,
}

impl Snap {
    /// Opens a `.snap` image held in memory.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        Self::from_pieces(alloc::vec![bytes])
    }

    /// The same for an image in pieces, all of the length of the first but the last.
    pub fn from_pieces(pieces: Vec<Vec<u8>>) -> Result<Self, Error> {
        let mut fs = Squashfs::new(Pieces(pieces)).map_err(|e| match e {
            loos_fs::FsError::Unsupported => Error::Compression,
            _ => Error::Archive,
        })?;
        let meta = fs.read_file("/meta/snap.yaml").map_err(|_| Error::Archive)?;
        let meta = String::from_utf8(meta).map_err(|_| Error::Parse)?;
        Ok(Self { fs, meta })
    }

    /// Raw `meta/snap.yaml`.
    pub fn meta_yaml(&self) -> &str {
        &self.meta
    }

    /// Snap name.
    pub fn name(&self) -> Option<&str> {
        line_value(&self.meta, "name")
    }

    /// Snap version.
    pub fn version(&self) -> Option<&str> {
        line_value(&self.meta, "version")
    }

    /// The base snap whose libraries this one is built against (`None`: it needs none).
    pub fn base(&self) -> Option<&str> {
        if matches!(line_value(&self.meta, "type"), Some("base" | "os")) {
            return None;
        }
        match line_value(&self.meta, "base") {
            Some("bare") => None,
            Some(b) => Some(b),
            None => Some("core"),
        }
    }

    /// Apps declared in `snap.yaml` (name + command path).
    pub fn apps(&self) -> Vec<SnapApp> {
        let mut out = Vec::new();
        let mut in_apps = false;
        let mut current: Option<String> = None;
        for line in self.meta.lines() {
            let trimmed = line.trim_end();
            if trimmed == "apps:" {
                in_apps = true;
                continue;
            }
            if !in_apps || trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            if indent == 0 {
                break;
            }
            let t = line.trim_start();
            if t.ends_with(':') && !t.starts_with("command") {
                current = Some(t[..t.len() - 1].to_string());
            } else if let Some(v) = t.strip_prefix("command:") {
                let cmd = v.trim().split_whitespace().next().unwrap_or("").to_string();
                if let (Some(name), false) = (current.clone(), cmd.is_empty()) {
                    out.push(SnapApp { name, command: cmd });
                }
            }
        }
        out
    }

    /// The app command to use for a one-click launch: the app named like the snap, else the first.
    pub fn default_command(&self) -> Option<Vec<String>> {
        let apps = self.apps();
        self.name()
            .and_then(|n| apps.iter().find(|a| a.name == n))
            .or_else(|| apps.first())
            .map(|a| a.command.split('/').map(|s| s.to_string()).collect())
    }

    /// Extracts the whole snap through `sink`.
    pub fn extract(&mut self, sink: &mut dyn Sink) -> core::result::Result<usize, Error> {
        self.fs.extract(sink).map_err(|_| Error::Archive)
    }

    /// Reads one file inside the snap (for `meta/` inspection or small scripts).
    pub fn read_file(&mut self, path: &str) -> core::result::Result<Vec<u8>, Error> {
        self.fs.read_file(path).map_err(|_| Error::Archive)
    }
}

fn line_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    for line in text.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix(key) {
            if let Some(v) = v.strip_prefix(':') {
                return Some(v.trim());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_real_hello_world_snap() {
        let bytes = include_bytes!("../../loos-fs/tests/data/hello-world.snap").to_vec();
        let s = Snap::from_bytes(bytes).unwrap();
        assert_eq!(s.name(), Some("hello-world"));
        assert_eq!(s.version(), Some("6.4"));
        let apps = s.apps();
        assert!(apps.iter().any(|a| a.name == "evil" && a.command == "bin/evil"));
        assert_eq!(s.default_command(), Some(alloc::vec!["bin".to_string(), "echo".to_string()]));
    }
}
