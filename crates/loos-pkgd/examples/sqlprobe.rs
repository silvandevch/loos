// Test helper: print table row counts from a SQLite file.
fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "/tmp/opencode/winget-src/Public/index.db".into());
    let data = std::fs::read(&path).unwrap();
    let db = loos_pkgd::sqlite::Db::open(&data).unwrap();
    for t in ["sqlite_master", "ids", "names", "versions", "manifest", "pathparts"] {
        match db.table(t) {
            Some(rows) => {
                println!("{t}: {} rows", rows.len());
                for (rid, cols) in rows.iter().take(2) {
                    let shown: Vec<String> = cols.iter().take(4).map(|c| format!("{c:?}")).collect();
                    println!("   {rid}: {}", shown.join(", "));
                }
            }
            None => println!("{t}: none"),
        }
    }
}
