//! `demo-gif`: the README animation, recorded from a scripted QEMU boot.
//!
//! QEMU boots the text-mode ROM with a direct Linux entry and a SYSLINUX
//! disk. The script lets the boot menu count down, presses Down and Enter on
//! the PS/2 keyboard, and stops once SYSLINUX shows its prompt. A screendump
//! is taken every 100 ms from the first crabios log line on. Consecutive
//! identical screendumps become one GIF frame shown for as long as the
//! screen did not change, so the animation keeps the real timing. The one
//! exception is the blank screen while crabios looks for boot entries,
//! which is cut to [`LEAD_IN`].

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::{MENU_HEADING, images, qemu, run};

const INTERVAL: Duration = Duration::from_millis(100);
/// Longest time the blank screen before the menu is shown.
const LEAD_IN: Duration = Duration::from_millis(600);
/// How long the last frame stays up before the GIF loops.
const HOLD_LAST: Duration = Duration::from_secs(3);
const TIMEOUT: Duration = Duration::from_secs(60);

enum Act {
    /// Wait until serial output contains this text.
    WaitFor(&'static str),
    Pause(Duration),
    /// A QEMU `sendkey` name.
    Key(&'static str),
}

const SCRIPT: &[Act] = &[
    Act::WaitFor("=== crabios starting"),
    Act::WaitFor(MENU_HEADING),
    Act::Pause(Duration::from_millis(1300)),
    Act::Key("down"),
    Act::Pause(Duration::from_millis(1200)),
    Act::Key("ret"),
    Act::WaitFor("boot:"),
    Act::Pause(Duration::from_millis(300)),
];

/// QEMU, killed if the recording stops early.
struct Qemu(Child);

impl Drop for Qemu {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Record the animation from `rom` (the text-mode ROM) to `gif`.
pub fn record(root: &Path, rom: &Path, out_dir: &Path, gif: &Path) {
    let dir = out_dir.join("demo");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let linux = crate::native_disk(root, out_dir);
    let syslinux = dir.join("syslinux.img");
    images::syslinux_disk(
        &syslinux,
        "SAY Hello from SYSLINUX, picked in the crabios boot menu.\nPROMPT 1\nTIMEOUT 0\n",
        &dir,
    );
    let log_path = dir.join("serial.log");

    let mut child = Qemu(
        Command::new("qemu-system-x86_64")
            .args(["-M", "q35", "-m", "512M", "-display", "none", "-no-reboot"])
            .args(["-monitor", "stdio", "-serial"])
            .arg(format!("file:{}", log_path.display()))
            .arg("-bios")
            .arg(rom)
            .args(qemu::nvme(&linux))
            .args(qemu::ahci(&syslinux))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to launch qemu-system-x86_64"),
    );
    let monitor = child.0.stdin.as_mut().expect("piped QEMU monitor");

    let start = Instant::now();
    let mut dumps: Vec<(PathBuf, Instant)> = Vec::new();
    let mut script = SCRIPT.iter().peekable();
    let mut paused_until: Option<Instant> = None;
    while let Some(act) = script.peek() {
        assert!(start.elapsed() < TIMEOUT, "demo boot timed out");
        let log = fs::read_to_string(&log_path).unwrap_or_default();
        let capturing = log.contains("=== crabios starting");
        if capturing {
            let path = dir.join(format!("{:04}.ppm", dumps.len()));
            writeln!(monitor, "screendump \"{}\"", path.display()).unwrap();
            dumps.push((path, Instant::now()));
        }
        let done = match act {
            Act::WaitFor(text) => log.contains(text),
            Act::Pause(d) => {
                let until = *paused_until.get_or_insert_with(|| Instant::now() + *d);
                Instant::now() >= until
            }
            Act::Key(key) => {
                writeln!(monitor, "sendkey {key}").unwrap();
                true
            }
        };
        if done {
            paused_until = None;
            script.next();
        }
        sleep(INTERVAL);
    }
    // HMP runs commands in order: once quit is processed, every dump exists.
    writeln!(monitor, "quit").unwrap();
    assert!(child.0.wait().unwrap().success(), "QEMU failed");

    // Merge runs of identical screens into one frame each.
    let mut frames: Vec<(PathBuf, Duration)> = Vec::new();
    let mut last: Option<Vec<u8>> = None;
    for (i, (path, at)) in dumps.iter().enumerate() {
        let pixels = fs::read(path).unwrap();
        let shown = dumps.get(i + 1).map_or(HOLD_LAST, |(_, next)| *next - *at);
        if last.as_ref() == Some(&pixels) {
            frames.last_mut().unwrap().1 += shown;
        } else {
            frames.push((path.clone(), shown));
            last = Some(pixels);
        }
    }
    if let Some(frame) = frames.first_mut() {
        frame.1 = frame.1.min(LEAD_IN);
    }
    if let Some(frame) = frames.last_mut() {
        frame.1 = HOLD_LAST;
    }

    let mut magick = Command::new("magick");
    magick.args(["-loop", "0"]);
    for (path, shown) in &frames {
        // GIF delays are in hundredths of a second.
        let delay = (shown.as_millis() / 10).max(2);
        magick.args(["-delay", &delay.to_string()]).arg(path);
    }
    run(magick.args(["-layers", "Optimize"]).arg(gif));
    let total: Duration = frames.iter().map(|(_, d)| *d).sum();
    println!(
        "==> Wrote {} ({} frames, {:.1} s, {} bytes)",
        gif.display(),
        frames.len(),
        total.as_secs_f32(),
        fs::metadata(gif).unwrap().len()
    );
}
