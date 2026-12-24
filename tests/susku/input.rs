//! Buttons of real devices, as far as the kernel is concerned.

use std::fs::File;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::time::Duration;

use susku::config::{Action, Button, Config};
use susku::engine::Time;
use susku::input::Change::{self, Lose, Press, Release};
use susku::input::Inputs;

use crate::desk::{MS, SECOND};
use crate::pad::{Pad, THUMB, TRIGGER, alone};

struct Hand {
    inputs: Inputs,
    now: Time,
}

impl Hand {
    fn new(buttons: &[(&Path, u16)]) -> Self {
        let button = |(device, key): &(&Path, u16)| Button {
            device: PathBuf::from(device),
            key: *key,
            action: Action::Talk,
        };
        let buttons = buttons.iter().map(button).collect();
        let config = Config {
            buttons,
            ..Config::default()
        };
        let mut hand = Self {
            inputs: Inputs::new(&config),
            now: 50 * SECOND,
        };
        assert_eq!(hand.changes(), []);
        hand
    }

    fn changes(&mut self) -> Vec<Change> {
        self.inputs.update(self.now)
    }

    /// Whether there is anything to read, or to be told otherwise.
    fn wakes(&self) -> bool {
        let entry = |fd: BorrowedFd| libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let mut fds: Vec<_> = self.inputs.fds().map(entry).collect();
        // SAFETY: the pointer and the length belong to the same list.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 20) > 0 }
    }
}

#[test]
#[ignore = "needs /dev/uinput"]
fn only_the_buttons_count() {
    let _alone = alone();
    let pad = Pad::new();
    let mut hand = Hand::new(&[(&pad.path, TRIGGER)]);
    assert!(hand.inputs.is_connected(0));
    assert_eq!(hand.inputs.take_messages(), [""; 0]);
    assert_eq!(hand.inputs.deadline(), None);
    pad.send(&[(3, 0, 500)]);
    pad.key(THUMB, true);
    pad.key(THUMB, false);
    assert!(!hand.wakes(), "nobody cares about motion and other keys");
    pad.key(TRIGGER, true);
    assert!(hand.wakes());
    assert_eq!(hand.changes(), [Press(0)]);
    assert!(!hand.wakes());
    // Keyboards repeat.
    pad.send(&[(1, TRIGGER, 2)]);
    pad.send(&[(1, TRIGGER, 2)]);
    assert_eq!(hand.changes(), []);
    pad.key(TRIGGER, false);
    assert_eq!(hand.changes(), [Release(0)]);
    // Nothing is lost if it is quick.
    pad.key(TRIGGER, true);
    pad.key(TRIGGER, false);
    pad.key(TRIGGER, true);
    pad.key(TRIGGER, false);
    assert_eq!(hand.changes(), [Press(0), Release(0), Press(0), Release(0)]);
}

#[test]
#[ignore = "needs /dev/uinput"]
fn buttons_of_several_devices_are_told_apart() {
    let _alone = alone();
    let (one, two) = (Pad::new(), Pad::new());
    let mut hand = Hand::new(&[
        (&one.path, TRIGGER),
        (&two.path, TRIGGER),
        (&one.path, THUMB),
    ]);
    assert_eq!(hand.inputs.fds().count(), 2);
    two.key(TRIGGER, true);
    assert_eq!(hand.changes(), [Press(1)]);
    one.send(&[(1, THUMB, 1), (1, TRIGGER, 1)]);
    assert_eq!(hand.changes(), [Press(2), Press(0)]);
    two.key(TRIGGER, false);
    one.key(THUMB, false);
    assert_eq!(hand.changes(), [Release(2), Release(1)]);
    drop(one);
    assert_eq!(hand.changes(), [Lose(0)]);
    assert_eq!(
        [0, 1, 2].map(|button| hand.inputs.is_connected(button)),
        [false, true, false]
    );
}

#[test]
#[ignore = "needs /dev/uinput"]
fn a_button_that_is_down_already_does_not_count() {
    let _alone = alone();
    let pad = Pad::new();
    let reader = File::open(&pad.path).unwrap();
    pad.key(TRIGGER, true);
    let mut hand = Hand::new(&[(&pad.path, TRIGGER), (&pad.path, THUMB)]);
    pad.key(THUMB, true);
    assert_eq!(hand.changes(), [Press(1)], "the other one does");
    hand.now += SECOND;
    assert_eq!(hand.changes(), [], "not even when it is looked at again");
    pad.key(TRIGGER, false);
    assert_eq!(hand.changes(), []);
    pad.key(TRIGGER, true);
    assert_eq!(hand.changes(), [Press(0)]);
    drop(reader);
}

#[test]
#[ignore = "needs /dev/uinput"]
fn nothing_is_missed_when_the_kernel_drops_events() {
    let _alone = alone();
    let pad = Pad::new();
    let mut hand = Hand::new(&[(&pad.path, TRIGGER), (&pad.path, THUMB)]);
    let mut down = false;
    for count in [299, 300, 301, 302] {
        for _ in 0..count {
            down = !down;
            pad.key(TRIGGER, down);
            pad.key(THUMB, !down);
        }
        let mut state = [false; 2];
        for change in hand.changes() {
            match change {
                Press(button) => state[button] = true,
                Release(button) => state[button] = false,
                Lose(_) => panic!("it is still there"),
            }
        }
        // Changes are told from the state before, so an unchanged one is not.
        let expected = [down, !down];
        for button in 0..2 {
            assert!(
                state[button] == expected[button] || !state[button],
                "{count}"
            );
        }
        assert_eq!(held(&mut hand, &pad), expected, "{count}");
    }
}

#[test]
#[ignore = "needs /dev/uinput"]
fn a_dropped_release_does_not_keep_a_button_down() {
    let _alone = alone();
    let pad = Pad::new();
    let mut hand = Hand::new(&[(&pad.path, TRIGGER), (&pad.path, THUMB)]);
    for (down, expected) in [(true, Press(0)), (false, Release(0))] {
        pad.key(TRIGGER, down);
        // Only the latest events are left, and they are about the other one.
        for _ in 0..200 {
            pad.key(THUMB, true);
            pad.key(THUMB, false);
        }
        let changes = hand.changes();
        let about = |change: &&Change| matches!(change, Press(0) | Release(0));
        let changes: Vec<_> = changes.iter().filter(about).collect();
        assert_eq!(changes, [&expected]);
    }
}

/// Release both, and see which ones had been held.
fn held(hand: &mut Hand, pad: &Pad) -> [bool; 2] {
    let before = [TRIGGER, THUMB];
    before.iter().for_each(|key| pad.key(*key, false));
    let changes = hand.changes();
    let held = [0, 1].map(|button| changes.contains(&Release(button)));
    for (key, held) in before.iter().zip(held) {
        pad.key(*key, held);
    }
    let again = hand.changes();
    assert_eq!([0, 1].map(|button| again.contains(&Press(button))), held);
    held
}

#[test]
#[ignore = "needs /dev/uinput"]
fn a_release_that_nobody_tells_of_is_noticed() {
    let _alone = alone();
    let pad = Pad::new();
    let mut hand = Hand::new(&[(&pad.path, TRIGGER)]);
    pad.key(TRIGGER, true);
    assert_eq!(hand.changes(), [Press(0)]);
    assert_eq!(hand.inputs.deadline(), Some(hand.now + SECOND));
    // Another program takes the device for itself.
    let other = File::open(&pad.path).unwrap();
    let grab = |on: libc::c_int| {
        // SAFETY: this request takes a plain number.
        let result = unsafe {
            libc::ioctl(
                other.as_raw_fd(),
                libc::_IOW::<libc::c_int>(b'E'.into(), 0x90),
                on,
            )
        };
        assert_eq!(result, 0);
    };
    grab(1);
    hand.now += SECOND;
    assert_eq!(hand.changes(), [], "it is still held");
    assert_eq!(hand.inputs.deadline(), Some(hand.now + SECOND));
    pad.key(TRIGGER, false);
    assert!(!hand.wakes());
    hand.now += SECOND - MS;
    assert_eq!(hand.changes(), []);
    hand.now += MS;
    assert_eq!(hand.changes(), [Release(0)]);
    assert_eq!(hand.inputs.deadline(), None);
    grab(0);
    pad.key(TRIGGER, true);
    assert_eq!(hand.changes(), [Press(0)]);
}

#[test]
#[ignore = "needs /dev/uinput"]
fn a_device_comes_and_goes() {
    let _alone = alone();
    let pad = Pad::new();
    let path = pad.path.clone();
    let mut hand = Hand::new(&[(&path, TRIGGER), (&path, THUMB)]);
    pad.key(TRIGGER, true);
    assert_eq!(hand.changes(), [Press(0)]);
    drop(pad);
    assert!(hand.wakes());
    assert_eq!(hand.changes(), [Lose(0)]);
    assert!(!hand.inputs.is_connected(0) && !hand.inputs.is_connected(1));
    assert_eq!(
        hand.inputs.take_messages(),
        [format!("{} is gone: No such device", path.display())]
    );
    assert_eq!(hand.inputs.deadline(), Some(hand.now + SECOND));
    for _ in 0..3 {
        hand.now += SECOND;
        assert_eq!(hand.changes(), []);
        assert_eq!(hand.inputs.take_messages(), [""; 0], "this is no news");
        assert_eq!(hand.inputs.deadline(), Some(hand.now + SECOND));
    }
    let pad = Pad::new();
    assert_eq!(pad.path, path, "the lowest free number is used");
    pad.key(TRIGGER, true);
    hand.now += SECOND;
    assert_eq!(hand.changes(), [], "it was down before anyone looked");
    assert!(hand.inputs.is_connected(0) && hand.inputs.is_connected(1));
    assert_eq!(
        hand.inputs.take_messages(),
        [format!("{} is there", path.display())]
    );
    assert_eq!(hand.inputs.deadline(), None);
    pad.key(TRIGGER, false);
    pad.key(TRIGGER, true);
    assert_eq!(hand.changes(), [Press(0)]);
}

#[test]
#[ignore = "needs /dev/uinput"]
fn tells_of_a_button_that_a_device_does_not_have() {
    let _alone = alone();
    let pad = Pad::new();
    let mut hand = Hand::new(&[(&pad.path, 276), (&pad.path, TRIGGER)]);
    let expected = format!("{} has no BTN_EXTRA", pad.path.display());
    assert_eq!(hand.inputs.take_messages(), [expected]);
    pad.key(TRIGGER, true);
    assert_eq!(hand.changes(), [Press(1)]);
}

#[test]
fn tells_once_why_a_device_cannot_be_used() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("event7");
    let mut hand = Hand::new(&[(&path, 1)]);
    let mut check = |expected: &[&str]| {
        let messages: Vec<_> = expected
            .iter()
            .map(|text| format!("{} {text}", path.display()))
            .collect();
        assert_eq!(hand.inputs.take_messages(), messages);
        assert!(!hand.inputs.is_connected(0));
        assert_eq!(hand.inputs.deadline(), Some(hand.now + SECOND));
        hand.now += Duration::from_millis(999);
        assert_eq!(hand.changes(), []);
        assert_eq!(
            hand.inputs.take_messages(),
            [""; 0],
            "it is too early to try again"
        );
        hand.now += MS;
        assert_eq!(hand.changes(), []);
    };
    check(&[]);
    check(&["cannot be used: No such file or directory"]);
    check(&[]);
    std::os::unix::fs::symlink("/dev/null", &path).unwrap();
    check(&[]);
    check(&[]);
    check(&["cannot be used: Inappropriate ioctl for device"]);
    check(&[]);
    // Something that lasts only for a moment is not worth a word.
    std::fs::remove_file(&path).unwrap();
    check(&[]);
    std::os::unix::fs::symlink("/dev/null", &path).unwrap();
    check(&[]);
    check(&[]);
    std::fs::remove_file(&path).unwrap();
    check(&["cannot be used: Inappropriate ioctl for device"]);
    check(&[]);
    check(&["cannot be used: No such file or directory"]);
}
