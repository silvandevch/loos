//! What a Chocolatey package's install script says: which file it installs, from where, and with which switches.
//!
//! The scripts are PowerShell, but nearly all of them fill in a table and call one of Chocolatey's helpers with it. This reads
//! the part of the language they use for that, and *runs nothing*: a command that is not one of those helpers has no effect,
//! and what depends on its result is [`Val::Unknown`]. A package whose address, checksum or switches are unknown is refused.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Stands for the folder the package is unpacked to.
const PKG: &str = "C:\\loos-package";
/// Expressions and blocks in each other: more than this is no install script, and a kernel thread's stack is small.
const DEPTH: u32 = 14;
/// Brackets in each other, which only have to be counted.
const BRACKETS: u32 = 64;

/// What a script installs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Install {
    /// `exe`, `msi`, `zip` ... in lower case.
    pub kind: String,
    /// Where it is, or empty if the package has it.
    pub url: String,
    /// The file in the package, with forward slashes.
    pub file: String,
    /// Checksum in hex, and which it is (`sha256`).
    pub sum: String,
    pub sum_type: String,
    /// Switches for an installation without questions.
    pub silent: String,
}

/// The package a script belongs to.
pub struct Package<'a> {
    pub id: &'a str,
    pub version: &'a str,
    pub title: &'a str,
    /// The script's own path in the package, and all files of it.
    pub script: &'a str,
    pub files: &'a [&'a str],
}

/// Finds out what `script` installs. `Err` says why that is not to be had.
pub fn read(script: &str, package: &Package<'_>) -> Result<Install, &'static str> {
    let script = script.trim_start_matches('\u{feff}');
    // First as if nothing were installed that a script asks for; then the other way round.
    let mut why = "its script does not say what it installs";
    for doubt in [false, true] {
        let mut m = Machine { package, vars: Vec::new(), fetched: Vec::new(), found: None, stopped: false, doubt };
        m.run(script, 0);
        match m.found {
            Some(Ok(i)) => return Ok(i),
            Some(Err(e)) => why = e,
            None => {}
        }
    }
    Err(why)
}

#[derive(Clone, Debug, PartialEq)]
enum Val {
    Null,
    Bool(bool),
    Str(String),
    List(Vec<Val>),
    /// Keys in lower case.
    Map(Vec<(String, Val)>),
    Unknown,
}
impl Val {
    fn text(&self) -> Option<String> {
        Some(match self {
            Val::Null => String::new(),
            Val::Bool(b) => if *b { "True" } else { "False" }.into(),
            Val::Str(s) => s.clone(),
            Val::List(l) => l.iter().map(Val::text).collect::<Option<Vec<_>>>()?.join(" "),
            Val::Map(_) | Val::Unknown => return None,
        })
    }
    /// As a condition; `None`: nobody knows.
    fn truth(&self) -> Option<bool> {
        Some(match self {
            Val::Null => false,
            Val::Bool(b) => *b,
            Val::Str(s) => !s.is_empty(),
            Val::List(l) => !l.is_empty(),
            Val::Map(_) => true,
            Val::Unknown => return None,
        })
    }
    fn get(&self, key: &str) -> Val {
        let key = key.to_ascii_lowercase();
        match self {
            Val::Map(m) => m.iter().find(|(k, _)| *k == key).map_or(Val::Null, |(_, v)| v.clone()),
            Val::Str(s) => match key.as_str() {
                "fullname" | "path" | "definition" | "providerpath" => self.clone(),
                "name" => Val::Str(s.rsplit(['\\', '/']).next().unwrap_or(s).into()),
                _ => Val::Unknown,
            },
            Val::Null => Val::Null,
            Val::List(l) if key == "count" || key == "length" => Val::Str(l.len().to_string()),
            _ => Val::Unknown,
        }
    }
    fn set(&mut self, key: &str, v: Val) {
        let key = key.to_ascii_lowercase();
        if let Val::Map(m) = self {
            m.retain(|(k, _)| *k != key);
            m.push((key, v));
        }
    }
}

struct Machine<'a> {
    package: &'a Package<'a>,
    /// Names in lower case.
    vars: Vec<(String, Val)>,
    /// Files the script fetched itself: path, address, checksum, its type.
    fetched: Vec<(String, String, String, String)>,
    found: Option<Result<Install, &'static str>>,
    /// `return`, `exit`, `throw`, or there is nothing more to find out.
    stopped: bool,
    /// What a condition nobody knows counts as.
    doubt: bool,
}

/// The arguments of a command: named ones (and what `@table` adds), and the others in order.
#[derive(Default)]
struct Args {
    named: Vec<(String, Val)>,
    rest: Vec<Val>,
}
impl Args {
    /// By one of its names, or its place among those without one.
    fn get(&self, names: &[&str], place: usize) -> Val {
        self.named.iter().find(|(k, _)| names.contains(&k.as_str())).map(|(_, v)| v.clone()).or_else(|| self.rest.get(place).cloned()).unwrap_or(Val::Null)
    }
}

/// A piece of script and how far it is read.
struct Text<'t> {
    s: &'t str,
    at: usize,
    depth: u32,
    brackets: u32,
}

impl<'t> Text<'t> {
    fn new(s: &'t str, depth: u32) -> Self {
        Text { s, at: 0, depth, brackets: 0 }
    }
    /// Something in something: false (and the text ends here) if that goes too deep. [`Self::up`] follows.
    fn down(&mut self) -> bool {
        self.depth += 1;
        if self.depth > DEPTH {
            self.at = self.s.len();
        }
        self.depth <= DEPTH
    }
    fn up(&mut self) {
        self.depth -= 1;
    }
    fn peek(&self) -> u8 {
        self.s.as_bytes().get(self.at).copied().unwrap_or(0)
    }
    fn rest(&self) -> &'t str {
        self.s.get(self.at..).unwrap_or("")
    }
    fn ends(&self) -> bool {
        self.at >= self.s.len()
    }
    /// The next character, whole.
    fn step(&mut self) {
        self.at += self.rest().chars().next().map_or(1, char::len_utf8);
    }
    fn eat(&mut self, what: &str) -> bool {
        let hit = self.rest().starts_with(what);
        self.at += if hit { what.len() } else { 0 };
        hit
    }
    /// Spaces, comments and continued lines; with `lines`, line ends and `;` too.
    fn space(&mut self, lines: bool) {
        loop {
            let r = self.rest();
            if r.starts_with("<#") {
                self.at += r.find("#>").map_or(r.len(), |n| n + 2);
            } else if r.starts_with('#') {
                self.at += r.find('\n').unwrap_or(r.len());
            } else if r.starts_with("`\n") || r.starts_with("`\r\n") {
                self.at += r.find('\n').unwrap_or(0) + 1;
            } else if r.starts_with([' ', '\t', '\r', '\u{feff}', '\u{a0}']) || lines && r.starts_with(['\n', ';']) {
                self.step();
            } else {
                return;
            }
        }
    }
    fn word(&mut self) -> &'t str {
        let r = self.rest();
        let n = r.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-'))).unwrap_or(r.len());
        self.at += n;
        &r[..n]
    }
    /// Whether this keyword comes next.
    fn keyword(&mut self, k: &str) -> bool {
        let r = self.rest();
        let hit = r.get(..k.len()).is_some_and(|w| w.eq_ignore_ascii_case(k)) && !r[k.len()..].starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-'));
        self.at += if hit { k.len() } else { 0 };
        hit
    }
    /// Past one string, comment, bracketed part or character.
    fn skip_one(&mut self) {
        let r = self.rest();
        match self.peek() {
            b'@' if r.starts_with("@\"") || r.starts_with("@'") => {
                let end = if r.starts_with("@\"") { "\n\"@" } else { "\n'@" };
                self.at += r.find(end).map_or(r.len(), |n| n + 3);
            }
            b'\'' => {
                self.at += 1;
                self.at += self.rest().find('\'').map_or(self.rest().len(), |n| n + 1); // ('' is two strings then: the same)
            }
            b'"' => {
                self.at += 1;
                while !self.ends() {
                    match self.peek() {
                        b'"' => {
                            self.at += 1;
                            return;
                        }
                        b'`' => {
                            self.at += 1;
                            self.step();
                        }
                        b'$' if self.rest().starts_with("$(") => {
                            self.at += 1;
                            self.skip_one();
                        }
                        _ => self.step(),
                    }
                }
            }
            b'(' | b'{' | b'[' => {
                self.group();
            }
            b'#' | b'<' if r.starts_with('#') || r.starts_with("<#") => self.space(false),
            b'`' => {
                self.at += 1;
                self.step();
            }
            _ => self.step(),
        }
    }
    /// Past a part in brackets, which it returns.
    fn group(&mut self) -> &'t str {
        let close = match self.peek() {
            b'(' => b')',
            b'{' => b'}',
            _ => b']',
        };
        self.at += 1;
        let from = self.at;
        self.brackets += 1;
        while !self.ends() && self.peek() != close {
            if self.brackets > BRACKETS {
                self.at = self.s.len();
                break;
            }
            self.skip_one();
        }
        self.brackets -= 1;
        let inside = self.s.get(from..self.at).unwrap_or("");
        self.at = (self.at + 1).min(self.s.len());
        inside
    }
    /// To the end of the statement.
    fn skip_statement(&mut self) {
        while !self.ends() && !matches!(self.peek(), b'\n' | b';' | b'}') {
            self.skip_one();
        }
    }
}

impl Machine<'_> {
    fn var(&self, name: &str) -> Val {
        let name = name.to_ascii_lowercase();
        let known = |s: &str| Val::Str(s.into());
        let script = || alloc::format!("{PKG}\\{}", self.package.script.replace('/', "\\"));
        if let Some(e) = name.strip_prefix("env:") {
            return match e {
                "chocolateypackagename" | "packagename" | "chocolateypackageid" => known(self.package.id),
                "chocolateypackageversion" | "packageversion" => known(self.package.version),
                "chocolateypackagetitle" | "packagetitle" => known(self.package.title),
                "chocolateypackagefolder" | "packagefolder" => known(PKG),
                "temp" | "tmp" => known("C:\\windows\\temp"),
                "systemroot" | "windir" => known("C:\\windows"),
                "systemdrive" => known("C:"),
                "programfiles" | "programw6432" => known("C:\\Program Files"),
                "programfiles(x86)" => known("C:\\Program Files (x86)"),
                "programdata" | "allusersprofile" => known("C:\\ProgramData"),
                "processor_architecture" => known("AMD64"),
                "os_is64bit" | "os_is_64bit" => known("true"),
                _ => Val::Null,
            };
        }
        match name.as_str() {
            "true" => Val::Bool(true),
            "false" => Val::Bool(false),
            "null" => Val::Null,
            "myinvocation" => Val::Map(alloc::vec![("mycommand".into(), Val::Map(alloc::vec![("definition".into(), Val::Str(script())), ("path".into(), Val::Str(script()))]))]),
            "pscommandpath" => Val::Str(script()),
            "psscriptroot" => Val::Str(parent(&script())),
            _ => {
                let name = name.rsplit(':').next().unwrap_or(&name); // $script:x
                self.vars.iter().find(|(k, _)| k == name).map_or(Val::Null, |(_, v)| v.clone())
            }
        }
    }
    fn set(&mut self, name: &str, v: Val) {
        let name = name.to_ascii_lowercase();
        let name = name.rsplit(':').next().unwrap_or(&name).to_string();
        self.vars.retain(|(k, _)| *k != name);
        self.vars.push((name, v));
    }
    /// What a part that is not followed sets, nobody knows.
    fn forget(&mut self, block: &str) {
        for (at, _) in block.match_indices('$') {
            let r = &block[at + 1..];
            let n = r.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(r.len());
            let after = r[n..].trim_start();
            if n > 0 && (after.starts_with('=') || after.starts_with("+=")) {
                self.set(&r[..n], Val::Unknown);
            }
        }
    }

    /// Runs statements; the value of the last one.
    fn run(&mut self, s: &str, depth: u32) -> Val {
        let mut t = Text::new(s, depth);
        let mut last = Val::Null;
        if depth > DEPTH {
            return Val::Unknown;
        }
        while !self.stopped {
            t.space(true);
            if t.ends() {
                break;
            }
            let before = t.at;
            last = self.statement(&mut t);
            t.space(false);
            if !t.ends() && !matches!(t.peek(), b'\n' | b';') {
                // Something goes on with the value that is not understood.
                last = Val::Unknown;
                t.skip_statement();
            }
            if t.at == before {
                t.step();
            }
        }
        last
    }

    fn block(&mut self, t: &mut Text<'_>, follow: bool) -> Val {
        t.space(true);
        if t.peek() != b'{' {
            return Val::Null;
        }
        let inside = t.group();
        if follow { self.run(inside, t.depth + 1) } else { Val::Null }
    }

    fn condition(&mut self, t: &mut Text<'_>) -> bool {
        t.space(true);
        if t.peek() != b'(' {
            return false;
        }
        let inside = t.group();
        self.run(inside, t.depth + 1).truth().unwrap_or(self.doubt)
    }

    /// `if` and what belongs to it, after the word.
    fn choice(&mut self, t: &mut Text<'_>) -> Val {
        let mut now = self.condition(t);
        let mut value = self.block(t, now);
        let mut done = now;
        loop {
            let at = t.at;
            t.space(true);
            if t.keyword("elseif") {
                now = !done && self.condition_if(t, !done);
                let v = self.block(t, now);
                value = if now { v } else { value };
                done |= now;
            } else if t.keyword("else") {
                let v = self.block(t, !done);
                return if done { value } else { v };
            } else {
                t.at = at;
                return value;
            }
        }
    }
    fn condition_if(&mut self, t: &mut Text<'_>, ask: bool) -> bool {
        if ask {
            return self.condition(t);
        }
        t.space(true);
        if t.peek() == b'(' {
            t.group();
        }
        false
    }

    fn statement(&mut self, t: &mut Text<'_>) -> Val {
        let v = if t.down() { self.statement_in(t) } else { Val::Unknown };
        t.up();
        v
    }
    fn statement_in(&mut self, t: &mut Text<'_>) -> Val {
        if t.keyword("if") {
            return self.choice(t);
        }
        if t.keyword("try") {
            let v = self.block(t, true);
            loop {
                let at = t.at;
                t.space(true);
                if !t.keyword("catch") && !t.keyword("finally") {
                    t.at = at;
                    return v;
                }
                while !t.ends() && t.peek() != b'{' {
                    t.skip_one();
                }
                t.group();
            }
        }
        for k in ["foreach", "for", "while", "do", "switch", "function", "filter", "param", "trap", "begin", "process", "end"] {
            if t.keyword(k) {
                let from = t.at;
                while !t.ends() && t.peek() != b'{' && !(k == "param" && t.peek() == b'(') {
                    t.skip_one();
                }
                if !t.ends() {
                    t.group();
                }
                if k != "function" && k != "filter" {
                    self.forget(&t.s[from..t.at]);
                }
                return Val::Null;
            }
        }
        if ["return", "exit", "throw", "break", "continue"].iter().any(|k| t.keyword(k)) {
            self.stopped = true;
            return Val::Null;
        }
        // Another script, or a program: that is not run.
        if t.peek() == b'.' && t.rest()[1..].starts_with([' ', '\t']) || t.peek() == b'&' {
            t.skip_statement();
            return Val::Unknown;
        }
        if let Some(v) = self.assignment(t) {
            return v;
        }
        let v = self.expression(t);
        self.pipe(t, v)
    }

    /// `$x = ...`, `$x.key += ...`; `None` (and nothing read) if it is none.
    fn assignment(&mut self, t: &mut Text<'_>) -> Option<Val> {
        let start = t.at;
        while t.peek() == b'[' {
            t.group(); // [string]$x = ...
            t.space(false);
        }
        let name = if t.peek() == b'$' { self.name(t) } else { None };
        let mut key = None;
        if name.is_some() {
            if t.peek() == b'.' {
                t.at += 1;
                key = Some(t.word().to_string());
            } else if t.peek() == b'[' {
                let inside = t.group();
                key = self.run(inside, t.depth + 1).text();
            }
        }
        t.space(false);
        let add = t.rest().starts_with("+=");
        let (Some(name), true) = (name, add || t.peek() == b'=' && !t.rest().starts_with("==")) else {
            t.at = start;
            return None;
        };
        t.at += if add { 2 } else { 1 };
        t.space(true);
        let v = self.statement(t);
        let mut whole = self.var(&name);
        let old = key.as_ref().map_or_else(|| whole.clone(), |k| whole.get(k));
        let v = if add { plus(old, v) } else { v };
        match key {
            None => self.set(&name, v),
            Some(k) => {
                whole.set(&k, v);
                self.set(&name, whole);
            }
        }
        Some(Val::Null)
    }

    /// `$name`, `${name}`, `$env:name`, at a `$`.
    fn name(&mut self, t: &mut Text<'_>) -> Option<String> {
        let r = &t.rest()[1..];
        if r.starts_with('{') {
            t.at += 1;
            return Some(t.group().to_string());
        }
        let n = r.char_indices().find(|(i, c)| !(c.is_alphanumeric() || *c == '_' || *c == ':' && r[i + 1..].starts_with(|c: char| c.is_alphanumeric()))).map_or(r.len(), |(i, _)| i);
        if n == 0 {
            return None;
        }
        t.at += 1 + n;
        Some(r[..n].to_string())
    }

    /// What `| ...` makes of a value.
    fn pipe(&mut self, t: &mut Text<'_>, mut v: Val) -> Val {
        loop {
            t.space(false);
            if t.peek() != b'|' {
                return v;
            }
            t.at += 1;
            t.space(true);
            let command = t.word().to_ascii_lowercase();
            let from = t.at;
            while !t.ends() && !matches!(t.peek(), b'\n' | b';' | b'|' | b')' | b'}') {
                t.skip_one();
            }
            let args = t.s[from..t.at].to_ascii_lowercase();
            v = match command.as_str() {
                "select-object" | "select" if args.contains("-first 1") && !args.contains("expand") => match v {
                    Val::List(l) => l.into_iter().next().unwrap_or(Val::Null),
                    v => v,
                },
                "out-null" => Val::Null,
                _ => Val::Unknown,
            };
        }
    }

    // ---------------------------------------------------------------- expressions

    fn expression(&mut self, t: &mut Text<'_>) -> Val {
        let mut a = self.comparison(t);
        loop {
            let at = t.at;
            t.space(false);
            let or = t.keyword("-or");
            if !or && !t.keyword("-and") {
                t.at = at;
                return a;
            }
            t.space(true);
            let b = self.comparison(t);
            a = match (a.truth(), b.truth()) {
                (Some(x), _) | (_, Some(x)) if x == or => Val::Bool(or),
                (Some(_), Some(_)) => Val::Bool(!or),
                _ => Val::Unknown,
            };
        }
    }

    fn comparison(&mut self, t: &mut Text<'_>) -> Val {
        let mut a = self.sum(t);
        loop {
            let at = t.at;
            t.space(false);
            if t.peek() != b'-' {
                t.at = at;
                return a;
            }
            t.at += 1;
            let op = t.word().to_ascii_lowercase();
            if !matches!(op.as_str(), "eq" | "ne" | "ceq" | "ieq" | "ine" | "cne" | "match" | "notmatch" | "like" | "notlike" | "lt" | "gt" | "le" | "ge" | "contains" | "notcontains" | "in" | "notin" | "is" | "isnot" | "as" | "f" | "replace" | "ireplace" | "creplace" | "join" | "split") {
                t.at = at;
                return a;
            }
            t.space(true);
            let b = self.sum(t);
            let (x, y) = (a.text(), b.text());
            a = match (op.as_str(), x, y) {
                ("eq" | "ieq" | "ceq", Some(x), Some(y)) => Val::Bool(x.eq_ignore_ascii_case(&y)),
                ("ne" | "ine" | "cne", Some(x), Some(y)) => Val::Bool(!x.eq_ignore_ascii_case(&y)),
                // Only what is no pattern.
                ("replace" | "ireplace" | "creplace", Some(x), _) => match &b {
                    Val::List(l) if l.len() == 2 => match (l[0].text(), l[1].text()) {
                        (Some(from), Some(to)) if !from.is_empty() && !from.contains(['\\', '.', '*', '+', '?', '[', '(', '|', '^', '$']) && !to.contains('$') => Val::Str(x.replace(&from, &to)),
                        _ => Val::Unknown,
                    },
                    _ => Val::Unknown,
                },
                ("f", Some(x), _) => {
                    let list = if let Val::List(l) = &b { l.clone() } else { alloc::vec![b.clone()] };
                    let mut out = Some(x);
                    for (i, v) in list.iter().enumerate() {
                        out = out.and_then(|o| Some(o.replace(&alloc::format!("{{{i}}}"), &v.text()?)));
                    }
                    out.map_or(Val::Unknown, Val::Str)
                }
                _ => Val::Unknown,
            };
        }
    }

    fn sum(&mut self, t: &mut Text<'_>) -> Val {
        let mut a = self.listed(t);
        loop {
            let at = t.at;
            t.space(false);
            if t.peek() != b'+' || t.rest().starts_with("+=") {
                t.at = at;
                return a;
            }
            t.at += 1;
            t.space(true);
            let b = self.listed(t);
            a = plus(a, b);
        }
    }

    fn listed(&mut self, t: &mut Text<'_>) -> Val {
        let first = self.unary(t);
        let mut l = alloc::vec![first];
        loop {
            let at = t.at;
            t.space(false);
            if t.peek() != b',' {
                t.at = at;
                return if l.len() == 1 { l.remove(0) } else { Val::List(l) };
            }
            t.at += 1;
            t.space(true);
            l.push(self.unary(t));
        }
    }

    fn unary(&mut self, t: &mut Text<'_>) -> Val {
        t.space(false);
        if t.keyword("-not") || t.peek() == b'!' && t.eat("!") {
            let v = self.unary_in(t);
            return v.truth().map_or(Val::Unknown, |b| Val::Bool(!b));
        }
        let v = self.primary(t);
        self.member(t, v)
    }

    fn primary(&mut self, t: &mut Text<'_>) -> Val {
        let r = t.rest();
        match t.peek() {
            b'\'' => {
                let mut out = String::new();
                while t.peek() == b'\'' {
                    t.at += 1;
                    let n = t.rest().find('\'').unwrap_or(t.rest().len());
                    out.push_str(&t.rest()[..n]);
                    t.at += (n + 1).min(t.rest().len());
                    if t.peek() == b'\'' {
                        out.push('\'');
                    }
                }
                Val::Str(out)
            }
            b'"' => {
                let from = t.at + 1;
                t.skip_one();
                while t.peek() == b'"' {
                    t.skip_one(); // "" in a string
                }
                let inside = t.s.get(from..t.at.saturating_sub(1).max(from)).unwrap_or("").replace("\"\"", "`\"");
                self.fill(&inside, t.depth)
            }
            b'@' if r.starts_with("@\"") || r.starts_with("@'") => {
                let from = t.at;
                t.skip_one();
                let body = t.s.get(from + 2..t.at.saturating_sub(3)).unwrap_or("").trim_start_matches(['\r', '\n']);
                if r.starts_with("@'") { Val::Str(body.into()) } else { self.fill(body, t.depth) }
            }
            b'@' if r.starts_with("@{") => {
                t.at += 1;
                let inside = t.group();
                self.table(inside, t.depth + 1)
            }
            b'@' if r.starts_with("@(") => {
                t.at += 1;
                let inside = t.group();
                match self.run(inside, t.depth + 1) {
                    Val::Null => Val::List(Vec::new()),
                    v @ (Val::List(_) | Val::Unknown) => v,
                    v => Val::List(alloc::vec![v]),
                }
            }
            b'$' if r.starts_with("$(") => {
                t.at += 1;
                let inside = t.group();
                self.run(inside, t.depth + 1)
            }
            b'(' => {
                let inside = t.group();
                self.run(inside, t.depth + 1)
            }
            b'$' => match self.name(t) {
                Some(n) => self.var(&n),
                None => {
                    t.at += 1;
                    if t.peek() == b'_' {
                        t.at += 1;
                    }
                    Val::Unknown
                }
            },
            b'{' => {
                t.group();
                Val::Unknown
            }
            b'[' => {
                let kind = t.group().to_ascii_lowercase();
                if t.eat("::") {
                    let member = t.word().to_ascii_lowercase();
                    if t.peek() == b'(' {
                        t.group();
                    }
                    return if member == "is64bitoperatingsystem" || member == "is64bitprocess" { Val::Bool(true) } else { Val::Unknown };
                }
                let v = self.unary_in(t);
                if matches!(kind.as_str(), "string" | "array" | "string[]" | "hashtable" | "ordered" | "uri" | "bool" | "switch") { v } else { Val::Unknown }
            }
            c if c.is_ascii_digit() => {
                let n = r.find(|c: char| !(c.is_ascii_alphanumeric() || c == '.')).unwrap_or(r.len());
                t.at += n;
                Val::Str(r[..n].into())
            }
            c if c.is_ascii_alphabetic() => {
                if t.keyword("if") {
                    return self.choice(t);
                }
                let name = t.word().to_ascii_lowercase();
                self.command(t, &name)
            }
            _ => Val::Unknown,
        }
    }
    /// After `!` or `[type]`.
    fn unary_in(&mut self, t: &mut Text<'_>) -> Val {
        let v = if t.down() { self.unary(t) } else { Val::Unknown };
        t.up();
        v
    }

    /// `.key`, `['key']`, `.Method(...)` after a value.
    fn member(&mut self, t: &mut Text<'_>, mut v: Val) -> Val {
        loop {
            if t.peek() == b'.' && t.rest()[1..].starts_with(|c: char| c.is_alphabetic()) {
                t.at += 1;
                let key = t.word().to_string();
                if t.peek() != b'(' {
                    v = v.get(&key);
                    continue;
                }
                let inside = t.group();
                let a = self.run(inside, t.depth + 1);
                v = match (key.to_ascii_lowercase().as_str(), &v) {
                    ("containskey" | "contains", Val::Map(m)) => a.text().map_or(Val::Unknown, |k| Val::Bool(m.iter().any(|(n, _)| n.eq_ignore_ascii_case(&k)))),
                    ("tostring" | "trim", Val::Str(s)) => Val::Str(s.trim().into()),
                    ("tolower", Val::Str(s)) => Val::Str(s.to_lowercase()),
                    ("replace", Val::Str(s)) => match &a {
                        Val::List(l) if l.len() == 2 => l[0].text().filter(|f| !f.is_empty()).zip(l[1].text()).map_or(Val::Unknown, |(f, to)| Val::Str(s.replace(&f, &to))),
                        _ => Val::Unknown,
                    },
                    _ => Val::Unknown,
                };
            } else if t.peek() == b'[' {
                let inside = t.group();
                let k = self.run(inside, t.depth + 1).text();
                v = match (&v, k) {
                    (Val::List(l), Some(k)) => k.parse::<usize>().ok().and_then(|i| l.get(i).cloned()).unwrap_or(Val::Unknown),
                    (v @ (Val::Map(_) | Val::Null), Some(k)) => v.get(&k),
                    _ => Val::Unknown,
                };
            } else {
                return v;
            }
        }
    }

    /// The text of a `"..."` with what its variables stand for.
    fn fill(&mut self, s: &str, depth: u32) -> Val {
        let mut t = Text::new(s, depth + 1);
        let mut out = String::new();
        while !t.ends() {
            match t.peek() {
                b'`' => {
                    t.at += 1;
                    match t.peek() {
                        b'n' => out.push('\n'),
                        b'r' => {}
                        b't' => out.push('\t'),
                        b'\n' => {}
                        _ => out.extend(t.rest().chars().next()),
                    }
                    t.step();
                }
                b'$' if t.rest()[1..].starts_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '{' | '(')) => {
                    let v = if t.rest().starts_with("$(") {
                        t.at += 1;
                        let inside = t.group();
                        self.run(inside, t.depth)
                    } else {
                        self.name(&mut t).map_or(Val::Unknown, |n| self.var(&n))
                    };
                    match v.text() {
                        Some(v) => out.push_str(&v),
                        None => return Val::Unknown,
                    }
                }
                _ => {
                    out.extend(t.rest().chars().next());
                    t.step();
                }
            }
        }
        Val::Str(out)
    }

    fn table(&mut self, s: &str, depth: u32) -> Val {
        let mut t = Text::new(s, depth);
        let mut m = Val::Map(Vec::new());
        if depth > DEPTH {
            return Val::Unknown;
        }
        loop {
            t.space(true);
            if t.ends() {
                return m;
            }
            let before = t.at;
            let key = if matches!(t.peek(), b'\'' | b'"' | b'$') { self.primary(&mut t).text() } else { Some(t.word().to_string()) };
            t.space(false);
            if t.eat("=") {
                t.space(true);
                let v = self.statement(&mut t);
                if let Some(k) = key {
                    m.set(&k, v);
                }
                t.space(false);
                if !t.ends() && !matches!(t.peek(), b'\n' | b';') {
                    t.skip_statement();
                }
            }
            if t.at == before {
                t.step();
            }
        }
    }

    // ---------------------------------------------------------------- commands

    fn arguments(&mut self, t: &mut Text<'_>) -> Args {
        let mut a = Args::default();
        let mut name: Option<String> = None;
        loop {
            t.space(false);
            if t.ends() || matches!(t.peek(), b'\n' | b';' | b'|' | b')' | b'}') {
                break;
            }
            let r = t.rest();
            if r.starts_with('-') && r[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                if let Some(n) = name.take() {
                    a.named.push((n, Val::Bool(true)));
                }
                t.at += 1;
                name = Some(t.word().to_ascii_lowercase());
                t.eat(":");
                continue;
            }
            if r.starts_with('@') && r[1..].starts_with(|c: char| c.is_ascii_alphabetic()) {
                t.at += 1;
                let table = t.word().to_string();
                match self.var(&table) {
                    Val::Map(m) => a.named.extend(m),
                    _ => a.named.push(("?".into(), Val::Unknown)),
                }
                continue;
            }
            let before = t.at;
            let mut v = self.argument(t);
            // A list goes on after a comma.
            let mut l = Vec::new();
            loop {
                let at = t.at;
                t.space(false);
                if t.peek() != b',' {
                    t.at = at;
                    break;
                }
                t.at += 1;
                t.space(true);
                l.push(core::mem::replace(&mut v, Val::Null));
                v = self.argument(t);
            }
            if !l.is_empty() {
                l.push(v);
                v = Val::List(l);
            }
            match name.take() {
                Some(n) => a.named.push((n, v)),
                None => a.rest.push(v),
            }
            if t.at == before {
                t.step();
            }
        }
        if let Some(n) = name {
            a.named.push((n, Val::Bool(true)));
        }
        a
    }

    /// One argument: an expression without operators, or text as it stands with variables in it.
    fn argument(&mut self, t: &mut Text<'_>) -> Val {
        let from = t.at;
        while !t.ends() && !matches!(t.peek(), b' ' | b'\t' | b'\r' | b'\n' | b';' | b'|' | b')' | b'}' | b',') {
            t.skip_one();
        }
        let end = t.at;
        if matches!(t.s.as_bytes()[from], b'$' | b'"' | b'\'' | b'(' | b'@' | b'[') {
            let mut part = Text { at: from, ..Text::new(&t.s[..end], t.depth + 1) };
            if part.depth > DEPTH {
                return Val::Unknown;
            }
            let v = self.primary(&mut part);
            let v = self.member(&mut part, v);
            if part.ends() {
                return v;
            }
        }
        let text = t.s[from..end].to_string();
        self.fill(&text, t.depth)
    }

    fn command(&mut self, t: &mut Text<'_>, name: &str) -> Val {
        let a = self.arguments(t);
        match name {
            "split-path" => {
                let path = a.get(&["path", "literalpath", "parent"], 0);
                let path = if path == Val::Bool(true) { a.get(&["path"], 0) } else { path };
                let leaf = a.named.iter().any(|(k, _)| k == "leaf");
                path.text().map_or(Val::Unknown, |p| Val::Str(if leaf { p.rsplit('\\').next().unwrap_or("").into() } else { parent(&p) }))
            }
            "join-path" => match (a.get(&["path"], 0).text(), a.get(&["childpath"], usize::from(!a.named.iter().any(|(k, _)| k == "path"))).text()) {
                (Some(p), Some(c)) => Val::Str(alloc::format!("{}\\{}", p.trim_end_matches('\\'), c.trim_start_matches(['\\', '.']).trim_start_matches('\\'))),
                _ => Val::Unknown,
            },
            "get-item" | "gi" | "get-childitem" | "gci" | "ls" | "dir" | "resolve-path" => {
                let Some(mut p) = a.get(&["path", "literalpath"], 0).text() else { return Val::Unknown };
                if let Some(f) = a.get(&["filter", "include"], 1).text().filter(|f| !f.is_empty()) {
                    p = alloc::format!("{}\\{f}", p.trim_end_matches(['\\', '*']));
                }
                let mut l: Vec<Val> = self.package.files.iter().map(|f| alloc::format!("{PKG}\\{}", f.replace('/', "\\"))).filter(|f| like(&p, f)).map(Val::Str).collect();
                match l.len() {
                    0 => Val::Null,
                    1 => l.remove(0),
                    _ => Val::List(l),
                }
            }
            "get-osarchitecturewidth" | "get-processorbits" => match a.get(&["compare"], 0) {
                Val::Null => Val::Str("64".into()),
                v => v.text().map_or(Val::Unknown, |v| Val::Bool(v == "64")),
            },
            "get-packageparameters" | "get-packageparametersbuiltin" => Val::Map(Vec::new()),
            "new-item" | "remove-item" | "set-content" | "out-file" | "install-binfile" | "install-chocolateyshortcut" | "install-chocolateypath" | "start-sleep" | "set-strictmode" | "import-module" => Val::Null,
            "get-chocolateywebfile" => {
                let path = a.get(&["filefullpath"], 1);
                let (url, sum, kind) = remote(&a, 2);
                if let (Some(p), Some(u), Some(s), Some(k)) = (path.text(), url.text(), sum.text(), kind.text()) {
                    self.fetched.push((p, u, s, k));
                }
                path
            }
            "install-chocolateypackage" => {
                let (kind, silent) = (a.get(&["filetype", "installertype", "installtype"], 1), a.get(&["silentargs"], 2));
                let from = remote(&a, 3);
                let file = local(&a, usize::MAX);
                self.install(kind, silent, from, file)
            }
            "install-chocolateyinstallpackage" => {
                let (kind, silent) = (a.get(&["filetype", "installertype", "installtype"], 1), a.get(&["silentargs"], 2));
                self.install(kind, silent, (Val::Null, Val::Null, Val::Null), local(&a, 3))
            }
            "install-chocolateyzippackage" => self.install(Val::Str("zip".into()), Val::Null, remote(&a, 1), local(&a, usize::MAX)),
            "get-chocolateyunzip" => self.install(Val::Str("zip".into()), Val::Null, (Val::Null, Val::Null, Val::Null), local(&a, 0)),
            n if n.starts_with("write-") => Val::Null,
            _ => Val::Unknown,
        }
    }

    /// The first thing that is installed is the app.
    fn install(&mut self, kind: Val, silent: Val, (url, sum, sum_type): (Val, Val, Val), file: Val) -> Val {
        self.stopped = true;
        let mut i = Install::default();
        let mut whole = || -> Result<(), &'static str> {
            const URL: &str = "its script works out the address of the installer";
            i.kind = kind.text().ok_or("its script works out the kind of the installer")?.to_ascii_lowercase();
            i.silent = silent.text().ok_or("its script works out the installer's switches")?.trim().into();
            let file = file.text().ok_or(URL)?;
            let (mut u, mut s, mut k) = (url.text().ok_or(URL)?, sum.text().ok_or("its script works out the checksum")?, sum_type.text().unwrap_or_default());
            if u.is_empty() {
                if let Some(f) = self.fetched.iter().find(|f| f.0.eq_ignore_ascii_case(&file)) {
                    (u, s, k) = (f.1.clone(), f.2.clone(), f.3.clone());
                }
            }
            if u.is_empty() {
                let inside = file.get(..PKG.len()).filter(|p| p.eq_ignore_ascii_case(PKG)).map(|_| file[PKG.len()..].trim_start_matches('\\').replace('\\', "/")).ok_or(URL)?;
                i.file = self.package.files.iter().find(|f| f.eq_ignore_ascii_case(&inside)).ok_or("the file it installs is not in the package")?.to_string();
            }
            if i.silent.contains(PKG) {
                return Err("its installer needs other files of the package");
            }
            i.sum_type = if k.is_empty() { String::new() } else { k.to_ascii_lowercase() };
            (i.url, i.sum) = (u.trim().into(), s.trim().to_ascii_lowercase());
            if i.kind.is_empty() {
                let name = if i.file.is_empty() { i.url.split('?').next().unwrap_or("") } else { &i.file };
                i.kind = name.rsplit('.').next().unwrap_or("exe").to_ascii_lowercase();
            }
            Ok(())
        };
        let r = whole();
        self.found = Some(r.map(|()| i));
        Val::Null
    }
}

/// Address, checksum and its type: those for 64 bits if there are any.
fn remote(a: &Args, place: usize) -> (Val, Val, Val) {
    let one = |v: Val| if let Val::List(l) = v { l.into_iter().next().unwrap_or(Val::Null) } else { v };
    let url64 = a.get(&["url64bit", "url64"], place.saturating_add(1));
    if url64 != Val::Null && url64 != Val::Str(String::new()) {
        let kind = a.get(&["checksumtype64"], usize::MAX);
        return (one(url64), a.get(&["checksum64"], usize::MAX), if kind == Val::Null { a.get(&["checksumtype"], usize::MAX) } else { kind });
    }
    if a.named.iter().any(|(k, _)| k == "?") {
        return (Val::Unknown, Val::Unknown, Val::Unknown);
    }
    (one(a.get(&["url"], place)), a.get(&["checksum"], usize::MAX), a.get(&["checksumtype"], usize::MAX))
}
/// The same for a file that is there.
fn local(a: &Args, place: usize) -> Val {
    let f64 = a.get(&["file64", "filefullpath64"], usize::MAX);
    let f = if f64 != Val::Null { f64 } else { a.get(&["file", "filefullpath"], place) };
    if let Val::List(l) = f { l.into_iter().next_back().unwrap_or(Val::Null) } else { f }
}

fn parent(p: &str) -> String {
    p.trim_end_matches('\\').rsplit_once('\\').map_or(String::new(), |(d, _)| d.into())
}

fn plus(a: Val, b: Val) -> Val {
    match (a, b) {
        (Val::List(mut l), b) => {
            if let Val::List(m) = b { l.extend(m) } else { l.push(b) }
            Val::List(l)
        }
        (a, b) => match (a.text(), b.text()) {
            (Some(x), Some(y)) => Val::Str(x + &y),
            _ => Val::Unknown,
        },
    }
}

/// `*` and `?` as in file names, in any case. Linear in what it steps back: one star at a time.
fn like(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.to_lowercase().chars().collect(), name.to_lowercase().chars().collect());
    let (mut i, mut k, mut star) = (0, 0, None);
    while k < n.len() {
        if i < p.len() && p[i] == '*' {
            star = Some((i, k));
            i += 1;
        } else if i < p.len() && (p[i] == '?' || p[i] == n[k]) {
            (i, k) = (i + 1, k + 1);
        } else if let Some((si, sk)) = star {
            star = Some((si, sk + 1));
            (i, k) = (si + 1, sk + 1);
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    fn of(script: &str) -> Result<Install, &'static str> {
        let files = ["tools/chocolateyInstall.ps1", "tools/a_x32.exe", "tools/a_x64.exe"];
        read(script, &Package { id: "a.install", version: "1.2", title: "A", script: files[0], files: &files })
    }

    #[test]
    fn a_table_and_a_call() {
        let i = of("$ErrorActionPreference = 'Stop' # comment\n$packageArgs = @{\n  packageName = 'x'\n  fileType = 'MSI'\n  url = 'https://e/32.msi'\n  url64bit = 'https://e/64.msi'\n  checksum = 'AA'\n  checksum64 = 'BB'\n  checksumType64 = 'SHA256'\n  silentArgs = \"/qn /l*v `\"$($env:TEMP)\\$($env:chocolateyPackageName).$($env:chocolateyPackageVersion).log`\"\"\n  validExitCodes = @(0, 3010)\n}\nif (Get-Thing) { $packageArgs.Remove('url64bit') }\nInstall-ChocolateyPackage @packageArgs\n").unwrap();
        assert_eq!((i.kind.as_str(), i.url.as_str(), i.sum.as_str(), i.sum_type.as_str()), ("msi", "https://e/64.msi", "bb", "sha256"));
        assert_eq!(i.silent, "/qn /l*v \"C:\\windows\\temp\\a.install.1.2.log\"");
    }

    #[test]
    fn files_in_the_package_and_choices() {
        let i = of("$toolsDir = \"$(Split-Path -parent $MyInvocation.MyCommand.Definition)\"\n$f = if ((Get-OSArchitectureWidth 64) -and $env:chocolateyForceX86 -ne $true) {\n Write-Host \"64\" ; Get-Item $toolsDir\\*_x64.exe }\nelse { Get-Item $toolsDir\\*_x32.exe }\n$pp = Get-PackageParameters\n$s = '/S'\nif ($pp['Path']) { $s += ' /D=x' } else { $s += ' /all' }\n$a = @{ file = $f; fileType='exe'; silentArgs = $s }\nInstall-ChocolateyInstallPackage @a").unwrap();
        assert_eq!((i.file.as_str(), i.silent.as_str(), i.url.as_str()), ("tools/a_x64.exe", "/S /all", ""));
        let i = of("$d = Split-Path $MyInvocation.MyCommand.Definition\nInstall-ChocolateyInstallPackage 'a' 'exe' '/S' (Join-Path $d 'a_x32.exe')").unwrap();
        assert_eq!(i.file, "tools/a_x32.exe");
        let i = of("Install-ChocolateyPackage -PackageName a `\n  -FileType exe `\n  -SilentArgs '/S' -Url 'https://e/a.exe' -Checksum abc -ChecksumType sha512").unwrap();
        assert_eq!((i.url.as_str(), i.sum_type.as_str()), ("https://e/a.exe", "sha512"));
        let i = of("$v = '3.1'\n$f = Get-ChocolateyWebFile -PackageName a -FileFullPath \"$env:TEMP\\s.exe\" -Url (\"https://e/{0}/s.exe\" -f $v) -Checksum aa -ChecksumType sha256\nInstall-ChocolateyInstallPackage -PackageName a -FileType exe -SilentArgs '/S' -File $f").unwrap();
        assert_eq!((i.url.as_str(), i.sum.as_str()), ("https://e/3.1/s.exe", "aa"));
    }

    #[test]
    fn what_it_does_not_know_it_refuses() {
        assert!(of("$u = (Invoke-WebRequest 'https://e').Links[0]\nInstall-ChocolateyPackage 'a' 'exe' '/S' $u").is_err());
        assert!(of("foreach ($x in $l) { $u = $x }\nInstall-ChocolateyPackage 'a' 'exe' '/S' $u").is_err());
        assert!(of("Install-ChocolateyPackage @nothing").is_err());
        assert!(of("Install-ChocolateyInstallPackage 'a' 'exe' '/S' 'C:\\windows\\x.exe'").is_err(), "not a file of the package");
        assert!(of("Write-Host 'nothing'").is_err());
        // Asked for something that may be there: then as if it were.
        assert!(of("if (Test-New) { Install-ChocolateyPackage 'a' 'exe' '/S' 'https://e/a.exe' }").is_ok());
    }

    #[test]
    fn nonsense_ends() {
        // As much stack as a kernel thread has, twice: code for tests uses more.
        std::thread::Builder::new().stack_size(512 << 10).spawn(nonsense).unwrap().join().unwrap();
    }
    fn nonsense() {
        for s in ["(".repeat(5000), "@{".repeat(5000), "\"$(".repeat(5000), "if(".repeat(5000), "!".repeat(5000), "[a]".repeat(5000), "$x = ".repeat(3000), "$a['".into(), "'".into(), "\"`".into(), "@\"".into(), "$".into(), "ä=€".into(), "a|".repeat(3000), "$x.y=@{a='".into()] {
            let _ = of(&s);
        }
        for n in 0..200 {
            let s = "$a = @{ x = \"$(b 'c' -d @e)\" }; if ($a.x -eq 'é') { Install-ChocolateyPackage @a } # z";
            let cut: String = s.chars().skip(n % 40).take(n).collect();
            let _ = of(&cut);
        }
        assert!(like("c:\\*_x64.*", "C:\\a_x64.exe") && !like("*_x32.exe", "a_x64.exe") && like("a?c", "ABC"));
    }
}
