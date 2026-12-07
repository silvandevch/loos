//! Winget source index (`Public/index.db` from `source.msix`).
//!
//! Microsoft distributes the Winget catalogue as an SQLite database inside an MSIX. The schema is
//! small: `ids`, `names`, `versions`, `pathparts` and `manifest`. This module turns it into a
//! searchable list of packages without reimplementing the Winget client.

use crate::sqlite::{Db, Value};

/// One Winget package (the newest version in the index).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// Package identifier (`Mozilla.Firefox`).
    pub id: alloc::string::String,
    /// Display name.
    pub name: alloc::string::String,
    /// Version.
    pub version: alloc::string::String,
    /// Repository path (`manifests/m/Mozilla/Firefox/100.0.1`), used to fetch the manifest.
    pub path: alloc::string::String,
}

/// The parsed index.
#[derive(Clone, Debug, Default)]
pub struct Index {
    /// Packages in index order (one per identifier).
    pub apps: alloc::vec::Vec<App>,
}

fn text(v: Option<&Value>) -> alloc::string::String {
    v.and_then(Value::as_str).unwrap_or("").into()
}

impl Index {
    /// Parse `index.db`.
    pub fn parse(data: &[u8]) -> Option<Self> {
        let db = Db::open(data)?;
        let ids = db.table("ids")?;
        let names = db.table("names")?;
        let versions = db.table("versions")?;
        let manifests = db.table("manifest")?;
        let pathparts = db.table("pathparts")?;
        let mut part_map = alloc::collections::BTreeMap::new();
        for (rowid, cols) in pathparts {
            let parent = cols.get(1).and_then(Value::as_i64).unwrap_or(0);
            let text = text(cols.get(2));
            part_map.insert(rowid, (parent, text));
        }
        let mut id_map = alloc::collections::BTreeMap::new();
        for (rowid, cols) in ids {
            id_map.insert(rowid, text(cols.get(1)));
        }
        let mut name_map = alloc::collections::BTreeMap::new();
        for (rowid, cols) in names {
            name_map.insert(rowid, text(cols.get(1)));
        }
        let mut ver_map = alloc::collections::BTreeMap::new();
        for (rowid, cols) in versions {
            ver_map.insert(rowid, text(cols.get(1)));
        }
        let mut seen = alloc::collections::BTreeSet::new();
        let mut apps = alloc::vec::Vec::new();
        for (_, cols) in manifests {
            let id = cols.get(1).and_then(Value::as_i64).and_then(|r| id_map.get(&r)).cloned().unwrap_or_default();
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            let name = cols.get(2).and_then(Value::as_i64).and_then(|r| name_map.get(&r)).cloned().unwrap_or_default();
            let version = cols.get(4).and_then(Value::as_i64).and_then(|r| ver_map.get(&r)).cloned().unwrap_or_default();
            let path = cols.get(6).and_then(Value::as_i64).map(|r| manifest_path(&part_map, r)).unwrap_or_default();
            apps.push(App { id, name, version, path });
        }
        Some(Self { apps })
    }

    /// Case-insensitive search over identifier and display name.
    pub fn search(&self, query: &str, limit: usize) -> alloc::vec::Vec<&App> {
        let q = query.to_ascii_lowercase();
        self.apps.iter().filter(|a| a.id.to_ascii_lowercase().contains(&q) || a.name.to_ascii_lowercase().contains(&q)).take(limit).collect()
    }
}

/// Walk the `pathparts` chain and drop the trailing content hash, giving the manifest directory.
fn manifest_path(parts: &alloc::collections::BTreeMap<i64, (i64, alloc::string::String)>, leaf: i64) -> alloc::string::String {
    let mut out = alloc::vec::Vec::new();
    let mut cur = leaf;
    let mut guard = 0;
    while guard < 64 {
        let Some((parent, part)) = parts.get(&cur) else { break };
        out.push(part.clone());
        if *parent == cur || *parent <= 0 {
            break;
        }
        cur = *parent;
        guard += 1;
    }
    out.reverse();
    out.pop(); // the content hash directory is index-only
    out.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn searches_by_name_and_id() {
        let idx = Index {
            apps: alloc::vec![
                App { id: "Mozilla.Firefox".into(), name: "Firefox".into(), version: "1".into(), path: "manifests/m/Mozilla/Firefox/1".into() },
                App { id: "7zip.7zip".into(), name: "7-Zip".into(), version: "2".into(), path: "manifests/7/7zip/7zip/2".into() },
            ],
        };
        assert_eq!(idx.search("fire", 10).len(), 1);
        assert_eq!(idx.search("7ZIP", 10)[0].name, "7-Zip");
        assert!(idx.search("nope", 10).is_empty());
    }
}
