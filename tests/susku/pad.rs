//! A virtual game controller, which no desktop reacts to.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
use std::time::Duration;

pub const TRIGGER: u16 = 0x120;
pub const THUMB: u16 = 0x121;

pub struct Pad {
    file: File,
    pub path: PathBuf,
}

/// Other tests must not have devices at the same time, because the numbers of
/// devices are used again. This lasts as long as the result exists.
pub fn alone() -> File {
    let file = File::options().write(true).open("/dev/uinput").unwrap();
    file.lock().unwrap();
    file
}

fn request(file: &File, number: u8, argument: libc::c_int) {
    // SAFETY: these requests take a plain number.
    let result = unsafe {
        libc::ioctl(
            file.as_raw_fd(),
            libc::_IOW::<libc::c_int>(b'U'.into(), number.into()),
            argument,
        )
    };
    assert!(result >= 0, "{}", std::io::Error::last_os_error());
}

fn simple(file: &File, number: u8) {
    // SAFETY: these requests have no argument.
    let result = unsafe { libc::ioctl(file.as_raw_fd(), libc::_IO(b'U'.into(), number.into())) };
    assert!(result >= 0, "{}", std::io::Error::last_os_error());
}

impl Pad {
    pub fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("Susku test {} {count}", process::id());
        let mut file = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open("/dev/uinput")
            .expect("this test needs access to /dev/uinput");
        for type_ in [1, 3] {
            request(&file, 100, type_);
        }
        for key in [TRIGGER, THUMB] {
            request(&file, 101, key.into());
        }
        request(&file, 103, 0);
        // The classic way to set it up: a name, an identity and the ranges.
        let mut setup = vec![0; 80 + 8 + 4 + 4 * 64 * 4];
        setup[..name.len()].copy_from_slice(name.as_bytes());
        setup[80..82].copy_from_slice(&3u16.to_ne_bytes());
        setup[92..96].copy_from_slice(&100_000i32.to_ne_bytes());
        file.write_all(&setup).unwrap();
        simple(&file, 1);
        let path = (0..300).find_map(|_| {
            sleep(Duration::from_millis(10));
            find(&name)
        });
        Self {
            file,
            path: path.expect("the device cannot be opened"),
        }
    }

    pub fn send(&self, events: &[(u16, u16, i32)]) {
        let mut bytes = Vec::new();
        for (type_, code, value) in events.iter().chain(&[(0, 0, 0)]) {
            bytes.extend([0; 16]);
            bytes.extend(type_.to_ne_bytes());
            bytes.extend(code.to_ne_bytes());
            bytes.extend(value.to_ne_bytes());
        }
        (&self.file).write_all(&bytes).unwrap();
    }

    pub fn key(&self, key: u16, down: bool) {
        self.send(&[(1, key, down.into())]);
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        simple(&self.file, 2);
    }
}

fn find(name: &str) -> Option<PathBuf> {
    fs::read_dir("/sys/class/input")
        .ok()?
        .flatten()
        .find_map(|entry| {
            let found = fs::read_to_string(entry.path().join("device/name")).ok()?;
            let path = Path::new("/dev/input").join(entry.file_name());
            let event = entry.file_name().to_string_lossy().starts_with("event");
            (found.trim() == name && event && File::open(&path).is_ok()).then_some(path)
        })
}
