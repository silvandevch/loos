//! Builds what `boot/build-kernel.sh` cannot: the kernel's loadable modules and the volume they are installed from.
//!
//! ```text
//! loos-modtool build OUT                        compile the kernel crate and every module, link and sign the modules
//!                                               (OUT/modules/*.lkm), write OUT/ksyms.S, print the kernel library's path
//! loos-modtool pack OUT                         OUT/root.img (see crates/kffi/src/ramdisk.rs) from OUT/modules
//! loos-modtool sign IN OUT                      sign any file with this build's key
//! loos-modtool mkfs IMAGE UUID                  an empty btrfs volume in an existing file
//! loos-modtool put IMAGE PATH FILE              copies a file onto the btrfs volume in an image
//! ```
//!
//! **Signing.** With `LOOS_SIGN_KEY` (PEM) and `LOOS_SIGN_CERTS` (DER files separated by `:`, signer first) modules are
//! signed for the pinned LoOS root, or the one in `LOOS_ROOT_DER`. Without them this checkout gets a key and root of its
//! own (`build/dev-signing`, made once, never committed) and the kernel pins that root: a development build trusts only
//! itself, and a release needs the release key.
mod link;
mod pack;
mod signer;

use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, String>;

/// The repository.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("the checkout this tool was built in")
}

/// Runs a program and returns what it prints.
fn run(c: &mut Command) -> Result<Vec<u8>> {
    let name = c.get_program().to_string_lossy().into_owned();
    let out = c.stderr(std::process::Stdio::inherit()).output().map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() { Ok(out.stdout) } else { Err(format!("{name} failed ({})", out.status)) }
}
fn read(p: &Path) -> Result<Vec<u8>> {
    std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))
}
fn write(p: &Path, data: &[u8]) -> Result<()> {
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    std::fs::write(p, data).map_err(|e| format!("{}: {e}", p.display()))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match words[..] {
        ["build", out] => link::build(Path::new(out)),
        ["pack", out] => pack::pack(Path::new(out)),
        ["bridge", out, loader] => pack::bridge(Path::new(out), Path::new(loader)),
        ["sign", from, to] => signer::Signer::new().and_then(|s| write(Path::new(to), &s.sign(&read(Path::new(from))?)?)),
        ["put", image, path, from] => pack::put_file(Path::new(image), path, Path::new(from)),
        ["mkfs", image, uuid] => pack::mkfs(Path::new(image), uuid),
        _ => Err("usage: loos-modtool build OUT | pack OUT | bridge OUT LOADER | sign IN OUT | mkfs IMAGE UUID | put IMAGE PATH FILE".into()),
    };
    if let Err(e) = done {
        eprintln!("loos-modtool: {e}");
        std::process::exit(1);
    }
}
