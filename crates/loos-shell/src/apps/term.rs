//! LoCmd: a cmd.exe-style command interpreter. Accepts LoOS paths and Windows paths
//! (`C:\Users\user` -> `/home/user`, via loos-vfs::winpath).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// What the terminal needs from the system.
pub trait Host {
    /// Directory listing: (name, is_dir, size); `None` if not a directory.
    fn list(&self, path: &str) -> Option<Vec<(String, bool, u64)>>;
    /// File contents; `None` if not a file.
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    /// Create/replace a file.
    fn write(&self, path: &str, data: &[u8]) -> bool;
    /// Create a directory.
    fn mkdir(&self, path: &str) -> bool;
    /// Delete a file or directory tree.
    fn remove(&self, path: &str) -> bool;
    /// "pid name" lines.
    fn processes(&self) -> String;
}

static mut SYSTEM: Option<fn(&str) -> String> = None;

/// Sets what runs the system's own command (`loos ...`); it returns what to print.
pub fn set_system_command(f: Option<fn(&str) -> String>) {
    // SAFETY: single-threaded shell.
    unsafe { *core::ptr::addr_of_mut!(SYSTEM) = f };
}

/// Terminal state: scrollback, input line, history, working directory.
pub struct Term {
    /// Output lines.
    pub out: Vec<String>,
    /// Current input.
    pub input: String,
    /// Working directory (LoOS path).
    pub cwd: String,
    /// Previous commands.
    pub history: Vec<String>,
    hist_pos: usize,
    /// Set by `exit`.
    pub exit: bool,
    /// Window title set by `title`.
    pub title: Option<String>,
    /// Caret in `input` (byte offset).
    pub caret: usize,
    /// The folder before the last `cd` (`cd -`).
    prev_cwd: String,
    home: String,
    /// `SET` variables and `ALIAS` shortcuts.
    vars: Vec<(String, String)>,
    aliases: Vec<(String, String)>,
    /// Last `CALC` result (`ans`).
    ans: i128,
    /// While a pipe's left side runs, its output lands here instead of on screen.
    cap: Option<Vec<String>>,
}

const COMMANDS: &[&str] = &[
    "alias", "calc", "cat", "cd", "chdir", "clear", "cls", "copy", "cp", "del", "dir", "du", "echo", "exit", "find", "grep", "head",
    "help", "history", "ls", "md", "mkdir", "move", "mv", "pwd", "rm", "ren", "seq", "set", "sort", "tail", "tasklist", "title",
    "touch", "tree", "type", "unalias", "uniq", "ver", "wc", "whoami",
];

const MAX_LINES: usize = 500;
const HELP: &str = "CD/CHDIR  change directory     CLS       clear the screen
DIR/LS    list a directory     ECHO      print text (ECHO text > file)
TYPE/CAT  show a file          MKDIR/MD  make a directory
DEL/RM    delete               TASKLIST  running processes
VER       version              WHOAMI    current user
TITLE     window title         EXIT      close the window
HISTORY   previous commands    PWD       current directory
COPY      copy a file          TOUCH     make an empty file
WC        count lines/words    !!        the previous command
CD -      the previous folder  CP/MV     copy / move or rename (also COPY, MOVE, REN)
GREP/FIND search lines (-i -v -n)  SORT/UNIQ  order / drop repeated lines (SORT -r)
HEAD/TAIL first / last lines (-n 5)  TREE/DU   folder tree / folder size
SET       variables ($NAME or %NAME%)  ALIAS/UNALIAS  short names for commands
LOOS      modules, drivers, signing (LOOS HELP)
CALC      do a sum (CALC 2^10)  SEQ      count (SEQ 1 5)  !N  run history entry N
Chain with ;  pipe with | (DIR | GREP txt)  append with >>  HISTORY -C clears history
Paths: /home/user or C:\\Users\\user
Keys: Tab completes, Ctrl+C cancels, Ctrl+L clears, Ctrl+V pastes, Esc clears the line";

impl Term {
    /// New terminal in `home`.
    pub fn new(home: &str) -> Self {
        let mut t = Term { out: Vec::new(), input: String::new(), cwd: home.into(), history: Vec::new(), hist_pos: 0, exit: false, title: None, caret: 0, prev_cwd: home.into(), home: home.into(), vars: Vec::new(), aliases: Vec::new(), ans: 0, cap: None };
        t.print("LoOS LoCmd 1.0 - type HELP for commands. Local only: nothing here talks to the network.");
        t.print("");
        t
    }
    /// Prompt text.
    pub fn prompt(&self) -> String {
        alloc::format!("{}> ", self.cwd)
    }
    fn print(&mut self, s: &str) {
        if let Some(c) = self.cap.as_mut() {
            c.extend(s.split('\n').map(String::from));
            return;
        }
        for l in s.split('\n') {
            self.out.push(l.to_string());
        }
        let n = self.out.len();
        if n > MAX_LINES {
            self.out.drain(..n - MAX_LINES);
        }
    }
    /// Resolves a user path (relative, absolute, or Windows) to a normalized LoOS path.
    pub fn resolve(&self, p: &str) -> String {
        let p = p.trim().trim_matches('"');
        // ~ is the home folder, as in every Unix shell
        let tilde;
        let p = if p == "~" || p.starts_with("~/") { tilde = alloc::format!("{}{}", self.home, &p[1..]); tilde.as_str() } else { p };
        let base = if p.len() >= 2 && p.as_bytes()[1] == b':' {
            loos_vfs::winpath::to_loos(p).unwrap_or_else(|| p.into())
        } else if p.starts_with('/') {
            p.into()
        } else {
            alloc::format!("{}/{}", self.cwd, p)
        };
        let mut parts: Vec<&str> = Vec::new();
        for c in base.split(['/', '\\']) {
            match c {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                c => parts.push(c),
            }
        }
        if parts.is_empty() { "/".into() } else { parts.iter().fold(String::new(), |a, c| a + "/" + c) }
    }
    /// History navigation (Up = -1, Down = +1).
    pub fn recall(&mut self, dir: i32) {
        if self.history.is_empty() {
            return;
        }
        let n = self.history.len();
        self.hist_pos = if dir < 0 { self.hist_pos.saturating_sub(1) } else { (self.hist_pos + 1).min(n) };
        self.input = self.history.get(self.hist_pos).cloned().unwrap_or_default();
        self.caret = self.input.len();
    }
    /// Types `c` at the caret.
    pub fn type_char(&mut self, c: char) {
        self.input.insert(self.caret, c);
        self.caret += c.len_utf8();
    }
    /// Pastes text at the caret; the first line break runs the line (the rest of the text is dropped, as a
    /// pasted command list would otherwise run blind).
    pub fn paste(&mut self, text: &str) {
        let line = text.split(['\r', '\n']).next().unwrap_or("");
        for c in line.chars().filter(|c| !c.is_control()) {
            self.type_char(c);
        }
    }
    /// Line editing keys: Left/Right/Home/End/Backspace/Delete, Esc (clear the line), Ctrl+U/K (delete to the
    /// start/end), Ctrl+C (abandon the line), Ctrl+L (clear the screen), Tab (complete). True when used.
    pub fn edit_key(&mut self, k: u32, ctrl: bool, host: &dyn Host) -> bool {
        use super::editor::key;
        let prev = |s: &str, i: usize| (0..i).rev().find(|&k| s.is_char_boundary(k)).unwrap_or(0);
        let next = |s: &str, i: usize| (i + 1..=s.len()).find(|&k| s.is_char_boundary(k)).unwrap_or(s.len());
        match (k, ctrl) {
            (key::LEFT, false) => self.caret = prev(&self.input, self.caret),
            (key::RIGHT, false) => self.caret = next(&self.input, self.caret),
            (key::LEFT, true) => {
                let t = self.input[..self.caret].trim_end();
                self.caret = t.rfind(' ').map_or(0, |i| i + 1);
            }
            (key::RIGHT, true) => {
                let rest = &self.input[self.caret..];
                let skip = rest.len() - rest.trim_start().len();
                self.caret += skip + rest[skip..].find(' ').unwrap_or(rest.len() - skip);
            }
            (key::BACKSPACE, true) => {
                let t = self.input[..self.caret].trim_end();
                let to = t.rfind(' ').map_or(0, |i| i + 1);
                self.input.replace_range(to..self.caret, "");
                self.caret = to;
            }
            (key::HOME, _) => self.caret = 0,
            (key::END, _) => self.caret = self.input.len(),
            (key::BACKSPACE, false) if self.caret > 0 => {
                let p = prev(&self.input, self.caret);
                self.input.replace_range(p..self.caret, "");
                self.caret = p;
            }
            (key::DELETE, false) if self.caret < self.input.len() => {
                let n = next(&self.input, self.caret);
                self.input.replace_range(self.caret..n, "");
            }
            (27, _) => { self.input.clear(); self.caret = 0; }
            (0x75, true) => { self.input.replace_range(..self.caret, ""); self.caret = 0; }
            (0x6b, true) => self.input.truncate(self.caret),
            (0x63, true) => {
                let shown = alloc::format!("{}{}^C", self.prompt(), self.input);
                self.print(&shown);
                self.input.clear();
                self.caret = 0;
                self.hist_pos = self.history.len();
            }
            (0x6c, true) => self.out.clear(),
            (key::TAB, false) => self.complete(host),
            _ => return false,
        }
        true
    }
    /// Tab: completes the word before the caret, a command when it is the first word, else a file or folder
    /// name. With several matches it completes their common start and lists them.
    pub fn complete(&mut self, host: &dyn Host) {
        let head = String::from(&self.input[..self.caret]);
        let start = head.rfind(' ').map_or(0, |i| i + 1);
        let word = &head[start..];
        let cands: Vec<String> = if start == 0 {
            COMMANDS.iter().filter(|c| c.starts_with(&word.to_ascii_lowercase())).map(|c| String::from(*c) + " ").collect()
        } else {
            let (dir, part) = match word.rfind(['/', '\\']) {
                Some(i) => (&word[..=i], &word[i + 1..]),
                None => ("", word),
            };
            let listed = host.list(&self.resolve(if dir.is_empty() { "." } else { dir })).unwrap_or_default();
            listed.into_iter()
                .filter(|(n, _, _)| n.to_ascii_lowercase().starts_with(&part.to_ascii_lowercase()))
                .map(|(n, is_dir, _)| alloc::format!("{dir}{n}{}", if is_dir { "/" } else { " " }))
                .collect()
        };
        let Some(first) = cands.first() else { return };
        let mut common = first.len();
        for c in &cands[1..] {
            common = common.min(first.bytes().zip(c.bytes()).take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count());
        }
        while !first.is_char_boundary(common) { common -= 1; }
        let fill = String::from(&first[..common]);
        if cands.len() > 1 {
            let shown = alloc::format!("{}{}", self.prompt(), self.input);
            self.print(&shown);
            let list = cands.iter().map(|c| c.trim_end()).collect::<Vec<_>>().join("  ");
            self.print(&list);
        }
        if fill.len() >= word.len() {
            self.input.replace_range(start..self.caret, &fill);
            self.caret = start + fill.len();
        }
    }
    /// Runs the current input line.
    pub fn enter(&mut self, host: &dyn Host) {
        let mut line = core::mem::take(&mut self.input);
        self.caret = 0;
        // !! repeats the previous command, !N history entry N (shown expanded, as bash does)
        if let Some(n) = line.trim().strip_prefix('!').and_then(|d| d.parse::<usize>().ok()) {
            if let Some(h) = n.checked_sub(1).and_then(|i| self.history.get(i)) {
                line = h.clone();
            }
        }
        if line.contains("!!") {
            if let Some(last) = self.history.last() {
                line = line.replace("!!", last);
            }
        }
        let shown = alloc::format!("{}{}", self.prompt(), line);
        self.print(&shown);
        let line = line.trim();
        if !line.is_empty() {
            self.history.push(line.into());
        }
        self.hist_pos = self.history.len();
        self.run_line(line, host);
    }

    /// `$NAME`, `${NAME}` and `%NAME%` become the variable's value (unknown names become nothing; a lone `$` or
    /// `%` stays).
    fn expand(&self, line: &str) -> String {
        let lookup = |n: &str| -> String {
            match n {
                "HOME" => self.home.clone(),
                "PWD" => self.cwd.clone(),
                "USER" => "user".into(),
                _ => self.vars.iter().find(|v| v.0.eq_ignore_ascii_case(n)).map(|v| v.1.clone()).unwrap_or_default(),
            }
        };
        let is_id = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let cs: Vec<char> = line.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        while i < cs.len() {
            let c = cs[i];
            let name_end = |from: usize| from + cs[from..].iter().take_while(|&&c| is_id(c)).count();
            if c == '$' && cs.get(i + 1) == Some(&'{') {
                if let Some(close) = cs[i + 2..].iter().position(|&c| c == '}') {
                    out += &lookup(&cs[i + 2..i + 2 + close].iter().collect::<String>());
                    i += close + 3;
                    continue;
                }
            } else if c == '$' && name_end(i + 1) > i + 1 {
                let e = name_end(i + 1);
                out += &lookup(&cs[i + 1..e].iter().collect::<String>());
                i = e;
                continue;
            } else if c == '%' && name_end(i + 1) > i + 1 && cs.get(name_end(i + 1)) == Some(&'%') {
                let e = name_end(i + 1);
                out += &lookup(&cs[i + 1..e].iter().collect::<String>());
                i = e + 1;
                continue;
            }
            out.push(c);
            i += 1;
        }
        out
    }

    /// A line is variables expanded, then `;`-separated commands, each a `|` pipeline.
    fn run_line(&mut self, line: &str, host: &dyn Host) {
        let line = if line.trim_start().to_ascii_lowercase().starts_with("set ") { line.into() } else { self.expand(line) };
        for cmd in line.split(';') {
            let mut stages = cmd.split('|');
            let first = stages.next().unwrap_or("").trim();
            let rest: Vec<&str> = stages.collect();
            if rest.is_empty() {
                self.run(first, host);
                continue;
            }
            self.cap = Some(Vec::new());
            self.run(first, host);
            let mut piped = self.cap.take().unwrap_or_default().join("\n");
            for (n, st) in rest.iter().enumerate() {
                let (c, a) = self.split_alias(st.trim());
                let last = n + 1 == rest.len();
                match text_cmd(&c.to_ascii_lowercase(), &a, Some(&piped), &|_| None) {
                    Some(Ok(out)) => piped = out,
                    Some(Err(msg)) => { piped = msg }
                    None => piped = alloc::format!("'{}' cannot read a pipe.", c),
                }
                if last { self.print(&piped) }
            }
        }
    }

    /// Splits a command into name and arguments, replacing an alias for the name.
    fn split_alias(&self, line: &str) -> (String, String) {
        let (cmd, arg) = match line.split_once(char::is_whitespace) {
            Some((c, a)) => (c, a.trim()),
            None => (line, ""),
        };
        match self.aliases.iter().find(|a| a.0.eq_ignore_ascii_case(cmd)) {
            Some((_, to)) => match to.split_once(char::is_whitespace) {
                Some((c, pre)) => (c.into(), alloc::format!("{} {}", pre.trim(), arg).trim().into()),
                None => (to.clone(), arg.into()),
            },
            None => (cmd.into(), arg.into()),
        }
    }

    /// Lists `path` recursively as a tree.
    fn tree(&mut self, path: &str, host: &dyn Host, depth: usize, out: &mut Vec<String>) {
        let Some(mut items) = host.list(path) else { return };
        items.sort_by_key(|i| (!i.1, i.0.to_ascii_lowercase()));
        let n = items.len();
        for (k, (name, dir, _)) in items.into_iter().enumerate() {
            let indent = "|   ".repeat(depth);
            out.push(alloc::format!("{indent}{}-- {name}{}", if k + 1 == n { "`" } else { "|" }, if dir { "/" } else { "" }));
            if dir && depth < 5 && out.len() < 400 {
                self.tree(&alloc::format!("{}/{}", path.trim_end_matches('/'), name), host, depth + 1, out);
            }
        }
    }

    /// Total bytes under `path` (a file's own size, a folder's contents).
    fn du(path: &str, host: &dyn Host, depth: usize) -> u64 {
        match host.list(path) {
            Some(items) => items.iter().map(|(n, dir, size)| {
                if *dir && depth < 8 { Self::du(&alloc::format!("{}/{}", path.trim_end_matches('/'), n), host, depth + 1) } else { *size }
            }).sum(),
            None => host.read(path).map_or(0, |d| d.len() as u64),
        }
    }

    fn run(&mut self, line: &str, host: &dyn Host) {
        let (cmd, arg) = self.split_alias(line);
        let (cmd, arg) = (cmd.as_str(), arg.as_str());
        let lower = cmd.to_ascii_lowercase();
        if matches!(lower.as_str(), "grep" | "find" | "sort" | "uniq" | "head" | "tail" | "wc") {
            let read = |p: &str| host.read(&self.resolve(p)).map(|d| String::from_utf8_lossy(&d).into_owned());
            match text_cmd(&lower, arg, None, &read) {
                Some(Ok(out)) => self.print(&out),
                Some(Err(msg)) => self.print(&msg),
                None => {}
            }
            return;
        }
        match lower.as_str() {
            "" => {}
            "help" | "?" => self.print(HELP),
            "loos" => {
                // SAFETY: single-threaded shell.
                let out = unsafe { *core::ptr::addr_of!(SYSTEM) }.map(|f| f(line));
                self.print(&out.unwrap_or_else(|| "There is no system here to manage.".into()));
            }
            "cls" | "clear" => self.out.clear(),
            "ver" => self.print("LoOS [Version 0.1] - LoCmd"),
            "whoami" => self.print("loos\\user"),
            "touch" if !arg.is_empty() => {
                let p = self.resolve(arg);
                if host.read(&p).is_none() && !host.write(&p, b"") {
                    self.print("Cannot create the file.");
                }
            }
            "pwd" => { let c = self.cwd.clone(); self.print(&c) }
            "copy" | "cp" => match arg.split_once(char::is_whitespace) {
                Some((a, b)) => {
                    let (src, dst) = (self.resolve(a), self.resolve(b));
                    let ok = host.read(&src).is_some_and(|d| host.write(&dst, &d));
                    self.print(if ok { "        1 file(s) copied." } else { "The system cannot find the file specified." });
                }
                None => self.print("Usage: COPY source destination"),
            },
            "move" | "mv" | "ren" | "rename" => match arg.split_once(char::is_whitespace) {
                Some((a, b)) => {
                    let (src, dst) = (self.resolve(a), self.resolve(b.trim()));
                    // no rename in the host: copy, then remove the original once the copy is written
                    let ok = src != dst && host.read(&src).is_some_and(|d| host.write(&dst, &d)) && host.remove(&src);
                    self.print(if ok { "        1 file(s) moved." } else { "The system cannot move the file." });
                }
                None => self.print("Usage: MOVE source destination"),
            },
            "tree" => {
                let p = if arg.is_empty() { self.cwd.clone() } else { self.resolve(arg) };
                if host.list(&p).is_none() {
                    self.print("The system cannot find the path specified.");
                } else {
                    let mut out = alloc::vec![p.clone()];
                    self.tree(&p, host, 0, &mut out);
                    self.print(&out.join("\n"));
                }
            }
            "du" => {
                let p = if arg.is_empty() { self.cwd.clone() } else { self.resolve(arg) };
                let n = Self::du(&p, host, 0);
                self.print(&alloc::format!("{n} bytes  {p}"));
            }
            "set" => match arg.split_once('=') {
                Some((k, v)) if !k.trim().is_empty() => {
                    let k = k.trim();
                    self.vars.retain(|x| !x.0.eq_ignore_ascii_case(k));
                    if !v.is_empty() { self.vars.push((k.into(), self.expand(v.trim()))) }
                }
                _ if arg.is_empty() => {
                    let l = self.vars.iter().map(|(k, v)| alloc::format!("{k}={v}")).collect::<Vec<_>>().join("\n");
                    self.print(if l.is_empty() { "No variables set. Use SET NAME=value." } else { &l });
                }
                _ => self.print("Usage: SET NAME=value   (SET NAME= removes it)"),
            },
            "alias" => match arg.split_once('=') {
                Some((k, v)) if !k.trim().is_empty() && !v.trim().is_empty() => {
                    let k = k.trim();
                    self.aliases.retain(|x| !x.0.eq_ignore_ascii_case(k));
                    self.aliases.push((k.into(), v.trim().into()));
                }
                _ if arg.is_empty() => {
                    let l = self.aliases.iter().map(|(k, v)| alloc::format!("{k}={v}")).collect::<Vec<_>>().join("\n");
                    self.print(if l.is_empty() { "No aliases. Use ALIAS ll=dir." } else { &l });
                }
                _ => self.print("Usage: ALIAS name=command"),
            },
            "unalias" => {
                let n = self.aliases.len();
                self.aliases.retain(|x| !x.0.eq_ignore_ascii_case(arg));
                if self.aliases.len() == n { self.print("No such alias.") }
            }
            "calc" => match super::calc::eval_with(arg, self.ans) {
                Ok(v) => {
                    self.ans = v;
                    self.print(&super::calc::format(v));
                }
                Err(super::calc::CalcError::DivZero) => self.print("Cannot divide by zero."),
                Err(_) => self.print("Cannot calculate that. Example: CALC 2^10 + sqrt(9)"),
            },
            "seq" => {
                let n: Vec<i64> = arg.split_whitespace().filter_map(|w| w.parse().ok()).collect();
                let (a, b) = match n.as_slice() { [b] => (1, *b), [a, b] => (*a, *b), _ => (1, 0) };
                if n.is_empty() || b - a > 1000 {
                    self.print("Usage: SEQ [first] last   (at most 1000 numbers)");
                } else {
                    let l = (a..=b).map(|i| alloc::format!("{i}")).collect::<Vec<_>>().join("\n");
                    if !l.is_empty() { self.print(&l) }
                }
            }
            "exit" => self.exit = true,
            "title" => self.title = Some(arg.into()),
            "history" if arg.eq_ignore_ascii_case("-c") => {
                self.history.clear();
                self.hist_pos = 0;
            }
            "history" => {
                let h = self.history.iter().enumerate().map(|(i, l)| alloc::format!("{:>4}  {l}", i + 1)).collect::<Vec<_>>().join("\n");
                self.print(&h);
            }
            "echo" => match arg.split_once('>') {
                Some((text, file)) => {
                    // ">>" appends to the file instead of replacing it
                    let (append, file) = match file.strip_prefix('>') { Some(f) => (true, f), None => (false, file) };
                    let p = self.resolve(file);
                    let mut data = if append { host.read(&p).unwrap_or_default() } else { Vec::new() };
                    data.extend_from_slice(text.trim_end().as_bytes());
                    data.push(b'\n');
                    if !host.write(&p, &data) {
                        self.print("The system cannot write the file.");
                    }
                }
                None => self.print(if arg.is_empty() { "ECHO is on." } else { arg }),
            },
            "cd" | "chdir" => {
                if arg.is_empty() {
                    let c = self.cwd.clone();
                    self.print(&c);
                } else {
                    let p = if arg == "-" { self.prev_cwd.clone() } else { self.resolve(arg) };
                    if host.list(&p).is_some() {
                        self.prev_cwd = core::mem::replace(&mut self.cwd, p);
                    } else {
                        self.print("The system cannot find the path specified.")
                    }
                }
            }
            "dir" | "ls" => {
                let p = if arg.is_empty() { self.cwd.clone() } else { self.resolve(arg) };
                match host.list(&p) {
                    Some(items) => {
                        self.print(&alloc::format!(" Directory of {}", p));
                        self.print("");
                        let (mut files, mut dirs, mut bytes) = (0, 0, 0u64);
                        for (name, dir, size) in &items {
                            let l = if *dir { alloc::format!("    <DIR>          {}", name) } else { alloc::format!("    {:>14} {}", size, name) };
                            self.print(&l);
                            if *dir { dirs += 1 } else { files += 1; bytes += size }
                        }
                        self.print(&alloc::format!("{:>12} File(s) {:>14} bytes\n{:>12} Dir(s)", files, bytes, dirs));
                    }
                    None => self.print("File Not Found"),
                }
            }
            "type" | "cat" => {
                let p = self.resolve(arg);
                match host.read(&p) {
                    Some(d) => {
                        let s = String::from_utf8_lossy(&d).into_owned();
                        self.print(s.trim_end_matches('\n'));
                    }
                    None => self.print("The system cannot find the file specified."),
                }
            }
            "mkdir" | "md" => {
                let p = self.resolve(arg);
                if arg.is_empty() || !host.mkdir(&p) {
                    self.print("A subdirectory or file could not be created.");
                }
            }
            "del" | "rm" | "erase" | "rd" | "rmdir" => {
                let p = self.resolve(arg);
                if arg.is_empty() || !host.remove(&p) {
                    self.print("Could Not Find the item.");
                }
            }
            "tasklist" | "ps" => {
                let s = host.processes();
                self.print("  PID Image Name\n===== ====================");
                for l in s.lines() {
                    if let Some((pid, name)) = l.split_once(' ') {
                        self.print(&alloc::format!("{:>5} {}", pid, name));
                    }
                }
            }
            _ => self.print(&alloc::format!("'{}' is not recognized as a command. Type HELP for a list.", cmd)),
        }
    }
}

/// Line filters shared by files and pipes: `grep`/`find` (-i -v -n), `sort` (-r), `uniq`, `head`/`tail` (-n N or -N),
/// `wc`. The text comes from `stdin` when piped, else from the file named last in `arg` via `read`. `None` when
/// `cmd` is not a filter.
fn text_cmd(cmd: &str, arg: &str, stdin: Option<&str>, read: &dyn Fn(&str) -> Option<String>) -> Option<Result<String, String>> {
    if !matches!(cmd, "grep" | "find" | "sort" | "uniq" | "head" | "tail" | "wc") {
        return None;
    }
    let (mut icase, mut inv, mut num, mut rev) = (false, false, false, false);
    let mut count = 10usize;
    let mut words: Vec<&str> = Vec::new();
    let mut it = arg.split_whitespace();
    while let Some(w) = it.next() {
        match w {
            "-i" => icase = true,
            "-v" => inv = true,
            "-n" if cmd == "grep" || cmd == "find" => num = true,
            "-n" => count = it.next().and_then(|v| v.parse().ok()).unwrap_or(10),
            "-r" => rev = true,
            w if w.len() > 1 && w.starts_with('-') && w[1..].bytes().all(|b| b.is_ascii_digit()) => count = w[1..].parse().unwrap_or(10),
            w => words.push(w),
        }
    }
    let pattern = if matches!(cmd, "grep" | "find") {
        if words.is_empty() { return Some(Err("Usage: GREP [-i] [-v] [-n] text [file]".into())); }
        Some(words.remove(0).trim_matches('"'))
    } else {
        None
    };
    let text = match (stdin, words.first()) {
        (Some(t), _) => t.to_string(),
        (None, Some(f)) => match read(f) {
            Some(t) => t,
            None => return Some(Err("The system cannot find the file specified.".into())),
        },
        (None, None) => return Some(Err(alloc::format!("Usage: {} [file]  (or pipe text into it)", cmd.to_ascii_uppercase()))),
    };
    let lines: Vec<&str> = text.lines().collect();
    let out = match cmd {
        "grep" | "find" => {
            let pat = pattern.unwrap_or("");
            let pat_l = pat.to_lowercase();
            lines.iter().enumerate()
                .filter(|(_, l)| (if icase { l.to_lowercase().contains(&pat_l) } else { l.contains(pat) }) != inv)
                .map(|(i, l)| if num { alloc::format!("{}:{l}", i + 1) } else { (*l).into() })
                .collect::<Vec<_>>()
                .join("\n")
        }
        "sort" => {
            let mut v = lines.clone();
            v.sort_by_key(|l| l.to_lowercase());
            if rev { v.reverse() }
            v.join("\n")
        }
        "uniq" => {
            let mut v: Vec<&str> = Vec::new();
            for l in &lines {
                if v.last() != Some(l) { v.push(l) }
            }
            v.join("\n")
        }
        "head" => lines.iter().take(count).copied().collect::<Vec<_>>().join("\n"),
        "tail" => lines[lines.len().saturating_sub(count)..].join("\n"),
        _ => alloc::format!("{} lines, {} words, {} bytes", lines.len(), text.split_whitespace().count(), text.len()),
    };
    Some(Ok(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;

    struct Fake(RefCell<Vec<(String, Vec<u8>)>>);
    impl Host for Fake {
        fn list(&self, p: &str) -> Option<Vec<(String, bool, u64)>> {
            (p == "/home/user" || p == "/home" || p == "/home/user/Documents").then(|| alloc::vec![("Documents".into(), true, 0)])
        }
        fn read(&self, p: &str) -> Option<Vec<u8>> {
            self.0.borrow().iter().find(|f| f.0 == p).map(|f| f.1.clone())
        }
        fn write(&self, p: &str, d: &[u8]) -> bool {
            let mut files = self.0.borrow_mut();
            files.retain(|f| f.0 != p);
            files.push((p.into(), d.into()));
            true
        }
        fn mkdir(&self, _: &str) -> bool { true }
        fn remove(&self, _: &str) -> bool { false }
        fn processes(&self) -> String { "1 system\n4 loos-shell\n".into() }
    }

    fn run(t: &mut Term, h: &Fake, s: &str) -> String {
        t.out.clear();
        t.input = s.into();
        t.enter(h);
        t.out[1..].join("\n")
    }

    #[test]
    fn commands() {
        let h = Fake(RefCell::new(Vec::new()));
        let mut t = Term::new("/home/user");
        assert!(run(&mut t, &h, "dir").contains("<DIR>          Documents"));
        run(&mut t, &h, "echo hello > note.txt");
        assert_eq!(run(&mut t, &h, "type C:\\Users\\user\\note.txt"), "hello");
        run(&mut t, &h, "cd ..");
        assert_eq!(t.cwd, "/home");
        assert!(run(&mut t, &h, "cd /nope").contains("cannot find"));
        assert!(run(&mut t, &h, "tasklist").contains("    4 loos-shell"));
        assert!(run(&mut t, &h, "frob").contains("not recognized"));
        run(&mut t, &h, "cd /home/user");
        t.input = "ty".into();
        t.caret = 2;
        t.complete(&h);
        assert_eq!(t.input, "type ");
        t.input = "cd Doc".into();
        t.caret = 6;
        t.complete(&h);
        assert_eq!(t.input, "cd Documents/");
        t.edit_key(super::super::editor::key::HOME, false, &h);
        t.type_char('x');
        assert_eq!(t.input, "xcd Documents/");
        t.edit_key(0x63, true, &h);
        assert!(t.input.is_empty() && t.out.last().unwrap().ends_with("^C"));
        assert_eq!(run(&mut t, &h, "pwd"), "/home/user");
        run(&mut t, &h, "echo hi > a.txt");
        run(&mut t, &h, "copy a.txt b.txt");
        assert_eq!(run(&mut t, &h, "type b.txt"), "hi");
        run(&mut t, &h, "cd ~/Documents");
        assert_eq!(t.cwd, "/home/user/Documents");
        run(&mut t, &h, "cd -");
        assert_eq!(t.cwd, "/home/user");
        run(&mut t, &h, "echo one two > w.txt");
        assert_eq!(run(&mut t, &h, "wc w.txt"), "1 lines, 2 words, 8 bytes");
        assert_eq!(run(&mut t, &h, "!!"), "1 lines, 2 words, 8 bytes");
        assert!(t.out[0].ends_with("wc w.txt"), "!! is shown expanded");
        t.input = "type some file".into();
        t.caret = t.input.len();
        t.edit_key(super::super::editor::key::BACKSPACE, true, &h);
        assert_eq!(t.input, "type some ");
        t.edit_key(super::super::editor::key::LEFT, true, &h);
        assert_eq!(t.caret, 5);
        run(&mut t, &h, "exit");
        assert!(t.exit);
        t.recall(-1);
        assert_eq!(t.input, "exit");
    }

    #[test]
    fn pipes_variables_aliases_and_filters() {
        let h = Fake(RefCell::new(Vec::new()));
        let mut t = Term::new("/home/user");
        run(&mut t, &h, "echo banana > f.txt");
        run(&mut t, &h, "echo apple >> f.txt");
        run(&mut t, &h, "echo Cherry >> f.txt");
        run(&mut t, &h, "echo apple >> f.txt");
        assert_eq!(run(&mut t, &h, "type f.txt"), "banana\napple\nCherry\napple");
        assert_eq!(run(&mut t, &h, "sort f.txt"), "apple\napple\nbanana\nCherry");
        assert_eq!(run(&mut t, &h, "sort -r f.txt | head -n 1"), "Cherry");
        assert_eq!(run(&mut t, &h, "sort f.txt | uniq"), "apple\nbanana\nCherry");
        assert_eq!(run(&mut t, &h, "grep -i cher f.txt"), "Cherry");
        assert_eq!(run(&mut t, &h, "grep -n apple f.txt"), "2:apple\n4:apple");
        assert_eq!(run(&mut t, &h, "grep -v apple f.txt | wc"), "2 lines, 2 words, 13 bytes");
        assert_eq!(run(&mut t, &h, "tail -1 f.txt"), "apple");
        assert_eq!(run(&mut t, &h, "dir | grep Documents"), "    <DIR>          Documents");
        assert_eq!(run(&mut t, &h, "seq 3"), "1\n2\n3");
        assert_eq!(run(&mut t, &h, "seq 2 4 | tail -n 2"), "3\n4");
        // variables, both spellings; unknown ones vanish
        run(&mut t, &h, "set WHO=world");
        assert_eq!(run(&mut t, &h, "echo hi $WHO %who% ${WHO}x $NOPE end"), "hi world world worldx  end");
        assert_eq!(run(&mut t, &h, "echo $HOME 50% of $"), "/home/user 50% of $");
        assert_eq!(run(&mut t, &h, "set"), "WHO=world");
        run(&mut t, &h, "set WHO=");
        assert!(run(&mut t, &h, "set").contains("No variables"));
        // aliases keep the arguments
        run(&mut t, &h, "alias show=type");
        assert_eq!(run(&mut t, &h, "show f.txt | head -n 1"), "banana");
        run(&mut t, &h, "alias g=grep -i");
        assert_eq!(run(&mut t, &h, "g CHERRY f.txt"), "Cherry");
        run(&mut t, &h, "unalias g");
        assert!(run(&mut t, &h, "g x f.txt").contains("not recognized"));
        // chaining
        assert_eq!(run(&mut t, &h, "echo a; echo b"), "a\nb");
        // calc and ans
        assert_eq!(run(&mut t, &h, "calc 2^10 + sqrt(9)"), "1027");
        assert_eq!(run(&mut t, &h, "calc ans / 1027"), "1");
        assert!(run(&mut t, &h, "calc 1/0").contains("divide"));
        // history numbers and !N
        let before = t.history.len();
        assert_eq!(run(&mut t, &h, "history -c"), "");
        assert!(t.history.is_empty() && before > 0);
        run(&mut t, &h, "echo one");
        run(&mut t, &h, "echo two");
        assert_eq!(run(&mut t, &h, "!1"), "one");
        assert!(run(&mut t, &h, "history").starts_with("   1  echo one"));
        // move and tree / du
        run(&mut t, &h, "echo data > m.txt");
        assert!(run(&mut t, &h, "mv m.txt n.txt").contains("cannot move"), "the fake host cannot remove");
        assert!(run(&mut t, &h, "tree").contains("-- Documents/"));
        assert_eq!(run(&mut t, &h, "du /home/user/Documents"), "0 bytes  /home/user/Documents");
    }

    #[test]
    fn every_command_is_completable() {
        for c in COMMANDS.iter() {
            assert!(c.chars().all(|ch| ch.is_ascii_lowercase()));
        }
        let mut sorted = COMMANDS.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), COMMANDS.len(), "no duplicate completions");
    }
}
