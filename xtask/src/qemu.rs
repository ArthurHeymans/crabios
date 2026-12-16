//! QEMU scenario runner.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Serial output that ends a run as failed.
const FAIL_MARKERS: &[&str] = &[
    "[T] FAIL",
    "FATAL CPU exception",
    "PANIC",
    "No bootable device",
    "cannot install the 16-bit shim",
];

pub struct Scenario {
    pub name: &'static str,
    pub rom: PathBuf,
    /// Extra QEMU arguments (drives, devices, CPU model).
    pub args: Vec<String>,
    /// Serial output that ends the run successfully.
    pub done: &'static str,
    /// Serial output that must all appear.
    pub expect: Vec<String>,
    pub timeout: Duration,
    /// Serial output that must not appear.
    pub reject: Vec<String>,
    /// Keys to press, one step after another, each once some serial output
    /// appears.
    pub keys: &'static [Keys],
    /// Save a screenshot once some serial output appears.
    pub screendump: Option<Screendump>,
}

/// A screenshot saved to `path` once `after` appears on serial.
pub struct Screendump {
    pub after: &'static str,
    pub path: PathBuf,
}

/// QEMU `sendkey` names pressed, in order, once `after` appears on serial.
/// They reach the guest through the emulated PS/2 keyboard.
pub struct Keys {
    pub after: &'static str,
    pub send: &'static [&'static str],
}

pub fn nvme(path: &Path) -> Vec<String> {
    vec![
        "-drive".into(),
        format!("file={},if=none,id=nvme0,format=raw", path.display()),
        "-device".into(),
        "nvme,serial=crabios0,drive=nvme0".into(),
    ]
}

pub fn ahci(path: &Path) -> Vec<String> {
    vec![
        "-drive".into(),
        format!("file={},if=none,id=sata0,format=raw", path.display()),
        "-device".into(),
        "ide-hd,drive=sata0,bus=ide.0".into(),
    ]
}

pub fn usb(path: &Path, controller: &str) -> Vec<String> {
    vec![
        "-device".into(),
        format!("{controller},id=usbhost"),
        "-drive".into(),
        format!("file={},if=none,id=usb0,format=raw", path.display()),
        "-device".into(),
        "usb-storage,bus=usbhost.0,drive=usb0".into(),
    ]
}

/// Run `s`, returning its serial log. Panics with the log on failure.
pub fn run(s: &Scenario, out_dir: &Path) -> String {
    let log_path = out_dir.join(format!("{}.serial.log", s.name));
    for path in std::iter::once(&log_path).chain(s.screendump.iter().map(|d| &d.path)) {
        if let Err(e) = fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            panic!("cannot remove {}: {e}", path.display());
        }
    }
    println!("==> QEMU scenario `{}`", s.name);

    let mut child = Command::new("qemu-system-x86_64")
        .args(["-M", "q35", "-m", "512M", "-display", "none", "-no-reboot"])
        .args(["-monitor", "stdio", "-serial"])
        .arg(format!("file:{}", log_path.display()))
        .arg("-bios")
        .arg(&s.rom)
        .args(&s.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("failed to launch qemu-system-x86_64");

    let start = Instant::now();
    let read_log = || fs::read_to_string(&log_path).unwrap_or_default();
    let mut keys = s.keys.iter().peekable();
    let mut dump = s.screendump.as_ref();
    let outcome = loop {
        let log = read_log();
        // HMP runs commands in order: a dump sent before a key shows the
        // screen before that key.
        if let Some(d) = dump.filter(|d| log.contains(d.after)) {
            let stdin = child.stdin.as_mut().expect("piped QEMU monitor");
            writeln!(stdin, "screendump \"{}\"", d.path.display()).expect("write to QEMU monitor");
            dump = None;
        }
        if let Some(k) = keys.next_if(|k| log.contains(k.after)) {
            let stdin = child.stdin.as_mut().expect("piped QEMU monitor");
            for key in k.send {
                writeln!(stdin, "sendkey {key}").expect("write to QEMU monitor");
                sleep(Duration::from_millis(200));
            }
        }
        if let Some(m) = FAIL_MARKERS
            .iter()
            .find(|&&m| log.contains(m) && !s.expect.iter().any(|expected| expected.starts_with(m)))
        {
            break Err(format!("failure marker {m:?}"));
        }
        if log.contains(s.done) {
            break Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            break Err(format!("QEMU exited early ({status})"));
        }
        if start.elapsed() > s.timeout {
            break Err(format!("timeout after {:?}", s.timeout));
        }
        sleep(Duration::from_millis(100));
    };

    // HMP executes commands in order. Waiting for quit also waits for the dump.
    let stdin = child.stdin.as_mut().expect("piped QEMU monitor");
    let monitor = writeln!(stdin, "quit");
    if monitor.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().expect("wait for QEMU");
    if outcome.is_ok() {
        monitor.expect("write to QEMU monitor");
        assert!(status.success(), "QEMU exited with {status}");
        if let Some(d) = &s.screendump {
            assert!(d.path.is_file(), "missing fresh dump {}", d.path.display());
        }
    }
    let log = read_log();

    let missing: Vec<&String> = s
        .expect
        .iter()
        .filter(|m| !log.contains(m.as_str()))
        .collect();
    let rejected: Vec<&String> = s
        .reject
        .iter()
        .filter(|m| log.contains(m.as_str()))
        .collect();
    if outcome.is_err() || !missing.is_empty() || !rejected.is_empty() {
        panic!(
            "QEMU scenario `{}` failed: {}\nmissing markers: {:?}\nrejected markers: {:?}\n--- serial log ({}) ---\n{}",
            s.name,
            outcome.err().unwrap_or_else(|| "ok".into()),
            missing,
            rejected,
            log_path.display(),
            log
        );
    }
    println!(
        "==> `{}` passed in {:.1}s",
        s.name,
        start.elapsed().as_secs_f32()
    );
    log
}

/// Lit (non-black) pixels of a P6 PPM framebuffer dump, inside and outside
/// the 80x25 text grid.
pub struct GridLight {
    /// Fraction of the grid's pixels that are lit.
    pub inside: f64,
    /// Lit pixels outside the grid.
    pub outside: usize,
}

/// Measure [`GridLight`]. The grid is 640x400 pixels at scale 1, scaled by
/// the largest integer factor that fits and centred, as crabios draws it.
pub fn text_grid_light(ppm: &Path) -> GridLight {
    let data = fs::read(ppm).unwrap_or_else(|e| panic!("cannot read {}: {e}", ppm.display()));
    let mut fields = Vec::new();
    let mut pos = 0;
    while fields.len() < 4 {
        while data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if data[pos] == b'#' {
            while data[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let start = pos;
        while !data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        fields.push(String::from_utf8_lossy(&data[start..pos]).into_owned());
    }
    pos += 1;
    assert_eq!(fields[0], "P6", "not a binary PPM");
    let width: usize = fields[1].parse().unwrap();
    let height: usize = fields[2].parse().unwrap();
    let pixels = &data[pos..];
    let scale = (width / 640).min(height / 400).max(1);
    let (w, h) = ((640 * scale).min(width), (400 * scale).min(height));
    let (x0, y0) = ((width - w) / 2, (height - h) / 2);
    let in_grid = |x: usize, y: usize| (x0..x0 + w).contains(&x) && (y0..y0 + h).contains(&y);
    let (mut inside, mut outside) = (0, 0);
    for y in 0..height {
        for x in 0..width {
            let i = (y * width + x) * 3;
            if pixels[i..i + 3] != [0, 0, 0] {
                if in_grid(x, y) {
                    inside += 1;
                } else {
                    outside += 1;
                }
            }
        }
    }
    GridLight {
        inside: inside as f64 / (w * h) as f64,
        outside,
    }
}
