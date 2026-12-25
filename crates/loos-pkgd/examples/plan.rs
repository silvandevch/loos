//! What installing a package from Ubuntu and WineHQ comes to: `cargo run -p loos-pkgd --example plan -- wine-stable`
use loos_pkgd::{Error, Service, Source, Transport};
struct Curl;
impl Transport for Curl {
    fn get(&mut self, url: &str, _max: usize) -> Result<Vec<u8>, Error> {
        let out = std::process::Command::new("curl").args(["-sfL", "-m", "100", url]).output().map_err(|_| Error::Transport)?;
        if out.status.success() { Ok(out.stdout) } else { Err(Error::Transport) }
    }
}
fn main() {
    let mut s = Service::new(vec![Source::ubuntu("noble"), Source::winehq("noble", "amd64"), Source::winehq("noble", "i386")]);
    println!("{:?}", s.refresh(&mut Curl, 0));
    for name in std::env::args().skip(1) {
        println!("{name}: {:?}", s.find(&name).map(|e| (&e.version, &e.depends)));
        match s.plan(&name) {
            Ok(l) => println!("{} packages, {} MB: {}", l.len(), l.iter().filter_map(|n| s.find(n)).map(|e| e.size).sum::<u64>() >> 20, l.join(" ")),
            Err(e) => println!("{e:?}"),
        }
    }
}
