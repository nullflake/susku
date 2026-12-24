//! The whole program with buttons of a virtual game controller.

use std::fmt::Write;
use std::thread::sleep;
use std::time::{Duration, Instant};

use susku::status::Sound::{Muted, Open};

use crate::pad::{Pad, THUMB, TRIGGER, alone};
use crate::session::{Service, Session};

const MS: Duration = Duration::from_millis(1);

fn configure(session: &Session, pad: &Pad, options: &str, buttons: &[(u16, &str)]) {
    let mut text = format!("{options}\n");
    for (key, action) in buttons {
        let device = pad.path.display();
        writeln!(
            text,
            "[[buttons]]\ndevice = \"{device}\"\nkey = {key}\naction = \"{action}\""
        )
        .unwrap();
    }
    session.configure(&text);
}

fn held(service: &Service) -> Vec<(bool, bool)> {
    service
        .ask("status")
        .buttons
        .iter()
        .map(|b| (b.connected, b.held))
        .collect()
}

#[test]
#[ignore = "needs /dev/uinput"]
fn opens_while_the_button_is_held() {
    let _alone = alone();
    let session = Session::new();
    session.create("mic", true);
    session.create("other", true);
    session.create("filter", false);
    session.set_default("mic");
    let pad = Pad::new();
    configure(&session, &pad, "", &[(TRIGGER, "talk")]);
    let service = session.serve();
    assert_eq!(held(&service), [(true, false)]);
    let silent = [("mic", true), ("other", true), ("filter", false)];
    let open = silent.map(|(name, _)| (name, false));
    let mut slowest = Duration::ZERO;
    for _ in 0..30 {
        for (down, expected) in [(true, &open), (false, &silent)] {
            let start = Instant::now();
            pad.key(TRIGGER, down);
            session.expect(expected);
            slowest = slowest.max(start.elapsed());
        }
    }
    assert!(slowest < 100 * MS, "{slowest:?}");
    eprintln!("the slowest change took {slowest:?}, with the time to look at it");

    pad.key(TRIGGER, true);
    service.expect(Open);
    assert_eq!(held(&service), [(true, true)]);
    assert!(!service.ask("status").manual);
    // Another default source does not matter while the button is held, but a
    // virtual one also counts.
    session.set_default("other");
    session.set_default("filter");
    sleep(100 * MS);
    session.expect(&open);
    pad.key(TRIGGER, false);
    session.expect(&[("mic", true), ("other", true), ("filter", true)]);
    pad.key(TRIGGER, true);
    session.expect(&open);
    // The microphones are not kept open by a button that has gone.
    drop(pad);
    session.expect(&[("mic", true), ("other", true), ("filter", true)]);
    assert_eq!(held(&service), [(false, false)]);
    assert!(service.message().ends_with(" is gone: No such device"));
    service.is_quiet();
}

#[test]
#[ignore = "needs /dev/uinput"]
fn a_held_button_outlasts_pipewire() {
    let _alone = alone();
    let mut session = Session::new();
    session.create("mic", true);
    let pad = Pad::new();
    configure(&session, &pad, "", &[(TRIGGER, "talk")]);
    let mut service = session.serve();
    pad.key(TRIGGER, true);
    session.expect(&[("mic", false)]);
    session.pipewire = None;
    session.wireplumber = None;
    session.start();
    session.create("mic", true);
    session.expect(&[("mic", false)]);
    service.expect(Open);
    // It has been released meanwhile.
    session.pipewire = None;
    session.wireplumber = None;
    pad.key(TRIGGER, false);
    session.start();
    session.create("mic", true);
    session.expect(&[("mic", true)]);
    pad.key(TRIGGER, true);
    session.expect(&[("mic", false)]);
    // The end of the service counts for more than the button.
    service.process.signal(libc::SIGTERM);
    assert!(service.end());
    assert_eq!(session.muted("mic"), Some(true));
    // One that is held at the start does not count until it is released.
    let service = session.serve();
    sleep(50 * MS);
    assert_eq!(service.ask("status").state, Muted);
    pad.key(TRIGGER, false);
    pad.key(TRIGGER, true);
    session.expect(&[("mic", false)]);
}

#[test]
#[ignore = "needs /dev/uinput"]
fn delays_and_limits_are_kept() {
    let _alone = alone();
    let session = Session::new();
    session.create("mic", true);
    let pad = Pad::new();
    let options = "releaseDelayMs = 300\nholdLimitSeconds = 1";
    configure(
        &session,
        &pad,
        options,
        &[(TRIGGER, "talk"), (THUMB, "mute")],
    );
    let service = session.serve();
    let time = |down: bool, expected: bool| {
        let start = Instant::now();
        pad.key(TRIGGER, down);
        session.expect(&[("mic", expected)]);
        start.elapsed()
    };
    assert!(time(true, false) < 100 * MS);
    let delay = time(false, true);
    assert!(delay >= 300 * MS && delay < 400 * MS, "{delay:?}");
    let start = Instant::now();
    pad.key(TRIGGER, true);
    session.expect(&[("mic", false)]);
    session.expect(&[("mic", true)]);
    let limit = start.elapsed();
    assert!(limit >= 1000 * MS && limit < 1100 * MS, "{limit:?}");
    pad.key(TRIGGER, false);
    sleep(50 * MS);
    assert_eq!(
        service.ask("status").state,
        Muted,
        "there is no delay after that"
    );
    // A mute button counts for more, and then the other one counts again.
    pad.key(TRIGGER, true);
    session.expect(&[("mic", false)]);
    pad.key(THUMB, true);
    session.expect(&[("mic", true)]);
    assert_eq!(held(&service), [(true, true); 2]);
    let shown = || {
        let output = session.susku(&["status"]).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let device = pad.path.display();
    let lines = |action, state| format!("  BTN_{action} on {device}: {state}\n");
    let both = lines("TRIGGER", "talk, held") + &lines("THUMB", "mute, held");
    assert!(
        shown().ends_with(&format!("Buttons:\n{both}")),
        "{}",
        shown()
    );
    assert_eq!(service.ask("unmute").state, Muted);
    pad.key(THUMB, false);
    session.expect(&[("mic", false)]);
    pad.key(TRIGGER, false);
    session.expect(&[("mic", true)]);
    let both = lines("TRIGGER", "talk") + &lines("THUMB", "mute");
    assert!(
        shown().ends_with(&format!("Buttons:\n{both}")),
        "{}",
        shown()
    );
}

#[test]
#[ignore = "needs /dev/uinput"]
fn a_toggle_button_and_commands_work_together() {
    let _alone = alone();
    let session = Session::new();
    session.create("mic", true);
    let pad = Pad::new();
    configure(&session, &pad, "", &[(TRIGGER, "talk"), (THUMB, "toggle")]);
    let service = session.serve();
    let tap = |key| {
        pad.key(key, true);
        pad.key(key, false);
    };
    tap(THUMB);
    session.expect(&[("mic", false)]);
    service.expect(Open);
    assert!(service.ask("status").manual);
    tap(THUMB);
    session.expect(&[("mic", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    // Using the talk button ends it.
    tap(TRIGGER);
    session.expect(&[("mic", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    pad.key(TRIGGER, true);
    pad.key(THUMB, true);
    session.expect(&[("mic", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    pad.key(TRIGGER, false);
    session.expect(&[("mic", true)]);
    assert_eq!(held(&service), [(true, false), (true, true)]);
}

#[test]
#[ignore = "needs /dev/uinput"]
fn a_flood_of_motion_does_not_wake_it_up() {
    let _alone = alone();
    let session = Session::new();
    session.create("mic", true);
    let pad = Pad::new();
    configure(&session, &pad, "", &[(TRIGGER, "talk")]);
    let service = session.serve();
    service.rest();
    let before = service.effort();
    let start = Instant::now();
    let mut count = 0;
    while start.elapsed() < 500 * MS {
        pad.send(&[(3, 0, count % 1000)]);
        count += 1;
    }
    assert_eq!(service.effort(), before, "{count} events");
    pad.key(TRIGGER, true);
    session.expect(&[("mic", false)]);
    // Now it looks once a second whether the button is still held.
    for _ in 0..2000 {
        pad.send(&[(3, 0, count % 1000)]);
        count += 1;
    }
    pad.key(TRIGGER, false);
    session.expect(&[("mic", true)]);
}

#[test]
#[ignore = "needs /dev/uinput"]
fn buttons_can_be_found() {
    let _alone = alone();
    let session = Session::empty();
    let pad = Pad::new();
    let devices = std::fs::read_dir("/dev/input").unwrap().flatten();
    let events = devices.filter(|d| d.file_name().to_string_lossy().starts_with("event"));
    let refused = events.filter(|device| {
        let result = std::fs::File::open(device.path());
        result.is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
    });
    let refused = refused.count();
    let service = session.launch(
        session
            .susku(&["detect"])
            .stdout(std::process::Stdio::piped()),
    );
    if refused > 0 {
        let hint = format!("{refused} devices can only be read by root");
        assert_eq!(service.message(), hint);
    }
    assert_eq!(service.message(), "Press the button. Ctrl+C ends this.");
    pad.key(THUMB, true);
    pad.send(&[(1, THUMB, 2)]);
    pad.key(THUMB, false);
    pad.key(TRIGGER, true);
    let mut service = service;
    let mut output = service.process.0.stdout.take().unwrap();
    let mut text = String::new();
    let expected = ["BTN_THUMB", "BTN_TRIGGER"]
        .map(|key| format!("\ndevice = \"{}\"\nkey = \"{key}\"\n", pad.path.display()));
    while text.len() < expected.concat().len() {
        let mut buffer = [0; 1000];
        let length = std::io::Read::read(&mut output, &mut buffer).unwrap();
        assert!(length > 0, "{text}");
        text += std::str::from_utf8(&buffer[..length]).unwrap();
    }
    assert_eq!(text, expected.concat());
}
