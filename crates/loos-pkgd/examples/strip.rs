//! Takes the debug data out of all programs in a folder: `cargo run -p loos-pkgd --example strip -- from to`
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (mut before, mut after) = (0, 0);
    std::fs::create_dir_all(&a[2]).unwrap();
    for e in std::fs::read_dir(&a[1]).unwrap().flatten() {
        let Ok(f) = std::fs::read(e.path()) else { continue };
        let out = loos_pkgd::pe::strip(&f);
        before += f.len();
        after += out.as_ref().map_or(f.len(), Vec::len);
        std::fs::write(std::path::Path::new(&a[2]).join(e.file_name()), out.unwrap_or(f)).unwrap();
    }
    println!("{} MB -> {} MB", before >> 20, after >> 20);
}
