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
}

const COMMANDS: [&str; 24] = [
    "cat", "cd", "chdir", "clear", "cls", "del", "dir", "echo", "exit", "help", "history", "ls", "md", "mkdir", "rm", "tasklist",
    "title", "type", "ver", "whoami", "pwd", "copy", "touch", "wc",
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
CD -      the previous folder  Paths: /home/user or C:\\Users\\user
Keys: Tab completes, Ctrl+C cancels, Ctrl+L clears, Ctrl+V pastes, Esc clears the line";

impl Term {
    /// New terminal in `home`.
    pub fn new(home: &str) -> Self {
        let mut t = Term { out: Vec::new(), input: String::new(), cwd: home.into(), history: Vec::new(), hist_pos: 0, exit: false, title: None, caret: 0, prev_cwd: home.into(), home: home.into() };
        t.print("LoOS LoCmd 1.0 - type HELP for commands. Local only: nothing here talks to the network.");
        t.print("");
        t
    }
    /// Prompt text.
    pub fn prompt(&self) -> String {
        alloc::format!("{}> ", self.cwd)
    }
    fn print(&mut self, s: &str) {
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
        // !! repeats the previous command (shown expanded, as bash does)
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
        self.run(line, host);
    }

    fn run(&mut self, line: &str, host: &dyn Host) {
        let (cmd, arg) = match line.split_once(char::is_whitespace) {
            Some((c, a)) => (c, a.trim()),
            None => (line, ""),
        };
        match cmd.to_ascii_lowercase().as_str() {
            "" => {}
            "help" | "?" => self.print(HELP),
            "cls" | "clear" => self.out.clear(),
            "ver" => self.print("LoOS [Version 0.1] - LoCmd"),
            "whoami" => self.print("loos\\user"),
            "touch" if !arg.is_empty() => {
                let p = self.resolve(arg);
                if host.read(&p).is_none() && !host.write(&p, b"") {
                    self.print("Cannot create the file.");
                }
            }
            "wc" if !arg.is_empty() => match host.read(&self.resolve(arg)) {
                Some(d) => {
                    let t = String::from_utf8_lossy(&d);
                    let line = alloc::format!("{} lines, {} words, {} bytes", t.lines().count(), t.split_whitespace().count(), d.len());
                    self.print(&line);
                }
                None => self.print("The system cannot find the file specified."),
            },
            "pwd" => { let c = self.cwd.clone(); self.print(&c) }
            "copy" => match arg.split_once(char::is_whitespace) {
                Some((a, b)) => {
                    let (src, dst) = (self.resolve(a), self.resolve(b));
                    let ok = host.read(&src).is_some_and(|d| host.write(&dst, &d));
                    self.print(if ok { "        1 file(s) copied." } else { "The system cannot find the file specified." });
                }
                None => self.print("Usage: COPY source destination"),
            },
            "exit" => self.exit = true,
            "title" => self.title = Some(arg.into()),
            "history" => {
                let h = self.history.join("\n");
                self.print(&h);
            }
            "echo" => match arg.split_once('>') {
                Some((text, file)) => {
                    let p = self.resolve(file);
                    let mut data = text.trim_end().as_bytes().to_vec();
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
            self.0.borrow_mut().push((p.into(), d.into()));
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
}
