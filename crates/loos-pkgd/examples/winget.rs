// Test helper: parse a Winget `index.db` and search it.
use std::time::Instant;

fn main() {
    let mut a = std::env::args().skip(1);
    let path = a.next().unwrap_or_else(|| "/tmp/opencode/winget-src/Public/index.db".into());
    let q = a.next().unwrap_or_else(|| "firefox".into());
    let data = std::fs::read(&path).expect("read index.db");
    let t = Instant::now();
    let idx = loos_pkgd::wingetidx::Index::parse(&data).expect("parse");
    println!("{} packages in {:?}", idx.apps.len(), t.elapsed());
    let t = Instant::now();
    let hits = idx.search(&q, 0, 10);
    println!("{} hits for {q:?} in {:?}:", hits.len(), t.elapsed());
    for h in hits {
        println!("  {} | {} | {}", h.id, h.name, h.version);
    }
}
