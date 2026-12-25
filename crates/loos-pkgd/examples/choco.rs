//! How many of Chocolatey's most popular packages can be installed, and why not the others:
//! `cargo run -p loos-pkgd --example choco -- [pages of 40] [ids...]`
use loos_pkgd::{chocolatey, Error, Transport};
struct Curl;
impl Transport for Curl {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        let out = std::process::Command::new("curl").args(["-sfL", "-m", "100", "-A", "LoOS-Package/1.0", "--max-filesize", &max.to_string(), url]).output().map_err(|_| Error::Transport)?;
        if out.status.success() { Ok(out.stdout) } else { Err(Error::Transport) }
    }
}
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let pages: usize = a.first().and_then(|n| n.parse().ok()).unwrap_or(1);
    let mut ids: Vec<String> = a.iter().skip(1).cloned().collect();
    for p in 0..pages {
        ids.extend(chocolatey::list(&mut Curl, "", p, 40).expect("the list").into_iter().map(|a| a.id));
    }
    let next = std::sync::Mutex::new(ids.iter());
    let ok = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| for _ in 0..6 {
        s.spawn(|| loop {
            let Some(id) = next.lock().unwrap().next() else { return };
            match chocolatey::plan(&mut Curl, id) {
                Ok(p) => {
                    ok.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    println!("ok   {id}: {} {} | {} {} {} | {:?}", p.title, p.version, p.installer.kind, if p.data.is_empty() { p.installer.url.as_str() } else { "inside" }, p.installer.program.unwrap_or_default(), p.installer.silent);
                }
                Err(e) => println!("no   {id}: {e:?}"),
            }
        });
    });
    println!("{} of {}", ok.into_inner(), ids.len());
}
