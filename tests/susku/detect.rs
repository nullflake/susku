//! Finding buttons, with pipes in place of devices.

use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use susku::detect::{describe, detect};
use tempfile::TempDir;

struct Devices(TempDir);

impl Devices {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    /// The other end of a pipe that takes the place of a device.
    fn add(&self, name: &str) -> File {
        let path = self.path(name);
        let text = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: the text outlives the call.
        assert_eq!(unsafe { libc::mkfifo(text.as_ptr(), 0o600) }, 0);
        // With only one direction, this would wait for a reader.
        File::options().read(true).write(true).open(path).unwrap()
    }

    fn add_unreadable(&self, name: &str) {
        let file = File::create(self.path(name)).unwrap();
        file.set_permissions(Permissions::from_mode(0o000)).unwrap();
    }

    fn link(&self, name: &str, device: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(Path::new("..").join(device), path).unwrap();
    }
}

fn send(mut device: &File, type_: u16, code: u16, value: i32) {
    let mut bytes = vec![0; 16];
    bytes.extend(type_.to_ne_bytes());
    bytes.extend(code.to_ne_bytes());
    bytes.extend(value.to_ne_bytes());
    device.write_all(&bytes).unwrap();
}

#[test]
fn says_why_there_is_nothing_to_listen_to() {
    let devices = Devices::new();
    let problem = |directory: &Path| {
        let result = detect(
            directory,
            |_| panic!("it begins"),
            |_, _| panic!("a button"),
        );
        result.unwrap_err().0
    };
    let missing = devices.path("missing");
    let reason = "No such file or directory";
    assert_eq!(
        problem(&missing),
        format!("Cannot read {}: {reason}", missing.display())
    );
    let directory = devices.0.path();
    assert_eq!(problem(directory), "There are no input devices");
    // Only one of the names of a device counts.
    for name in ["mouse0", "js0", "mice"] {
        devices.add_unreadable(name);
    }
    assert_eq!(problem(directory), "There are no input devices");
    devices.add_unreadable("event0");
    assert_eq!(
        problem(directory),
        "This user cannot read any input device, so run this as root"
    );
}

#[test]
fn shows_every_press_with_the_best_name() {
    let devices = Devices::new();
    let pipes = ["event0", "event12", "event3"].map(|name| devices.add(name));
    devices.add_unreadable("event7");
    devices.add_unreadable("event8");
    for (name, device) in [
        ("by-id/usb-Mouse-event-mouse", "event0"),
        ("by-id/usb-Mouse-event-if01", "event0"),
        ("by-id/usb-Mouse-mouse", "mouse0"),
        ("by-path/pci-event-mouse", "event0"),
        ("by-path/platform-event-kbd", "event12"),
    ] {
        devices.link(name, device);
    }
    let presses = [
        (0, 0x114, "by-id/usb-Mouse-event-if01"),
        (1, 30, "by-path/platform-event-kbd"),
        (2, 0x120, "event3"),
        (0, 0x113, "by-id/usb-Mouse-event-if01"),
    ];
    let number = Cell::new(0);
    let press = || {
        let (pipe, code, _) = presses[number.get()];
        // Motion, a repetition and a release are nothing new.
        for (type_, code, value) in [(2, 0, 1), (1, 40, 2), (1, 40, 0), (1, code, 1), (0, 0, 0)] {
            send(&pipes[pipe], type_, code, value);
        }
    };
    let begin = |refused| {
        assert_eq!(refused, 2);
        press();
    };
    let show = |device: &Path, code: u16| {
        let (_, expected, name) = presses[number.get()];
        assert_eq!((device, code), (devices.path(name).as_path(), expected));
        number.set(number.get() + 1);
        let more = number.get() < presses.len();
        if more {
            press();
        }
        more
    };
    detect(devices.0.path(), begin, show).unwrap();
    assert_eq!(number.get(), presses.len());
}

#[test]
fn ends_when_all_devices_have_gone() {
    let devices = Devices::new();
    let pipes = RefCell::new(vec![devices.add("event0"), devices.add("event1")]);
    let begin = |refused| {
        assert_eq!(refused, 0);
        pipes.borrow_mut().pop();
        send(&pipes.borrow()[0], 1, 30, 1);
    };
    let show = |device: &Path, _| {
        assert_eq!(device, devices.path("event0"));
        pipes.borrow_mut().pop();
        true
    };
    let result = detect(devices.0.path(), begin, show);
    assert_eq!(result.unwrap_err().0, "All input devices have gone");
    assert!(pipes.borrow().is_empty());
}

#[test]
fn describes_a_button_for_the_configuration() {
    let device = Path::new("/dev/input/by-id/usb-Mouse-event-mouse");
    let start = "device = \"/dev/input/by-id/usb-Mouse-event-mouse\"\n";
    assert_eq!(
        describe(device, 0x114),
        format!("{start}key = \"BTN_EXTRA\"")
    );
    // Not every key has a name.
    assert_eq!(describe(device, 84), format!("{start}key = 84"));
}
