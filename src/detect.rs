//! Finds out what to write into the configuration for a button.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};

use crate::error::{Context, Result, fail};
use crate::evdev::{self, EV_KEY};
use crate::keys;
use crate::wait::{POLLIN, interest, wait};

/// Where Linux has its input devices.
pub const DEVICES: &str = "/dev/input";

/// Call `show` with the device and the code of every button that is pressed on
/// the devices in this directory, until it returns false. `begin` is called
/// when this starts to listen, with the number of those that this user cannot
/// read.
pub fn detect(
    directory: &Path,
    begin: impl FnOnce(usize),
    mut show: impl FnMut(&Path, u16) -> bool,
) -> Result<()> {
    let failed = || format!("Cannot read {}", directory.display());
    let entries = fs::read_dir(directory).context(failed())?;
    let events = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("event"));
    let (mut devices, mut refused) = (Vec::<(PathBuf, File)>::new(), 0);
    for entry in events {
        match evdev::open(&entry.path()) {
            Ok(file) => devices.push((entry.path(), file)),
            Err(error) => refused += usize::from(error.kind() == ErrorKind::PermissionDenied),
        }
    }
    if devices.is_empty() {
        return fail(match refused {
            0 => "There are no input devices",
            _ => "This user cannot read any input device, so run this as root",
        });
    }
    begin(refused);
    while !devices.is_empty() {
        let files = devices.iter().map(|(_, file)| file.as_fd());
        wait(files.map(|file| interest(file, POLLIN)).collect(), None)?;
        let mut pressed = Vec::new();
        // One that cannot be read any more has gone.
        devices.retain(|(path, file)| {
            evdev::read(file).is_ok_and(|events| {
                let presses = events.iter().filter(|e| (e.type_, e.value) == (EV_KEY, 1));
                pressed.extend(presses.map(|event| (path.clone(), event.code)));
                true
            })
        });
        for (path, code) in pressed {
            if !show(&lasting_name(directory, &path), code) {
                return Ok(());
            }
        }
    }
    fail("All input devices have gone")
}

/// A name that stays the same when the device is connected again, if it has one.
fn lasting_name(directory: &Path, device: &Path) -> PathBuf {
    let links = |kind: &str| {
        let entries = fs::read_dir(directory.join(kind)).ok()?;
        let paths = entries.flatten().map(|entry| entry.path());
        paths
            .filter(|path| fs::canonicalize(path).is_ok_and(|target| target == device))
            .min()
    };
    links("by-id")
        .or_else(|| links("by-path"))
        .unwrap_or_else(|| device.into())
}

/// The lines that describe a button, as they are in the configuration.
pub fn describe(device: &Path, code: u16) -> String {
    let key = keys::name(code).map_or_else(|| code.to_string(), |name| format!("\"{name}\""));
    format!("device = \"{}\"\nkey = {key}", device.display())
}
