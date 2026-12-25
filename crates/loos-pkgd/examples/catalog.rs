// Live catalogue check: fetch from Snap, Flathub and Winget through `curl`.
//
//   cargo run -p loos-pkgd --example catalog -- snap firefox
//   cargo run -p loos-pkgd --example catalog -- flathub firefox
//   cargo run -p loos-pkgd --example catalog -- winget firefox
use loos_pkgd::{catalog, Error, Transport};
use std::process::Command;

struct Curl;

impl Transport for Curl {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        self.get_headers(url, max, &[])
    }
    fn get_headers(&mut self, url: &str, max: usize, headers: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        let mut c = Command::new("curl");
        c.args(["-fsSL", "--max-time", "60"]);
        for (k, v) in headers {
            c.arg("-H").arg(format!("{k}: {v}"));
        }
        let out = c.arg(url).output().map_err(|_| Error::Transport)?;
        if !out.status.success() || out.stdout.len() > max {
            return Err(Error::Transport);
        }
        Ok(out.stdout)
    }
}

fn main() {
    let mut a = std::env::args().skip(1);
    let source = a.next().unwrap_or_else(|| "snap".into());
    let q = a.next().unwrap_or_else(|| "firefox".into());
    let mut t = Curl;
    let apps = match source.as_str() {
        "snap" => catalog::snap_search(&mut t, &q, 10),
        "flathub" => catalog::flathub_search(&mut t, &q, 10),
        "winget" => catalog::winget_index(&mut t).map(|idx| catalog::winget_search(&idx, &q, 0, 10)),
        other => {
            eprintln!("unknown source {other} (snap|flathub|winget)");
            std::process::exit(2);
        }
    };
    match apps {
        Ok(apps) => {
            println!("{} results", apps.len());
            for a in apps {
                println!("  [{}] {} | {} | {} | {}", a.origin.label(), a.id, a.name, a.version, a.publisher);
            }
        }
        Err(e) => {
            eprintln!("error: {e:?}");
            std::process::exit(1);
        }
    }
}
