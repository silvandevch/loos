//! Turns crates into modules. Every crate is compiled once, in one Cargo run, so that types and symbols agree between
//! the kernel and all modules; then each module is linked as a shared object from the crates that are its own.
//!
//! Whose copy of a crate a module uses:
//! - [`KERNEL`] crates: the kernel's. Their symbols end up in the kernel's table (`ksyms.S`), which therefore holds
//!   exactly what the modules need.
//! - a module it depends on, and that module's `exports` crates: that module's.
//! - everything else (including `core` and `alloc`): its own copy, trimmed to what it uses.
use crate::signer::Signer;
use crate::{read, root, run, write, Result};
use loos_pkgd::json::{self, Value};
use loos_security::hash::Sha256;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Crates with state the whole system shares, and the kernel itself.
const KERNEL: [&str; 3] = ["loos-kffi", "loos-security", "loos-khal"];
const TARGET: &str = "x86_64-unknown-none";
/// Marks a module crate; the rest of the name is the module's.
const PREFIX: &str = "lkm-";

struct Module {
    krate: String,
    name: String,
    version: String,
    meta: BTreeMap<String, String>,
    /// Modules it needs, in loading order.
    depends: Vec<String>,
}

struct Packages {
    /// Package name to the names of the packages it uses, itself included.
    closure: HashMap<String, BTreeSet<String>>,
    modules: Vec<Module>,
}

fn cargo() -> Command {
    let mut c = Command::new("cargo");
    match std::env::var("LOOS_RUST_TOOLCHAIN") {
        Ok(t) if t.is_empty() => {}
        Ok(t) => drop(c.arg(t)),
        Err(_) => drop(c.arg("+1.97.1")),
    }
    c.env_remove("CARGO_TARGET_DIR").env_remove("RUSTFLAGS").current_dir(root().join("crates"));
    c
}

fn text(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").into()
}
fn items(v: Option<&Value>) -> &[Value] {
    v.and_then(Value::as_arr).unwrap_or(&[])
}

fn packages() -> Result<Packages> {
    let out = run(cargo().args(["metadata", "--offline", "--format-version", "1", "--filter-platform", TARGET]))?;
    let m = std::str::from_utf8(&out).ok().and_then(json::parse).ok_or("cannot read cargo's metadata")?;
    let names: HashMap<String, String> = items(m.get("packages")).iter().map(|p| (text(p.get("id")), text(p.get("name")))).collect();
    let mut uses: HashMap<String, Vec<String>> = HashMap::new();
    for n in items(m.get("resolve").and_then(|r| r.get("nodes"))) {
        // Only what is linked: `kind` is null for ordinary dependencies.
        let normal = items(n.get("deps")).iter().filter(|d| items(d.get("dep_kinds")).iter().any(|k| k.get("kind") == Some(&Value::Null)));
        uses.insert(names[&text(n.get("id"))].clone(), normal.map(|d| names[&text(d.get("pkg"))].clone()).collect());
    }
    let closure = uses.keys().map(|k| {
        let (mut seen, mut todo) = (BTreeSet::new(), vec![k.clone()]);
        while let Some(n) = todo.pop() {
            if seen.insert(n.clone()) {
                todo.extend(uses.get(&n).into_iter().flatten().cloned());
            }
        }
        (k.clone(), seen)
    }).collect::<HashMap<_, _>>();
    let mut modules: Vec<Module> = items(m.get("packages")).iter().filter_map(|p| {
        let krate = text(p.get("name"));
        let Value::Obj(meta) = p.get("metadata")?.get("module")? else { return None };
        let meta = meta.iter().map(|(k, v)| (k.clone(), text(Some(v)))).collect();
        Some(Module { name: krate.strip_prefix(PREFIX)?.into(), version: text(p.get("version")), krate, meta, depends: Vec::new() })
    }).collect();
    // A module that others need comes before them.
    let deps_of = |k: &str| closure[k].iter().filter(|d| *d != k && d.starts_with(PREFIX)).cloned().collect::<Vec<_>>();
    modules.sort_by_key(|m| (deps_of(&m.krate).len(), m.name.clone()));
    let order: Vec<String> = modules.iter().map(|m| m.krate.clone()).collect();
    for m in &mut modules {
        let d = deps_of(&m.krate);
        m.depends = order.iter().filter(|o| d.contains(o)).map(|o| o[PREFIX.len()..].into()).collect();
    }
    Ok(Packages { closure, modules })
}

/// Compiles the kernel crate and all modules. Returns the kernel's static library and each package's `.rlib`.
fn compile(modules: &[Module], signer: &Signer) -> Result<(PathBuf, HashMap<String, PathBuf>)> {
    let target = std::env::var("CARGO_TARGET_DIR").or_else(|_| std::env::var("LOOS_RUST_TARGET")).unwrap_or_else(|_| "/tmp/opencode/loos-target".into());
    let mut c = cargo();
    c.args(["build", "--profile", "kernel", "--offline", "--target", TARGET, "--message-format", "json-render-diagnostics", "-q", "--target-dir", &target, "-p", KERNEL[0]]);
    for m in modules {
        c.args(["-p", &m.krate]);
    }
    match &signer.root {
        Some(r) => c.env("LOOS_ROOT_DER", r),
        None => c.env_remove("LOOS_ROOT_DER"),
    };
    let out = run(&mut c)?;
    let (mut kernel, mut rlibs) = (None, HashMap::new());
    for line in String::from_utf8_lossy(&out).lines() {
        let Some(m) = json::parse(line).filter(|m| text(m.get("reason")) == "compiler-artifact") else { continue };
        // `path+file:///.../loos-net#0.1.3` or `...#name@version`
        let id = text(m.get("package_id"));
        let (path, tail) = id.rsplit_once('#').unwrap_or((&id, ""));
        let name = tail.split_once('@').map_or_else(|| text(m.get("manifest_path")), |(n, _)| n.into());
        let name = if tail.contains('@') { name } else { package_name(Path::new(&name)).unwrap_or_else(|| path.rsplit('/').next().unwrap_or("").into()) };
        for f in items(m.get("filenames")).iter().filter_map(Value::as_str) {
            if f.ends_with(".rlib") && f.contains(TARGET) {
                rlibs.insert(name.clone(), f.into());
            } else if f.ends_with("libloos_kffi.a") {
                kernel = Some(PathBuf::from(f));
            }
        }
    }
    Ok((kernel.ok_or("cargo built no kernel library")?, rlibs))
}

fn package_name(manifest: &Path) -> Option<String> {
    let t = std::fs::read_to_string(manifest).ok()?;
    t.lines().find_map(|l| l.strip_prefix("name = \"")?.strip_suffix('"')).map(Into::into)
}

/// `core`, `alloc` and `compiler_builtins`.
fn sysroot() -> Result<Vec<PathBuf>> {
    let mut c = Command::new("rustc");
    match std::env::var("LOOS_RUST_TOOLCHAIN") {
        Ok(t) if t.is_empty() => {}
        Ok(t) => drop(c.arg(t)),
        Err(_) => drop(c.arg("+1.97.1")),
    }
    let out = run(c.args(["--print", "sysroot"]))?;
    let lib = Path::new(String::from_utf8_lossy(&out).trim()).join("lib/rustlib").join(TARGET).join("lib");
    let wanted = ["libcore-", "liballoc-", "libcompiler_builtins-"];
    let files = std::fs::read_dir(&lib).map_err(|e| format!("{}: {e} (rustup target add {TARGET})", lib.display()))?;
    let v: Vec<_> = files.flatten().map(|e| e.path()).filter(|p| {
        let n = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
        n.ends_with(".rlib") && wanted.iter().any(|w| n.starts_with(w))
    }).collect();
    if v.len() == wanted.len() { Ok(v) } else { Err(format!("{}: incomplete", lib.display())) }
}

fn symbols(file: &Path, args: &[&str]) -> Result<BTreeSet<String>> {
    // `nm` complains about the metadata member of a Rust library; its symbols are still listed.
    let out = Command::new("nm").args(args).args(["--format=just-symbols"]).arg(file).output().map_err(|e| format!("nm: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.is_empty() && !l.ends_with(':')).map(Into::into).collect())
}

/// The kernel's symbol table: name, length, address of each, sorted by name, and the interface's identity.
fn table(names: &BTreeSet<String>, abi: &str) -> String {
    let mut s = String::from("/* Generated by crates/loos-modtool: what loadable modules use of the kernel. */\n.section .rodata.loos_ksyms, \"a\"\n");
    s += &format!(".globl loos_kernel_abi\nloos_kernel_abi: .ascii \"{abi}\"\n.balign 8\n.globl loos_ksym_count\nloos_ksym_count: .quad {}\n", names.len());
    s += ".section .data.rel.ro.loos_ksyms, \"aw\"\n.balign 8\n.globl loos_ksyms\nloos_ksyms:\n";
    for (i, n) in names.iter().enumerate() {
        s += &format!(".quad .Ln{i}, {}, {n}\n", n.len());
    }
    s += ".section .rodata.loos_ksyms\n";
    for (i, n) in names.iter().enumerate() {
        s += &format!(".Ln{i}: .ascii \"{n}\"\n");
    }
    s + ".section .note.GNU-stack, \"\", @progbits\n"
}

pub fn build(out: &Path) -> Result<()> {
    let signer = Signer::new()?;
    let p = packages()?;
    let (library, rlibs) = compile(&p.modules, &signer)?;
    let sysroot = sysroot()?;
    let lib = |c: &String| rlibs.get(c).ok_or_else(|| format!("cargo built no library for {c}"));
    // What a module offers to those that depend on it.
    let offered = |m: &Module| -> BTreeSet<String> {
        let extra = m.meta.get("exports").map(String::as_str).unwrap_or("");
        extra.split_whitespace().map(Into::into).chain([m.krate.clone()]).collect()
    };

    // The interface is everything a module can see of the kernel and of other modules.
    let mut visible: BTreeSet<String> = p.closure[KERNEL[0]].clone();
    for m in &p.modules {
        if p.modules.iter().any(|o| o.depends.contains(&m.name)) {
            visible.extend(offered(m));
        }
    }
    let mut h = Sha256::new();
    for c in &visible {
        h.update(c.as_bytes());
        h.update(&read(lib(c)?)?);
    }
    let abi: String = h.finish()[..8].iter().map(|b| format!("{b:02x}")).collect();

    let dir = out.join("modules");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut needed: HashMap<String, BTreeSet<String>> = HashMap::new(); // of each module, by others
    let mut kernel = BTreeSet::new();
    let mut manifests = String::new();
    // Dependents first: they say what the modules they need must offer.
    for m in p.modules.iter().rev() {
        let needs: Vec<&Module> = p.modules.iter().filter(|o| m.depends.contains(&o.name)).collect();
        let foreign: BTreeSet<String> = needs.iter().flat_map(|d| offered(d)).chain(KERNEL.map(Into::into)).collect();
        // What only the kernel or a foreign crate uses is not linked: nothing asks for it.
        let own: Vec<&PathBuf> = p.closure[&m.krate].iter().filter(|c| !foreign.contains(*c)).map(lib).collect::<Result<_>>()?;
        let (object, script) = (dir.join(format!("{}.so", m.name)), dir.join(format!("{}.map", m.name)));
        let exports = needed.remove(&m.name).unwrap_or_default();
        write(&script, format!("{{ global: loos_module; {} local: *; }};", exports.iter().map(|e| format!("{e}; ")).collect::<String>()).as_bytes())?;
        let mut ld = Command::new("ld");
        ld.args(["-m", "elf_x86_64", "-shared", "-Bsymbolic", "--gc-sections", "--hash-style=sysv", "-z", "separate-code", "-z", "max-page-size=4096", "-z", "noexecstack", "-z", "norelro", "-s"]);
        ld.args(["--undefined=loos_module"]).args(exports.iter().map(|e| format!("--undefined={e}")));
        ld.arg("--version-script").arg(&script).arg("-o").arg(&object).arg("--start-group").args(&own).args(&sysroot).arg("--end-group");
        run(&mut ld).map_err(|e| format!("module {}: {e}", m.name))?;

        for s in symbols(&object, &["-D", "--undefined-only"])? {
            let mut from = None;
            for d in &needs {
                for c in offered(d) {
                    if defines(lib(&c)?, &s)? {
                        from = Some(d.name.clone());
                    }
                }
            }
            match from {
                Some(d) => drop(needed.entry(d).or_default().insert(s)),
                None => drop(kernel.insert(s)),
            }
        }
        let get = |k: &str| m.meta.get(k).map(String::as_str).unwrap_or("");
        let manifest = format!(
            "name={}\nversion={}\nkind={}\nabout={}\nabi={abi}\ndepends={}\nload={}\npci={}\n",
            m.name, m.version, get("kind"), get("about"), m.depends.join(" "), get("load"), get("pci")
        );
        let (text, file) = (dir.join(format!("{}.manifest", m.name)), dir.join(format!("{}.lkm", m.name)));
        write(&text, manifest.as_bytes())?;
        run(Command::new("objcopy").arg("--add-section").arg(format!(".loos.manifest={}", text.display())).arg(&object).arg(&file))?;
        // A sample is not part of the system: it stays unsigned, for `loos module load --unsigned`.
        if get("sample") == "" {
            write(&file, &signer.sign(&read(&file)?)?)?;
        }
        for f in [&object, &script, &text] {
            let _ = std::fs::remove_file(f);
        }
        let kind = if get("sample") == "" { get("kind") } else { "sample" };
        manifests = format!("{} {kind} {}\n{manifests}", m.name, get("load"));
    }
    write(&out.join("modules.txt"), manifests.as_bytes())?;
    write(&out.join("abi.txt"), abi.as_bytes())?;
    write(&out.join("ksyms.S"), table(&kernel, &abi).as_bytes())?;
    println!("{}", library.display());
    Ok(())
}

/// Whether a library defines a symbol; each library is read once.
fn defines(lib: &Path, symbol: &str) -> Result<bool> {
    use std::cell::RefCell;
    thread_local!(static SEEN: RefCell<HashMap<PathBuf, BTreeSet<String>>> = RefCell::new(HashMap::new()));
    SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if !s.contains_key(lib) {
            s.insert(lib.into(), symbols(lib, &["--defined-only", "--extern-only"])?);
        }
        Ok(s[lib].contains(symbol))
    })
}
