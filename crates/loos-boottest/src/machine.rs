//! One QEMU run: images from the build's files, and the serial console as something to talk to.
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The console's prompt on a live system.
pub const PROMPT: &str = "loos> ";

pub type Result<T> = std::result::Result<T, String>;

/// Waiting this long for one answer is a failure. Emulated machines (no KVM) need several times longer.
fn patience() -> Duration {
    Duration::from_secs(std::env::var("BOOTTEST_WAIT").ok().and_then(|s| s.parse().ok()).unwrap_or(40))
}

pub fn run(c: &mut Command) -> Result<()> {
    let name = format!("{c:?}");
    let o = c.output().map_err(|e| format!("{name}: {e}"))?;
    if o.status.success() { Ok(()) } else { Err(format!("{name}: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))) }
}

/// A running machine. It is stopped when dropped.
pub struct Machine {
    qemu: Child,
    serial: UnixStream,
    /// Everything it said, without colour codes.
    pub said: String,
    /// How much of that [`Machine::expect`] is done with.
    seen: usize,
    log: PathBuf,
    socket: PathBuf,
}

impl Machine {
    /// Starts QEMU with `args` (drives); what it says is also in `log`.
    pub fn start(log: &Path, uefi: bool, args: &[String]) -> Result<Self> {
        // Unix sockets need a short path on a local file system.
        let socket = std::env::temp_dir().join(format!("loos-boottest-{}-{}", std::process::id(), log.file_stem().unwrap_or_default().to_string_lossy()));
        let _ = std::fs::remove_file(&socket);
        let accel = std::env::var("QEMU_ACCEL").unwrap_or_else(|_| if Path::new("/dev/kvm").exists() { "-enable-kvm -cpu host".into() } else { "-accel tcg".into() });
        let mut c = Command::new("qemu-system-x86_64");
        c.args(accel.split_whitespace()).args(["-display", &std::env::var("QEMU_DISPLAY").unwrap_or_else(|_| "gtk".into())]);
        c.args(["-vga", "std", "-smp", "2", "-m", "1G", "-no-reboot", "-serial"]).arg(format!("unix:{},server=on,wait=on", socket.display())).args(args);
        if uefi {
            c.args(["-bios", &std::env::var("OVMF_CODE").unwrap_or_else(|_| "/usr/share/edk2/ovmf/OVMF_CODE.fd".into())]);
        }
        let mut qemu = c.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("qemu: {e}"))?;
        let start = Instant::now();
        let serial = loop {
            if let Ok(s) = UnixStream::connect(&socket) {
                break s;
            }
            if start.elapsed() > Duration::from_secs(10) || qemu.try_wait().is_ok_and(|s| s.is_some()) {
                let _ = qemu.kill();
                let mut why = String::new();
                let _ = qemu.stderr.take().map(|mut e| e.read_to_string(&mut why));
                return Err(format!("qemu did not start: {why}"));
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        serial.set_read_timeout(Some(Duration::from_millis(100))).map_err(|e| e.to_string())?;
        Ok(Machine { qemu, serial, said: String::new(), seen: 0, log: log.into(), socket })
    }

    /// Takes in what has arrived; false once the machine is gone.
    fn listen(&mut self) -> bool {
        let mut b = [0; 4096];
        match self.serial.read(&mut b) {
            Ok(0) => false,
            Ok(n) => {
                self.said.extend(String::from_utf8_lossy(&b[..n]).chars().filter(|c| *c != '\r'));
                while let Some(at) = self.said.find("\x1b[") {
                    let Some(len) = self.said[at..].find('m') else { break };
                    self.said.replace_range(at..=at + len, "");
                }
                self.seen = self.seen.min(self.said.len());
                true
            }
            Err(e) => matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
        }
    }

    /// Waits until the machine says `what`, and returns what it said before that.
    pub fn expect(&mut self, what: &str) -> Result<String> {
        let start = Instant::now();
        loop {
            if let Some(at) = self.said[self.seen..].find(what) {
                let before = self.said[self.seen..self.seen + at].to_string();
                self.seen += at + what.len();
                return Ok(before);
            }
            if self.said[self.seen..].contains("*** STOP") {
                return Err(format!("the kernel crashed while waiting for {what:?}"));
            }
            if !self.listen() || start.elapsed() > patience() {
                return Err(format!("no {what:?}"));
            }
        }
    }

    pub fn send(&mut self, line: &str) -> Result<()> {
        // The console is polled and the UART holds 16 bytes: no faster than it reads.
        for b in line.bytes().chain([b'\r']) {
            self.serial.write_all(&[b]).map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(3));
        }
        Ok(())
    }

    /// Lets it finish what it is saying, and forgets it.
    pub fn quiet(&mut self) {
        let mut before = usize::MAX;
        while before != self.said.len() {
            before = self.said.len();
            self.listen();
        }
        self.seen = self.said.len();
    }

    /// Types a command and returns its output, up to the next prompt. Log lines can come in between.
    pub fn command(&mut self, line: &str) -> Result<String> {
        self.quiet();
        self.send(line)?;
        self.expect(PROMPT)
    }

    /// A command whose output must contain `want`.
    pub fn check(&mut self, line: &str, want: &str) -> Result<String> {
        let out = self.command(line)?;
        if out.contains(want) { Ok(out) } else { Err(format!("`{line}` did not say {want:?} but:\n{out}")) }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        while self.listen() && self.seen < self.said.len() {
            self.seen = self.said.len();
        }
        let _ = self.qemu.kill();
        let _ = self.qemu.wait();
        let _ = std::fs::write(&self.log, &self.said);
        let _ = std::fs::remove_file(&self.socket);
    }
}
