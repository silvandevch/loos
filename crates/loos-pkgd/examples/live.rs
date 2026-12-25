//! Asks the Store's live sources the way the Store does, with `curl` as the network: does each still answer, and is the
//! answer understood? `cargo run -p loos-pkgd --example live [search word]`
use loos_pkgd::{catalog, snapstore, Error, Transport};
use std::process::Command;

struct Curl;
impl Transport for Curl {
    fn get(&mut self, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        self.get_headers(url, max, &[])
    }
    fn get_headers(&mut self, url: &str, max: usize, headers: &[(&str, &str)]) -> Result<Vec<u8>, Error> {
        let mut c = Command::new("curl");
        c.args(["-sfL", "-m", "60", "-A", "LoOS-Package/1.0"]);
        for (k, v) in headers {
            c.arg("-H").arg(format!("{k}: {v}"));
        }
        self.run(c, url, max)
    }
    fn post_json(&mut self, url: &str, max: usize, json: &str) -> Result<Vec<u8>, Error> {
        let mut c = Command::new("curl");
        c.args(["-sfL", "-m", "60", "-A", "LoOS-Package/1.0", "-H", "Content-Type: application/json", "--data-raw", json]);
        self.run(c, url, max)
    }
}
impl Curl {
    fn run(&mut self, mut c: Command, url: &str, max: usize) -> Result<Vec<u8>, Error> {
        let out = c.arg(url).output().map_err(|_| Error::Transport)?;
        if !out.status.success() {
            return Err(Error::Transport);
        }
        if out.stdout.len() > max { Err(Error::TooLarge) } else { Ok(out.stdout) }
    }
}

fn show(what: &str, r: Result<Vec<catalog::RemoteApp>, Error>) -> bool {
    match r {
        Ok(l) if !l.is_empty() => {
            println!("ok   {what}: {}, {}", l.len(), l.iter().take(4).map(|a| format!("{} {} ({})", a.name, a.version, a.publisher)).collect::<Vec<_>>().join("; "));
            true
        }
        r => {
            println!("FAIL {what}: {:?}", r.map(|l| l.len()));
            false
        }
    }
}

fn main() {
    let word = std::env::args().nth(1).unwrap_or_else(|| "calculator".into());
    let t = &mut Curl;
    let mut ok = show("snap, featured", catalog::snap_browse(t, None, 0).map(Option::unwrap_or_default));
    ok &= show("snap, search", catalog::snap_search(t, &word, 120));
    ok &= show("flathub, popular", catalog::flathub_browse(t, None, 0, 60));
    ok &= show("flathub, search", catalog::flathub_search(t, &word, 24));
    for name in ["hello-world", "gnome-calculator", "core22"] {
        let r = snapstore::fetch_info(name, t);
        ok &= r.is_ok();
        println!("{} snap {name}: {:?}", if r.is_ok() { "ok  " } else { "FAIL" }, r.map(|i| (i.version, i.revision, i.size)));
    }
    ok &= show("chocolatey, popular", loos_pkgd::chocolatey::list(t, "", 0, 40));
    ok &= show("chocolatey, search", loos_pkgd::chocolatey::list(t, &word, 0, 40));
    ok &= show("snap, games", catalog::snap_browse(t, Some("games"), 0).map(Option::unwrap_or_default));
    ok &= show("flathub, games", catalog::flathub_browse(t, Some("games"), 1, 60));
    match catalog::winget_index(t) {
        Ok(i) => {
            ok &= show("winget, search", Ok(catalog::winget_search(&i, &word, 0, 24)));
            ok &= show("winget, everything", Ok(catalog::winget_search(&i, "", 0, 100_000)));
            for id in ["7zip.7zip", "Notepad++.Notepad++", "SumatraPDF.SumatraPDF", "BurntSushi.ripgrep.MSVC", "VideoLAN.VLC", "Microsoft.WindowsTerminal"] {
                let Some(a) = i.apps.iter().find(|a| a.id == id) else { println!("FAIL winget {id}: not in the index"); ok = false; continue };
                let r = catalog::winget_installers(t, a);
                let one = r.as_ref().ok().and_then(|l| catalog::choose_winget_installer(l)).cloned();
                ok &= one.is_some();
                println!("{} winget {id}: {one:?}{}", if one.is_some() { "ok  " } else { "FAIL" }, r.err().map_or(String::new(), |e| format!(" {e:?}")));
            }
        }
        Err(e) => { println!("FAIL winget index: {e:?}"); ok = false }
    }
    std::process::exit(i32::from(!ok));
}
