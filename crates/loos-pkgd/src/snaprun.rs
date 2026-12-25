//! How a snap is started, from its `meta/snap.yaml`: what it needs from other snaps, what is shown where, its surroundings
//! and the programs that wrap it. What `snap run`, `snap-confine` and `snap-exec` do, without the confinement.
use alloc::collections::BTreeSet;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::{format, vec};
use loos_winget::yaml::{self, Value};

/// Folder of the snaps, as programs see it.
const SNAPS: &str = "/snap";
/// Answers a snap's `snapctl` calls: which of its plugs are connected. There is no snapd to ask.
pub const SNAPCTL: (&str, &str) = ("snap/.loos/snapctl", "#!/bin/sh\n# LoOS has no snapd: a snap's plugs are connected when it is installed.\ncase \"$1\" in\nis-connected) case \" $LOOS_SNAP_PLUGS \" in *\" $2 \"*) exit 0 ;; esac; exit 1 ;;\nesac\nexit 0\n");
/// Themes for every taste: a snap works with its own, and these are 76,000 files.
const OPTIONAL: [&str; 5] = ["gtk-2-themes", "gtk-3-themes", "icon-themes", "sound-themes", "kde-themes"];

/// What is installed.
pub trait Installed {
    /// The `meta/snap.yaml` of a snap.
    fn yaml(&self, snap: &str) -> Option<String>;
    /// There is a folder at this path (as programs see it).
    fn folder(&self, path: &str) -> bool;
}

/// How to start a snap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launcher {
    /// The script.
    pub script: String,
    /// Folders that have to be there.
    pub folders: Vec<String>,
    /// It has no window of its own.
    pub terminal: bool,
}

fn entries(v: Option<&Value>) -> &[(String, Value)] {
    match v {
        Some(Value::Map(m)) => m,
        _ => &[],
    }
}
fn texts(v: Option<&Value>) -> Vec<&str> {
    v.and_then(Value::as_seq).unwrap_or_default().iter().filter_map(Value::as_str).collect()
}
fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}
fn is_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// The content plugs of a snap: name, what is wanted, where it goes, who provides it.
fn plugs(y: &Value) -> Vec<(&str, &str, &str, &str)> {
    entries(y.get("plugs")).iter().filter_map(|(name, p)| {
        if text(p, "interface") != Some("content") || OPTIONAL.contains(&name.as_str()) {
            return None;
        }
        // Some name the slot too: `provider:slot`.
        let from = text(p, "default-provider")?.split(':').next()?;
        Some((name.as_str(), text(p, "content").unwrap_or(name), text(p, "target")?, from)).filter(|_| is_name(from))
    }).collect()
}

/// The snaps that `yaml` takes libraries from, besides its base.
pub fn providers(yaml: &str) -> Vec<String> {
    let Ok(y) = yaml::parse(yaml) else { return Vec::new() };
    let mut v: Vec<String> = plugs(&y).into_iter().map(|p| p.3.to_string()).collect();
    v.sort();
    v.dedup();
    v
}

/// A path of a snap's: `$SNAP/x`, `/x` or `x` in its folder; None for what is elsewhere or climbs out.
fn within(root: &str, p: &str) -> Option<String> {
    let p = p.strip_prefix("$SNAP").or_else(|| p.strip_prefix("${SNAP}")).unwrap_or(p);
    let p = p.trim_matches('/');
    if p.contains('$') || p.split('/').any(|s| s == "..") {
        return None;
    }
    Some(if p.is_empty() { root.into() } else { format!("{root}/{p}") })
}

/// What another snap provides under the name `content`: its folders, and whether each goes into the target under its name.
fn provided(y: &Value, snap: &str, content: &str) -> (Vec<String>, bool) {
    let root = format!("{SNAPS}/{snap}");
    let slot = entries(y.get("slots")).iter().find(|(n, s)| text(s, "interface") == Some("content") && text(s, "content").unwrap_or(n) == content);
    let Some((_, slot)) = slot else { return (Vec::new(), false) };
    let (list, named) = slot.get("source").map_or((slot.get("read"), false), |s| (s.get("read"), true));
    (texts(list).into_iter().filter_map(|p| within(&root, p)).collect(), named)
}

/// For double quotes in a shell script, where variables are to be filled in and nothing is to be run.
fn filled(s: &str) -> String {
    let mut out = String::new();
    let mut c = s.chars().peekable();
    while let Some(ch) = c.next() {
        if matches!(ch, '"' | '`' | '\\') || ch == '$' && c.peek() == Some(&'(') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}
fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// How to start revision `revision` of snap `name`; None if it has nothing to start.
pub fn launcher(name: &str, revision: i64, on: &dyn Installed) -> Option<Launcher> {
    let y = yaml::parse(&on.yaml(name)?).ok()?;
    let apps: Vec<&(String, Value)> = entries(y.get("apps")).iter().filter(|(_, a)| text(a, "command").is_some() && a.get("daemon").is_none()).collect();
    let (_, app) = apps.iter().find(|a| a.0 == name).or_else(|| apps.first())?;
    let root = format!("{SNAPS}/{name}");
    let base = match text(&y, "base") {
        Some("bare") => None,
        Some(b) => Some(b),
        None => Some("core"),
    }.filter(|b| is_name(b));

    // ---- what is shown where, in the order it is done
    let mut shown: Vec<(String, String)> = Vec::new();
    let mut folders = Vec::new();
    for d in ["usr", "bin", "sbin", "lib", "lib64"] {
        shown.extend(base.map(|b| (format!("{SNAPS}/{b}/{d}"), format!("/{d}"))).filter(|s| on.folder(&s.0)));
    }
    let mut connected: BTreeSet<&str> = texts(app.get("plugs")).into_iter().chain(entries(y.get("plugs")).iter().filter(|p| text(&p.1, "interface") != Some("content")).map(|p| p.0.as_str())).collect();
    connected.remove("gsettings"); // settings are the snap's own, in a file
    for (plug, content, target, from) in plugs(&y) {
        let (Some(there), Some(target)) = (on.yaml(from).and_then(|t| yaml::parse(&t).ok()), within(&root, target)) else { continue };
        let (list, named) = provided(&there, from, content);
        let list: Vec<String> = list.into_iter().filter(|p| on.folder(p)).collect();
        if !list.is_empty() {
            connected.insert(plug);
        }
        for (i, p) in list.into_iter().enumerate() {
            let to = if named { format!("{target}/{}", p.rsplit('/').next().unwrap_or("")) } else if i == 0 { target.clone() } else { format!("{target}-{}", i + 1) };
            folders.push(to.clone());
            shown.push((p, to));
        }
    }
    for (place, l) in entries(y.get("layout")) {
        let Some(from) = text(l, "bind").or_else(|| text(l, "symlink")).filter(|p| p.starts_with("$SNAP/")).and_then(|p| within(&root, p)) else { continue };
        if !place.starts_with('/') || place.contains(['$', ':']) || place.split('/').any(|s| s == "..") {
            continue;
        }
        // It may be in what another snap shows here.
        let real = shown.iter().rev().find_map(|(s, d)| Some(format!("{s}{}", from.strip_prefix(d.as_str()).filter(|r| r.starts_with('/'))?))).unwrap_or_else(|| from.clone());
        if on.folder(&real) {
            let in_base = ["/usr/", "/lib/", "/bin/", "/sbin/"].iter().any(|d| place.starts_with(d));
            folders.push(match base { Some(b) if in_base => format!("{SNAPS}/{b}{place}"), _ => place.clone() });
            shown.push((from, place.clone()));
        }
    }

    // ---- its surroundings
    let home = format!("/home/user/snap/{name}");
    let data = format!("/var/snap/{name}");
    folders.extend(["current", "common"].iter().flat_map(|d| [format!("{home}/{d}"), format!("{data}/{d}")]));
    let plugs_text = connected.iter().copied().collect::<Vec<_>>().join(" ");
    let libs = ["lib", "lib/x86_64-linux-gnu", "usr/lib", "usr/lib/x86_64-linux-gnu"].map(|d| format!("{root}/{d}")).join(":");
    let mut env: Vec<(String, String)> = [
        ("SNAP", root.as_str()), ("SNAP_NAME", name), ("SNAP_INSTANCE_NAME", name), ("SNAP_INSTANCE_KEY", ""), ("SNAP_VERSION", text(&y, "version").unwrap_or("0")), ("SNAP_REVISION", &revision.to_string()),
        ("SNAP_ARCH", "amd64"), ("SNAP_LIBRARY_PATH", ""), ("SNAP_REAL_HOME", "/home/user"), ("SNAP_USER_DATA", &format!("{home}/current")), ("SNAP_USER_COMMON", &format!("{home}/common")),
        ("SNAP_DATA", &format!("{data}/current")), ("SNAP_COMMON", &format!("{data}/common")), ("HOME", &format!("{home}/current")), ("XDG_RUNTIME_DIR", &format!("/run/user/1000/snap.{name}")),
        ("LOOS_SNAP_PLUGS", &plugs_text), ("LD_LIBRARY_PATH", &libs), ("PATH", &format!("{SNAPS}/.loos:/usr/sbin:/usr/bin:/sbin:/bin")),
    ].iter().map(|(k, v)| (k.to_string(), v.replace('$', ""))).collect();
    for (k, v) in entries(y.get("environment")).iter().chain(entries(app.get("environment"))) {
        if k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !k.starts_with(|c: char| c.is_ascii_digit()) {
            env.push((k.clone(), v.as_str().unwrap_or("").into()));
        }
    }

    // ---- the command
    let mut command: Vec<String> = Vec::new();
    for c in texts(app.get("command-chain")) {
        command.push(within(&root, c)?);
    }
    let mut words = text(app, "command")?.split_whitespace();
    command.push(within(&root, words.next()?)?);
    command.extend(words.map(String::from));
    let mut script = String::from("#!/bin/sh\n");
    for (k, v) in &env {
        script.push_str(&format!("export {k}=\"{}\"\n", filled(v)));
    }
    script.push_str("exec");
    if !shown.is_empty() {
        script.push_str(" /usr/bin/loos-bind");
        for (s, d) in &shown {
            script.push_str(&format!(" {}", quoted(&format!("{s}:{d}"))));
        }
        script.push_str(" --");
    }
    if base.is_some() {
        // Its own runtime folder, with the way to the desktop in it, as snapd's interfaces give it.
        script.push_str(" /bin/sh -c 'mkdir -p \"$XDG_RUNTIME_DIR\"; ln -sf ../wayland-0 \"$XDG_RUNTIME_DIR/wayland-0\"; exec \"$@\"' sh");
    }
    command.iter().for_each(|c| script.push_str(&format!(" {}", quoted(c))));
    script.push_str(" \"$@\"\n");
    let window = app.get("desktop").is_some() || ["wayland", "x11", "desktop", "unity7"].iter().any(|p| connected.contains(p));
    Some(Launcher { script, folders, terminal: !window })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Vec<(&'static str, &'static str)>, Vec<&'static str>);
    impl Installed for Fake {
        fn yaml(&self, snap: &str) -> Option<String> {
            self.0.iter().find(|s| s.0 == snap).map(|s| s.1.into())
        }
        fn folder(&self, path: &str) -> bool {
            self.1.contains(&path)
        }
    }
    const CALC: &str = include_str!("../tests/data/gnome-calculator.snap.yaml");
    const GNOME: &str = "name: gnome-46-2404\nslots:\n  gnome-46-2404:\n    interface: content\n    read:\n    - /\n";
    const MESA: &str = "name: mesa-2404\nslots:\n  gpu-2404:\n    interface: content\n    read:\n    - $SNAP\n    - $SNAP_DATA/kernel-gpu-2404\n";

    #[test]
    fn a_gnome_snap_gets_its_runtimes_wrappers_and_surroundings() {
        assert_eq!(providers(CALC), ["gnome-46-2404", "mesa-2404"]);
        let on = Fake(vec![("gnome-calculator", CALC), ("gnome-46-2404", GNOME), ("mesa-2404", MESA)], vec!["/snap/core24/usr", "/snap/core24/lib64", "/snap/gnome-46-2404", "/snap/mesa-2404", "/snap/mesa-2404/libdrm"]);
        let l = launcher("gnome-calculator", 972, &on).unwrap();
        let lines: Vec<&str> = l.script.lines().collect();
        assert!(lines.contains(&"export LD_LIBRARY_PATH=\"${SNAP_LIBRARY_PATH}${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}\"") && lines.contains(&"export GTK_USE_PORTAL=\"1\""), "{}", l.script);
        assert!(lines.iter().any(|x| x.starts_with("export LOOS_SNAP_PLUGS=\"desktop ") && x.contains(" gnome-46-2404 gpu-2404 ") && !x.contains("gsettings")), "{}", l.script);
        let last = lines.last().unwrap();
        assert_eq!(last.split(" -- ").next(), Some("exec /usr/bin/loos-bind '/snap/core24/usr:/usr' '/snap/core24/lib64:/lib64' '/snap/gnome-46-2404:/snap/gnome-calculator/gnome-platform' '/snap/mesa-2404:/snap/gnome-calculator/gpu-2404' '/snap/gnome-calculator/gpu-2404/libdrm:/usr/share/libdrm'"));
        assert!(last.ends_with(" sh '/snap/gnome-calculator/snap/command-chain/gpu-2404-wrapper' '/snap/gnome-calculator/snap/command-chain/desktop-launch' '/snap/gnome-calculator/usr/bin/gnome-calculator' \"$@\""));
        assert!(!l.terminal && l.folders.contains(&"/snap/core24/usr/share/libdrm".to_string()) && l.folders.contains(&"/home/user/snap/gnome-calculator/current".to_string()));
    }

    #[test]
    fn themes_go_in_by_name_and_plain_snaps_stay_plain() {
        let app = "name: a\nbase: bare\napps:\n  srv:\n    command: srv\n    daemon: simple\n  a:\n    command: bin/a --x '$(id)'\nenvironment:\n  X: $(id) `id` \"q\" $SNAP\nplugs:\n  t:\n    interface: content\n    content: themes\n    target: $SNAP/data\n    default-provider: th:slot\n  bad:\n    interface: content\n    target: $SNAP/../b\n    default-provider: th\n";
        let th = "name: th\nslots:\n  slot:\n    interface: content\n    content: themes\n    source:\n      read:\n      - $SNAP/share/One\n      - $SNAP/share/Two\n";
        let l = launcher("a", 1, &Fake(vec![("a", app), ("th", th)], vec!["/snap/th/share/One", "/snap/th/share/Two"])).unwrap();
        assert!(l.script.contains("export X=\"\\$(id) \\`id\\` \\\"q\\\" $SNAP\"\n"), "{}", l.script);
        assert!(l.script.ends_with("exec /usr/bin/loos-bind '/snap/th/share/One:/snap/a/data/One' '/snap/th/share/Two:/snap/a/data/Two' -- '/snap/a/bin/a' '--x' ''\\''$(id)'\\''' \"$@\"\n"), "{}", l.script);
        assert!(l.terminal);
        assert_eq!(launcher("th", 1, &Fake(vec![("th", th)], vec![])), None);
    }
}
