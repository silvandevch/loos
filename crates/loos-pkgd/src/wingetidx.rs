//! Winget source index (`Public/index.db` from `source.msix`).
//!
//! Microsoft distributes the Winget catalogue as an SQLite database inside an MSIX. The schema is
//! small: `ids`, `names`, `versions`, `pathparts` and `manifest`. This module turns it into a
//! searchable list of packages without reimplementing the Winget client.

use crate::sqlite::{Db, Value};
use core::cmp::Ordering;
use loos_winget::manifest::cmp_version;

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
    /// Packages by name (one per identifier).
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
        let mut seen = alloc::collections::BTreeMap::new();
        let mut apps: alloc::vec::Vec<App> = alloc::vec::Vec::new();
        for (_, cols) in manifests {
            let id = cols.get(1).and_then(Value::as_i64).and_then(|r| id_map.get(&r)).cloned().unwrap_or_default();
            if id.is_empty() {
                continue;
            }
            let name = cols.get(2).and_then(Value::as_i64).and_then(|r| name_map.get(&r)).cloned().unwrap_or_default();
            let version = cols.get(4).and_then(Value::as_i64).and_then(|r| ver_map.get(&r)).cloned().unwrap_or_default();
            // The index has every version there ever was; the newest is the app.
            let known = seen.get(&id).copied();
            if known.is_some_and(|i: usize| cmp_version(&version, &apps[i].version) != Ordering::Greater) {
                continue;
            }
            let path = cols.get(6).and_then(Value::as_i64).map(|r| manifest_path(&part_map, r)).unwrap_or_default();
            let app = App { id, name, version, path };
            match known {
                Some(i) => apps[i] = app,
                None => {
                    seen.insert(app.id.clone(), apps.len());
                    apps.push(app);
                }
            }
        }
        apps.sort_by_cached_key(|a| if a.name.is_empty() { a.id.to_lowercase() } else { a.name.to_lowercase() });
        Some(Self { apps })
    }

    /// Case-insensitive search over identifier and display name. What is called so comes first, then what begins so.
    /// `limit` of them from the `skip`th on. An empty query is everything, by name.
    pub fn search(&self, query: &str, skip: usize, limit: usize) -> alloc::vec::Vec<&App> {
        if query.is_empty() {
            return self.apps.iter().skip(skip).take(limit).collect();
        }
        let q = query.to_ascii_lowercase();
        let rank = |a: &App| {
            let (id, name) = (a.id.to_ascii_lowercase(), a.name.to_ascii_lowercase());
            let own = id.split_once('.').map_or(id.as_str(), |(_, n)| n);
            if name == q || own == q || id == q {
                Some(0)
            } else if name.starts_with(&q) || own.starts_with(&q) {
                Some(1)
            } else {
                (id.contains(&q) || name.contains(&q)).then_some(2)
            }
        };
        let mut found: alloc::vec::Vec<(u8, usize, &App)> = self.apps.iter().filter_map(|a| Some((rank(a)?, a.id.len(), a))).collect();
        found.sort_by_key(|f| (f.0, f.1));
        found.into_iter().skip(skip).take(limit).map(|f| f.2).collect()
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
        assert_eq!(idx.search("fire", 0, 10).len(), 1);
        assert_eq!(idx.search("7ZIP", 0, 10)[0].name, "7-Zip");
        assert!(idx.search("nope", 0, 10).is_empty());
        assert_eq!(idx.search("i", 0, 10)[0].id, "7zip.7zip", "nothing begins with it: the shorter one");
        assert_eq!((idx.search("", 1, 10).len(), idx.search("", 2, 10).len()), (1, 0));
    }
}
