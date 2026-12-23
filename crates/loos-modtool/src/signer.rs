//! Signs modules with `openssl` (the key never enters this process) and checks the result as the kernel will.
use crate::{read, root, run, write, Result};
use loos_security::codesign::{attach_signature, signed_message, Policy};
use loos_security::hash::sha256;
use loos_security::x509::RootStore;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Signer {
    key: PathBuf,
    chain: Vec<Vec<u8>>,
    policy: Policy,
    time: u64,
    /// The root the kernel must pin, if not the production one.
    pub root: Option<PathBuf>,
}

fn openssl(args: &[&str]) -> Result<()> {
    run(Command::new("openssl").args(args).stderr(Stdio::null())).map(drop)
}

/// This checkout's own root and signer, made on first use.
fn dev_keys() -> Result<PathBuf> {
    let dir = root().join("build/dev-signing");
    if dir.join("signer.der").is_file() {
        return Ok(dir);
    }
    let tmp = root().join(format!("build/dev-signing.{}", std::process::id()));
    std::fs::create_dir_all(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let f = |n: &str| tmp.join(n).to_string_lossy().into_owned();
    write(&tmp.join("root.ext"), b"basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n")?;
    write(&tmp.join("signer.ext"), b"basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=codeSigning\n")?;
    for (name, cn) in [("root", "LoOS Development Root (this checkout only)"), ("signer", "LoOS Development Signer")] {
        openssl(&["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out", &f(&format!("{name}.key"))])?;
        openssl(&["req", "-new", "-key", &f(&format!("{name}.key")), "-subj", &format!("/O=LoOS/CN={cn}"), "-out", &f(&format!("{name}.csr"))])?;
    }
    openssl(&["x509", "-req", "-in", &f("root.csr"), "-signkey", &f("root.key"), "-days", "3650", "-sha256", "-extfile", &f("root.ext"), "-outform", "DER", "-out", &f("root.der")])?;
    openssl(&["x509", "-req", "-in", &f("signer.csr"), "-CA", &f("root.der"), "-CAform", "DER", "-CAkey", &f("root.key"), "-set_serial", "2", "-days", "3650", "-sha256",
        "-extfile", &f("signer.ext"), "-outform", "DER", "-out", &f("signer.der")])?;
    // Whole or not at all; another build may have been faster.
    if std::fs::rename(&tmp, &dir).is_err() {
        let _ = std::fs::remove_dir_all(&tmp);
    }
    eprintln!("loos-modtool: made a development signing key for this checkout in {}", dir.display());
    Ok(dir)
}

impl Signer {
    pub fn new() -> Result<Self> {
        let var = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
        let (key, certs, root_der): (PathBuf, Vec<PathBuf>, Option<PathBuf>) = match (var("LOOS_SIGN_KEY"), var("LOOS_SIGN_CERTS")) {
            (Some(k), Some(c)) => (k.into(), c.split(':').map(Into::into).collect(), var("LOOS_ROOT_DER").map(Into::into)),
            (None, None) => {
                if var("LOOS_ROOT_DER").is_some() {
                    return Err("LOOS_ROOT_DER pins a root, but there is no key for it: set LOOS_SIGN_KEY and LOOS_SIGN_CERTS too".into());
                }
                let d = dev_keys()?;
                (d.join("signer.key"), vec![d.join("signer.der")], Some(d.join("root.der")))
            }
            _ => return Err("LOOS_SIGN_KEY and LOOS_SIGN_CERTS belong together".into()),
        };
        let pinned = root_der.clone().unwrap_or_else(|| root().join("certs/loos-release-root.der"));
        let mut store = RootStore::new();
        store.add_root(&read(&pinned)?).map_err(|e| format!("{}: not a root certificate ({e:?})", pinned.display()))?;
        let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs();
        let chain = certs.iter().map(|c| read(c)).collect::<Result<_>>()?;
        let root = root_der.map(|r| r.canonicalize().map_err(|e| format!("{}: {e}", r.display()))).transpose()?;
        Ok(Signer { key, chain, policy: Policy::new(store), time, root })
    }

    pub fn sign(&self, image: &[u8]) -> Result<Vec<u8>> {
        let mut c = Command::new("openssl");
        c.args(["pkeyutl", "-sign", "-pkeyopt", "digest:sha256", "-inkey"]).arg::<&Path>(&self.key);
        if let Ok(p) = std::env::var("LOOS_SIGN_PASSIN") {
            c.args(["-passin", &p]);
        }
        let mut p = c.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| format!("openssl: {e}"))?;
        p.stdin.take().expect("piped").write_all(&sha256(&signed_message(image, self.time))).map_err(|e| format!("openssl: {e}"))?;
        let out = p.wait_with_output().map_err(|e| format!("openssl: {e}"))?;
        if !out.status.success() {
            return Err(format!("cannot sign with {}", self.key.display()));
        }
        let chain: Vec<&[u8]> = self.chain.iter().map(Vec::as_slice).collect();
        let signed = attach_signature(image, &chain, self.time, &out.stdout);
        // Better here than at the next start of a machine.
        self.policy.verify(&signed, self.time as i64).map_err(|e| format!("the signature does not verify against the pinned root ({e:?}): wrong key or certificates"))?;
        Ok(signed)
    }
}
