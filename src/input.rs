//! The buttons, on devices that come and go.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::mem;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::Config;
use crate::engine::Time;
use crate::error::plain;
use crate::evdev::{self, EV_KEY, EV_SYN, SYN_DROPPED};
use crate::keys;

/// The time between attempts to open a device that is missing.
const RETRY: Duration = Duration::from_secs(1);

/// The time between checks whether a held button is still down. If another
/// program takes over the device meanwhile, then nobody tells of the release.
const CHECK: Duration = Duration::from_secs(1);

/// What has happened to a button, by its number in the configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    Press(usize),
    Release(usize),
    /// The device has gone while the button was held.
    Lose(usize),
}

pub struct Inputs {
    devices: Vec<Device>,
    messages: Vec<String>,
}

struct Device {
    path: PathBuf,
    /// Codes of keys and the numbers of the buttons.
    buttons: Vec<(u16, usize)>,
    open: Option<Open>,
    problem: Option<Problem>,
    due: Time,
}

/// Why a device cannot be used.
struct Problem {
    reason: String,
    /// It has been written to the log. The first time it is not, because for a
    /// moment nobody has access to a device that has just been plugged in.
    told: bool,
}

struct Open {
    file: File,
    held: BTreeSet<u16>,
    /// Keys that were down already when the device was opened. They do not
    /// count until they have been released.
    ignored: BTreeSet<u16>,
}

impl Inputs {
    pub fn new(config: &Config) -> Self {
        let mut devices = Vec::<Device>::new();
        for (number, button) in config.buttons.iter().enumerate() {
            let entry = (button.key, number);
            match devices
                .iter_mut()
                .find(|device| device.path == button.device)
            {
                Some(device) => device.buttons.push(entry),
                None => devices.push(Device {
                    path: button.device.clone(),
                    buttons: vec![entry],
                    open: None,
                    problem: None,
                    due: Time::ZERO,
                }),
            }
        }
        Self {
            devices,
            messages: Vec::new(),
        }
    }

    pub fn is_connected(&self, button: usize) -> bool {
        let has = |device: &&Device| device.buttons.iter().any(|(_, number)| *number == button);
        self.devices
            .iter()
            .find(has)
            .is_some_and(|device| device.open.is_some())
    }

    /// Readable when a button has changed or a device has gone.
    pub fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.devices
            .iter()
            .filter_map(|device| Some(device.open.as_ref()?.file.as_fd()))
    }

    /// The next moment at which something has to be done without an event.
    pub fn deadline(&self) -> Option<Time> {
        let idle = |device: &&Device| {
            device
                .open
                .as_ref()
                .is_some_and(|open| open.held.is_empty())
        };
        self.devices
            .iter()
            .filter(|device| !idle(device))
            .map(|device| device.due)
            .min()
    }

    /// Messages for the log since the last call.
    pub fn take_messages(&mut self) -> Vec<String> {
        mem::take(&mut self.messages)
    }

    /// Read what there is, without waiting, and do what is due by now.
    pub fn update(&mut self, now: Time) -> Vec<Change> {
        let mut changes = Vec::new();
        for device in &mut self.devices {
            device.update(now, &mut changes, &mut self.messages);
        }
        changes
    }
}

impl Device {
    fn update(&mut self, now: Time, changes: &mut Vec<Change>, messages: &mut Vec<String>) {
        let path = self.path.display();
        let Some(open) = &mut self.open else {
            if self.due <= now {
                self.due = now + RETRY;
                self.try_to_open(messages);
            }
            return;
        };
        let was_idle = open.held.is_empty();
        let mut result = open.read(&self.buttons, changes);
        if was_idle {
            self.due = now + CHECK;
        } else if self.due <= now {
            self.due = now + CHECK;
            result = result.and_then(|()| open.compare(&self.buttons, changes));
        }
        if let Err(error) = result {
            let held = self
                .buttons
                .iter()
                .filter(|(code, _)| open.held.contains(code));
            changes.extend(held.map(|(_, number)| Change::Lose(*number)));
            messages.push(format!("{path} is gone: {}", plain(error)));
            self.open = None;
            // It is no news that the file is missing now.
            let reason = plain(io::Error::from_raw_os_error(libc::ENOENT));
            self.problem = Some(Problem { reason, told: true });
            self.due = now + RETRY;
        }
    }

    fn try_to_open(&mut self, messages: &mut Vec<String>) {
        let path = self.path.display();
        let before = self.problem.take();
        match Open::new(&self.path, &self.buttons, messages) {
            Ok(open) => {
                self.open = Some(open);
                if before.is_some_and(|problem| problem.told) {
                    messages.push(format!("{path} is there"));
                }
            }
            Err(error) => {
                let reason = plain(error);
                let same = before.filter(|problem| problem.reason == reason);
                if same.as_ref().is_some_and(|problem| !problem.told) {
                    messages.push(format!("{path} cannot be used: {reason}"));
                }
                self.problem = Some(Problem {
                    reason,
                    told: same.is_some(),
                });
            }
        }
    }
}

impl Open {
    fn new(path: &Path, buttons: &[(u16, usize)], messages: &mut Vec<String>) -> io::Result<Self> {
        let file = evdev::open(path)?;
        let known = evdev::keys_of(&file)?;
        for (code, _) in buttons.iter().filter(|(code, _)| !known.contains(*code)) {
            messages.push(format!("{} has no {}", path.display(), keys::label(*code)));
        }
        evdev::listen_only_to(&file, buttons.iter().map(|(code, _)| *code))?;
        let down = evdev::keys_down(&file)?;
        let ignored = buttons
            .iter()
            .map(|(code, _)| *code)
            .filter(|code| down.contains(*code));
        Ok(Self {
            file,
            held: BTreeSet::new(),
            ignored: ignored.collect(),
        })
    }

    fn read(&mut self, buttons: &[(u16, usize)], changes: &mut Vec<Change>) -> io::Result<()> {
        loop {
            let events = evdev::read(&self.file)?;
            if events.is_empty() {
                return Ok(());
            }
            for event in events {
                match (event.type_, event.code) {
                    (EV_SYN, SYN_DROPPED) => {
                        // The rest of these events is older than the answer.
                        self.compare(buttons, changes)?;
                        break;
                    }
                    // A value of 2 is a repetition.
                    (EV_KEY, code) if event.value < 2 => {
                        self.set(code, event.value == 1, buttons, changes);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Find out what has been missed.
    fn compare(&mut self, buttons: &[(u16, usize)], changes: &mut Vec<Change>) -> io::Result<()> {
        let down = evdev::keys_down(&self.file)?;
        for (code, _) in buttons {
            self.set(*code, down.contains(*code), buttons, changes);
        }
        Ok(())
    }

    fn set(&mut self, code: u16, down: bool, buttons: &[(u16, usize)], changes: &mut Vec<Change>) {
        let Some((_, number)) = buttons.iter().find(|(known, _)| *known == code) else {
            return;
        };
        if !down {
            self.ignored.remove(&code);
            if self.held.remove(&code) {
                changes.push(Change::Release(*number));
            }
        } else if !self.ignored.contains(&code) && self.held.insert(code) {
            changes.push(Change::Press(*number));
        }
    }
}
