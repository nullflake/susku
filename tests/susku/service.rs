//! The whole program with a real PipeWire, but without hardware.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixListener, UnixStream};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

use susku::status::Sound::{self, Muted, Open, Unknown};
use susku::status::Status;

use crate::session::{Process, Session, eventually};

const MS: Duration = Duration::from_millis(1);

/// The time after which a change counts as one of the user.
const SETTLED: Duration = Duration::from_millis(2100);

fn states(status: &Status) -> Vec<(&str, bool, Option<bool>)> {
    let microphones = status.microphones.iter();
    let mut states: Vec<_> = microphones
        .map(|m| (m.name.as_str(), m.default, m.muted))
        .collect();
    states.sort_unstable();
    states
}

#[test]
fn mutes_and_opens_every_microphone() {
    let session = Session::new();
    session.create("one", true);
    session.create("two", true);
    session.create("filter", false);
    session.set_default("one");
    session.expect(&[("one", false), ("two", false), ("filter", false)]);
    session.configure("");
    let service = session.serve();
    session.expect(&[("one", true), ("two", true), ("filter", false)]);
    let status = service.ask("status");
    assert_eq!((status.state, status.manual), (Muted, false));
    assert_eq!(
        states(&status),
        [("one", true, Some(true)), ("two", false, Some(true))]
    );
    assert_eq!(status.microphones[0].description, "The one");
    // An answer comes when it has been done.
    let status = service.ask("unmute");
    assert_eq!((status.state, status.manual), (Open, true));
    assert_eq!(
        [session.muted("one"), session.muted("two")],
        [Some(false); 2]
    );
    let status = service.ask("mute");
    assert_eq!((status.state, status.manual), (Muted, false));
    assert_eq!(
        [session.muted("one"), session.muted("two")],
        [Some(true); 2]
    );
    assert_eq!(service.ask("toggle").state, Open);
    // One that comes later is treated in the same way.
    session.create("three", true);
    session.expect(&[("three", false)]);
    assert_eq!(service.ask("toggle").state, Muted);
    session.expect(&[
        ("one", true),
        ("two", true),
        ("three", true),
        ("filter", false),
    ]);
    session.create("four", true);
    session.expect(&[("four", true)]);
    session.destroy("two");
    eventually("it is no longer listed", || {
        let status = service.ask("status");
        (states(&status)
            .iter()
            .map(|state| state.0)
            .eq(["four", "one", "three"]))
        .then_some(())
    });
    assert_eq!(service.ask("toggle").state, Open);
    service.is_quiet();
    assert!(service.stop());
    session.expect(&[
        ("one", true),
        ("three", true),
        ("four", true),
        ("filter", false),
    ]);
}

#[test]
fn nothing_but_sources_is_touched() {
    let session = Session::new();
    session.create("mic", true);
    // These belong to a card as well.
    let class = |class| format!("device.id=4242 media.class={class}");
    session.create_with("speaker", &class("Audio/Sink"));
    session.create_with("internal", &class("Audio/Source/Internal"));
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    // The default sink is told in the same place as the default source.
    for (subject, key) in [("0", "default.audio.sink"), ("42", "default.audio.source")] {
        let value = "{\"name\":\"other\"}";
        session.succeed("pw-metadata", &[subject, key, value]);
    }
    sleep(100 * MS);
    let status = service.ask("status");
    assert_eq!(status.state, Open);
    assert_eq!(states(&status), [("mic", true, Some(false))]);
    assert_eq!(service.ask("mute").state, Muted);
    session.expect(&[("mic", true), ("speaker", false), ("internal", false)]);
    service.is_quiet();
}

#[test]
fn a_request_for_a_microphone_that_has_just_gone_does_no_harm() {
    let session = Session::new();
    session.create("mic", true);
    session.create("gone", true);
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true), ("gone", true)]);
    let id = session.id("gone");
    let mut remover = session.console("pw-cli.log", &id);
    // PipeWire removes it before it hears what the service wants from it.
    let pipewire = session.pipewire.as_ref().unwrap();
    pipewire.signal(libc::SIGSTOP);
    remover.say(&format!("destroy {id}"));
    sleep(100 * MS);
    service.ask_later("unmute");
    sleep(100 * MS);
    pipewire.signal(libc::SIGCONT);
    session.expect(&[("mic", false)]);
    service.expect(Open);
    let status = service.ask("status");
    assert_eq!(states(&status), [("mic", true, Some(false))]);
    service.is_quiet();
}

#[test]
fn a_virtual_source_counts_while_it_is_the_default_one() {
    let session = Session::new();
    session.create("mic", true);
    session.create("filter", false);
    session.create("silent", false);
    session.set_muted("silent", true);
    session.set_default("filter");
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true), ("filter", true), ("silent", true)]);
    let status = service.ask("unmute");
    assert_eq!(
        states(&status),
        [("filter", true, Some(false)), ("mic", false, Some(false))]
    );
    // An opening is only meant for one of them.
    session.set_default("silent");
    session.expect(&[("mic", true), ("filter", false), ("silent", true)]);
    service.ask("unmute");
    session.expect(&[("mic", false), ("filter", false), ("silent", false)]);
    session.set_default("mic");
    session.expect(&[("mic", true), ("filter", false), ("silent", true)]);
    let status = service.ask("status");
    assert_eq!(states(&status), [("mic", true, Some(true))]);
}

#[test]
fn other_programs_can_change_the_default_microphone() {
    let session = Session::new();
    session.create("mic", true);
    session.create("other", true);
    session.set_default("mic");
    session.configure("");
    let service = session.serve();
    // It has just appeared, so this could be the session manager.
    session.set_muted("mic", false);
    session.expect(&[("mic", true)]);
    assert_eq!(service.ask("status").state, Muted);
    sleep(SETTLED);
    session.set_muted("mic", false);
    session.expect(&[("mic", false), ("other", false)]);
    service.expect(Open);
    assert!(service.ask("status").manual);
    session.set_muted("mic", true);
    session.expect(&[("mic", true), ("other", true)]);
    service.expect(Muted);
    // Nobody opens another one.
    session.set_muted("other", false);
    session.expect(&[("mic", true), ("other", true)]);
    assert_eq!(service.ask("status").state, Muted);
    service.is_quiet();
}

#[test]
fn survives_the_end_of_pipewire() {
    let mut session = Session::empty();
    session.configure("");
    let service = session.start_service();
    let status = service.ask("status");
    assert_eq!((status.state, status.microphones.len()), (Unknown, 0));
    assert_eq!(service.message(), "PipeWire cannot be reached");
    session.start_pipewire();
    session.create("mic", true);
    // Even without a session manager, but then there is no default source.
    session.expect(&[("mic", true)]);
    assert_eq!(service.message(), "Connected to PipeWire");
    service.expect(Muted);
    assert_eq!(service.ask("unmute").state, Open);
    session.expect(&[("mic", false)]);
    session.start_wireplumber();
    session.expect(&[("mic", true)]);
    service.wait_for_default();
    for _ in 0..2 {
        assert_eq!(service.ask("unmute").state, Open);
        session.pipewire = None;
        session.wireplumber = None;
        assert!(
            service
                .message()
                .starts_with("The connection to PipeWire is lost: ")
        );
        service.expect(Unknown);
        assert_eq!(service.ask("toggle").state, Unknown);
        session.start();
        session.create("mic", true);
        session.expect(&[("mic", true)]);
        assert_eq!(service.message(), "Connected to PipeWire");
        service.expect(Muted);
        service.wait_for_default();
    }
    session.pipewire = None;
    let mut service = service;
    service.process.signal(libc::SIGTERM);
    assert!(service.end(), "without PipeWire, nothing is open");
}

/// Send so many files at once that the library of PipeWire gives up on the
/// connection. It does the same if it is reset, but nobody can time that.
fn overwhelm(stream: &UnixStream) {
    let files = [stream.as_raw_fd(); 60];
    let size = size_of_val(&files) as u32;
    let mut byte = 0u8;
    let mut data = libc::iovec {
        iov_base: (&raw mut byte).cast(),
        iov_len: 1,
    };
    let mut control = [0u64; 100];
    // SAFETY: the lengths belong to the buffers, which outlive the call.
    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &raw mut data;
        message.msg_iovlen = 1;
        message.msg_control = control.as_mut_ptr().cast();
        message.msg_controllen = libc::CMSG_SPACE(size) as _;
        let header = libc::CMSG_FIRSTHDR(&raw const message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(size) as _;
        libc::CMSG_DATA(header)
            .cast::<[libc::c_int; 60]>()
            .write_unaligned(files);
        assert_eq!(libc::sendmsg(stream.as_raw_fd(), &raw const message, 0), 1);
    }
}

#[test]
fn a_connection_can_end_in_several_ways() {
    let session = Session::empty();
    session.configure("");
    let service = session.launch(&mut session.susku(&["run"]));
    assert_eq!(service.message(), "PipeWire cannot be reached");
    sleep(1200 * MS);
    service.is_quiet();
    let listener = UnixListener::bind(session.path("run/pipewire-0")).unwrap();
    listener.set_nonblocking(true).unwrap();
    assert_eq!(service.message(), "Connected to PipeWire");
    let mut connected = Vec::new();
    let ways: [fn(UnixStream); 5] = [
        drop,
        drop,
        drop,
        |stream| {
            overwhelm(&stream);
            // It is not told of this any more.
            sleep(700 * MS);
        },
        drop,
    ];
    for end in ways {
        let (stream, _) = eventually("it connects", || listener.accept().ok());
        connected.push(Instant::now());
        sleep(20 * MS);
        end(stream);
        let lost = "The connection to PipeWire is lost: connection error";
        assert_eq!(service.message(), lost);
        assert_eq!(service.message(), "Connected to PipeWire");
    }
    // There is a pause of 500 ms before each of them, but this test can be late.
    let time = connected[3] - connected[0];
    assert!(time > 900 * MS, "{time:?}");
    service.is_quiet();
}

#[test]
fn a_hanging_session_manager_does_not_keep_microphones_open() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    let service = session.serve();
    assert_eq!(service.ask("unmute").state, Open);
    let manager = session.wireplumber.as_ref().unwrap();
    service.rest();
    manager.signal(libc::SIGSTOP);
    assert_eq!(service.ask("mute").state, Muted);
    session.expect(&[("mic", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    // The next one cannot learn of the default source, but it can mute.
    let mut service = service;
    service.process.signal(libc::SIGKILL);
    assert!(!service.end());
    drop(service);
    session.expect(&[("mic", false)]);
    let start = Instant::now();
    let service = session.launch(&mut session.susku(&["run"]));
    session.expect(&[("mic", true)]);
    assert!(start.elapsed() < 1000 * MS, "{:?}", start.elapsed());
    // Nothing opens while it is not clear what is going on.
    let status = service.ask("unmute");
    assert_eq!(states(&status), [("mic", false, Some(true))]);
    service.ask("mute");
    manager.signal(libc::SIGCONT);
    eventually("the default source is known", || {
        service.ask("status").microphones[0].default.then_some(())
    });
    assert_eq!(service.ask("status").state, Muted);
    assert_eq!(service.ask("unmute").state, Open);
    service.is_quiet();
}

#[test]
fn a_hanging_pipewire_is_not_taken_for_silence() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    let pipewire = session.pipewire.as_ref().unwrap();
    pipewire.signal(libc::SIGSTOP);
    let mut service = session.start_service();
    let status = service.ask("status");
    assert_eq!((status.state, status.microphones.len()), (Unknown, 0));
    assert_eq!(
        run(&session, &["status"]),
        (
            false,
            "Microphones: unknown\nButtons:\n".into(),
            String::new()
        )
    );
    let start = Instant::now();
    service.process.signal(libc::SIGTERM);
    assert!(!service.end() && start.elapsed() < 2000 * MS);
    let problem = "susku: Some microphones may still be open";
    assert_eq!(service.message(), problem);
    let expected = (false, String::new(), format!("{problem}\n"));
    assert_eq!(run(&session, &["mute-all"]), expected);
    // It does its work as soon as that is possible.
    let service = session.launch(&mut session.susku(&["run"]));
    sleep(100 * MS);
    pipewire.signal(libc::SIGCONT);
    session.expect(&[("mic", true)]);
    service.expect(Muted);
    service.is_quiet();
}

/// The session manager does this with some sound cards, and all headsets.
#[test]
fn a_part_of_a_card_can_belong_to_a_hanging_program() {
    let session = Session::new();
    let program = session.host("remote", "device.id=4242");
    session.create("mic", true);
    // PipeWire carries out the requests of a program one after the other.
    assert!(session.id("remote").parse::<u32>().unwrap() < session.id("mic").parse().unwrap());
    session.set_default("mic");
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true), ("remote", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    session.expect(&[("mic", false), ("remote", false)]);
    service.rest();
    program.signal(libc::SIGSTOP);
    let start = Instant::now();
    service.ask_later("mute");
    session.expect(&[("mic", true)]);
    assert!(start.elapsed() < 1000 * MS, "{:?}", start.elapsed());
    service.is_quiet();
    // The service starts while it hangs, and may not get to know everything.
    drop(service);
    session.set_muted("mic", false);
    let service = session.start_service();
    session.expect(&[("mic", true)]);
    program.signal(libc::SIGCONT);
    session.expect(&[("mic", true), ("remote", true)]);
    service.expect(Muted);
    service.is_quiet();
}

#[test]
fn a_source_of_a_hanging_program_does_not_keep_others_open() {
    let session = Session::new();
    session.create("mic", true);
    let program = session.host("remote", "");
    session.set_default("remote");
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true), ("remote", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    session.expect(&[("mic", false), ("remote", false)]);
    service.rest();
    program.signal(libc::SIGSTOP);
    for _ in 0..3 {
        service.ask("mute");
        session.expect(&[("mic", true)]);
        service.ask("unmute");
    }
    service.ask("mute");
    program.signal(libc::SIGCONT);
    session.expect(&[("mic", true), ("remote", true)]);
    service.expect(Muted);

    // The end does not wait for it, but does not call that a success.
    assert_eq!(service.ask("unmute").state, Open);
    service.rest();
    program.signal(libc::SIGSTOP);
    let mut service = service;
    let start = Instant::now();
    service.process.signal(libc::SIGTERM);
    assert!(!service.end());
    let time = start.elapsed();
    assert!(time >= 500 * MS && time < 2000 * MS, "{time:?}");
    assert_eq!(session.muted("mic"), Some(true));
    assert_eq!(
        service.message(),
        "susku: Some microphones may still be open"
    );
}

/// It still carries out what it has been told before, however late that is.
#[test]
fn what_a_hanging_program_does_later_is_nobodys_wish() {
    let session = Session::new();
    session.create("mic", true);
    let program = session.host("remote", "");
    session.set_default("remote");
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true), ("remote", true)]);
    service.rest();
    program.signal(libc::SIGSTOP);
    service.ask_later("unmute");
    sleep(50 * MS);
    service.ask_later("mute");
    // By then, no change is taken for one that comes with something new.
    sleep(3000 * MS);
    session.expect(&[("mic", true)]);
    program.signal(libc::SIGCONT);
    for _ in 0..20 {
        sleep(10 * MS);
        assert_eq!(session.muted("mic"), Some(true));
    }
    session.expect(&[("mic", true), ("remote", true)]);
    assert_eq!(service.ask("status").state, Muted);
}

#[test]
fn a_hanging_program_that_nobody_uses_any_more_is_no_obstacle() {
    let session = Session::new();
    session.create("mic", true);
    let program = session.host("remote", "");
    session.set_default("remote");
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true), ("remote", true)]);
    service.rest();
    program.signal(libc::SIGSTOP);
    session.set_default("mic");
    eventually("the new default source is known", || {
        let microphones = service.ask("status").microphones;
        (microphones.len() == 1 && microphones[0].default).then_some(())
    });
    sleep(500 * MS);
    let start = Instant::now();
    service.ask_later("unmute");
    session.expect(&[("mic", false)]);
    assert!(start.elapsed() < 1000 * MS, "{:?}", start.elapsed());
    assert_eq!(service.ask("mute").state, Muted);
    // It still gets back its own state.
    program.signal(libc::SIGCONT);
    session.expect(&[("mic", true), ("remote", false)]);
}

#[test]
fn a_source_that_does_not_tell_whether_it_is_muted_is_no_obstacle() {
    let session = Session::new();
    session.create("mic", true);
    let properties = "{ factory.name=support.null-audio-sink node.name=raw \
                      node.description=\"The raw\" media.class=Audio/Source \
                      object.linger=true device.id=4242 }";
    session.succeed("pw-cli", &["create-node", "spa-node-factory", properties]);
    session.id("raw");
    assert_eq!(session.muted("raw"), None);
    session.configure("");
    let service = session.serve();
    session.expect(&[("mic", true)]);
    // An answer that is overdue would take longer than all of this.
    let start = Instant::now();
    assert_eq!(service.ask("status").state, Unknown);
    let lines = |state| {
        format!("Microphones: unknown\n  The mic: {state}, default\n  The raw: unknown\nButtons:\n")
    };
    assert_eq!(
        run(&session, &["status"]),
        (false, lines("muted"), String::new())
    );
    assert_eq!(service.ask("unmute").state, Open);
    session.expect(&[("mic", false)]);
    assert_eq!(service.ask("mute").state, Unknown);
    session.expect(&[("mic", true)]);
    assert!(start.elapsed() < 1000 * MS, "{:?}", start.elapsed());
    service.is_quiet();
    assert!(service.stop());
}

#[test]
fn ends_with_muted_microphones() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        let mut service = session.serve();
        assert_eq!(service.ask("unmute").state, Open);
        session.expect(&[("mic", false)]);
        service.process.signal(signal);
        assert!(service.end());
        assert_eq!(session.muted("mic"), Some(true));
        service.is_quiet();
    }
}

#[test]
fn there_is_one_service_at_a_time() {
    let session = Session::new();
    session.configure("");
    let mut service = session.serve();
    let output = session.susku(&["run"]).output().unwrap();
    assert!(!output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "susku: Susku is running already\n"
    );
    assert_eq!(service.ask("status").state, Muted);
    let mode = |name| session.path(name).metadata().unwrap().permissions().mode();
    assert_eq!(
        mode("run/susku") & 0o777,
        0o700,
        "nobody else can command it"
    );
    // What it leaves behind when it is killed does not matter.
    service.process.signal(libc::SIGKILL);
    assert!(!service.end());
    assert!(session.path("run/susku/control").exists());
    assert_eq!(session.serve().ask("status").state, Muted);
}

#[test]
fn mute_all_needs_no_service() {
    let mut session = Session::empty();
    let run = |session: &Session| {
        let start = Instant::now();
        let output = session.susku(&["mute-all"]).output().unwrap();
        let text = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.stdout, b"");
        (output.status.success(), text, start.elapsed())
    };
    let (success, text, time) = run(&session);
    assert!(
        success && text.is_empty() && time < 1500 * MS,
        "{text} {time:?}"
    );
    session.start();
    let (success, text, time) = run(&session);
    assert!(
        success && text.is_empty() && time < 1500 * MS,
        "{text} {time:?}"
    );
    session.create("mic", true);
    session.create("filter", false);
    session.create("unused", false);
    session.set_default("filter");
    let (success, text, time) = run(&session);
    // It listens for a moment, because PipeWire can be done before the session
    // manager has told which one is the default source.
    assert!(
        success && text.is_empty() && time > 50 * MS && time < 1500 * MS,
        "{text} {time:?}"
    );
    let expected = [("mic", true), ("filter", true), ("unused", false)];
    assert_eq!(
        expected.map(|(name, _)| session.muted(name)),
        expected.map(|(_, m)| Some(m))
    );

    // It mutes as much as possible, but not everything is known.
    session.set_muted("mic", false);
    session.wireplumber.as_ref().unwrap().signal(libc::SIGSTOP);
    let (success, text, time) = run(&session);
    assert_eq!(session.muted("mic"), Some(true));
    assert_eq!(text, "susku: Some microphones may still be open\n");
    assert!(!success && time > 1900 * MS && time < 5000 * MS, "{time:?}");
}

/// What systemd hears within this time.
fn heard(socket: &UnixDatagram, time: Duration) -> Vec<String> {
    let mut buffer = [0; 100];
    let mut messages = Vec::new();
    let start = Instant::now();
    loop {
        // This can be late, so in the end it takes everything that is there.
        let rest = time.saturating_sub(start.elapsed());
        socket.set_nonblocking(rest.is_zero()).unwrap();
        socket.set_read_timeout(Some(rest.max(MS))).unwrap();
        match socket.recv(&mut buffer) {
            Ok(length) => messages.push(String::from_utf8_lossy(&buffer[..length]).into_owned()),
            Err(_) if rest.is_zero() => return messages,
            Err(_) => {}
        }
    }
}

#[test]
fn tells_systemd_what_it_does() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    let path = session.path("run/notify");
    let socket = UnixDatagram::bind(&path).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut buffer = [0; 100];
    let mut next = || {
        let length = socket.recv(&mut buffer).unwrap();
        String::from_utf8_lossy(&buffer[..length]).into_owned()
    };
    let mut command = session.susku(&["run"]);
    let mut service = session.launch(
        command
            .env("NOTIFY_SOCKET", &path)
            .env("WATCHDOG_USEC", "200000"),
    );
    // The microphones are muted when the start is over.
    eventually("it is ready", || (next() == "READY=1").then_some(()));
    assert_eq!(session.muted("mic"), Some(true));
    // What has been said by now does not count.
    heard(&socket, 20 * MS);
    let start = Instant::now();
    let messages = heard(&socket, 1000 * MS);
    assert!(
        messages.iter().all(|message| message == "WATCHDOG=1"),
        "{messages:?}"
    );
    // Twice as often as necessary.
    let pause = start.elapsed() / messages.len().try_into().unwrap();
    assert!(pause > 80 * MS && pause < 160 * MS, "{pause:?}");
    // It does not work any more, and then it does.
    service.process.signal(libc::SIGSTOP);
    heard(&socket, 20 * MS);
    assert_eq!(heard(&socket, 300 * MS), [""; 0]);
    service.process.signal(libc::SIGCONT);
    assert!(!heard(&socket, 300 * MS).is_empty());
    service.process.signal(libc::SIGTERM);
    assert!(service.end());
    let messages = heard(&socket, 20 * MS);
    assert_eq!(
        messages
            .iter()
            .filter(|message| *message == "STOPPING=1")
            .count(),
        1
    );
}

#[test]
fn the_start_ends_in_any_case() {
    // The kernel removes the @ and puts a zero byte there.
    let name = format!("susku-test-{}", std::process::id());
    let address = SocketAddr::from_abstract_name(&name).unwrap();
    let socket = UnixDatagram::bind_addr(&address).unwrap();
    let mut session = Session::empty();
    session.configure("");
    let launch = |session: &Session| {
        let mut command = session.susku(&["run"]);
        command.env("NOTIFY_SOCKET", format!("@{name}"));
        // This is about another process.
        command
            .env("WATCHDOG_USEC", "20000")
            .env("WATCHDOG_PID", "1");
        let start = Instant::now();
        let service = session.launch(&mut command);
        eventually("it is ready", || {
            (heard(&socket, 10 * MS) == ["READY=1"]).then_some(())
        });
        let time = start.elapsed();
        assert_eq!(heard(&socket, 60 * MS), [""; 0]);
        drop(service);
        time
    };
    assert!(
        launch(&session) < 1500 * MS,
        "without PipeWire, there is nothing to wait for"
    );
    session.start();
    assert!(launch(&session) < 1500 * MS);
    session.wireplumber.as_ref().unwrap().signal(libc::SIGSTOP);
    let time = launch(&session);
    assert!(time >= 2000 * MS && time < 5000 * MS, "{time:?}");
}

fn run(session: &Session, arguments: &[&str]) -> (bool, String, String) {
    let output = session.susku(arguments).output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (
        output.status.success(),
        text(output.stdout),
        text(output.stderr),
    )
}

#[test]
fn the_command_line_shows_and_changes_the_state() {
    let session = Session::new();
    let missing = "susku: Susku is not running\n";
    for command in ["status", "mute", "unmute", "toggle"] {
        assert_eq!(
            run(&session, &[command]),
            (false, String::new(), missing.into())
        );
    }
    session.configure(
        "[[buttons]]\ndevice = \"/dev/input/event9999\"\nkey = 276\n\
         [[buttons]]\ndevice = \"/dev/input/event9999\"\nkey = 84\naction = \"mute\"\n",
    );
    let service = session.serve();
    let buttons = "Buttons:\n  BTN_EXTRA on /dev/input/event9999: talk, not connected\n  \
                   84 on /dev/input/event9999: mute, not connected\n";
    let good = |text: &str| (true, text.to_owned(), String::new());
    let bad = |text: &str| (false, text.to_owned(), String::new());
    assert_eq!(
        run(&session, &["status"]),
        good(&format!("Microphones: muted\n{buttons}"))
    );
    assert_eq!(run(&session, &["mute"]), good("There is no microphone\n"));
    assert_eq!(run(&session, &["unmute"]), bad("There is no microphone\n"));
    run(&session, &["mute"]);

    session.create("mic", true);
    session.create("other", true);
    session.set_default("mic");
    session.expect(&[("mic", true), ("other", true)]);
    let status = |state: &str, how: &str| {
        good(&format!(
            "Microphones: {state}{how}\n  The mic: {state}, default\n  The other: {state}\n{buttons}"
        ))
    };
    assert_eq!(run(&session, &["status"]), status("muted", ""));
    assert_eq!(run(&session, &["unmute"]), good("Microphones: open\n"));
    assert_eq!(run(&session, &["status"]), status("open", " (manually)"));
    assert_eq!(run(&session, &["mute"]), good("Microphones: muted\n"));
    assert_eq!(run(&session, &["toggle"]), good("Microphones: open\n"));
    assert_eq!(run(&session, &["toggle"]), good("Microphones: muted\n"));
    let (success, json, _) = run(&session, &["status", "--json"]);
    assert!(success && json.ends_with("}\n") && json.lines().count() == 1);
    let expected = serde_json::json!({
        "state": "muted",
        "manual": false,
        "microphones": [
            {"name": "mic", "description": "The mic", "default": true, "muted": true},
            {"name": "other", "description": "The other", "default": false, "muted": true},
        ],
        "buttons": [
            {"device": "/dev/input/event9999", "key": "BTN_EXTRA", "action": "talk",
             "connected": false, "held": false},
            {"device": "/dev/input/event9999", "key": "84", "action": "mute",
             "connected": false, "held": false},
        ],
    });
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json).unwrap(),
        expected
    );
    drop(service);
}

#[test]
fn the_answer_of_the_service_decides_about_success() {
    let session = Session::empty();
    std::fs::create_dir(session.path("run/susku")).unwrap();
    let service = UnixListener::bind(session.path("run/susku/control")).unwrap();
    let ask = |command: &str, answer: &str| {
        let mut asking = session.susku(&[command]);
        let asking = asking.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
        let (mut stream, _) = service.accept().unwrap();
        let mut request = String::new();
        BufReader::new(&stream).read_line(&mut request).unwrap();
        assert_eq!(request, format!("{command}\n"));
        stream.write_all(answer.as_bytes()).unwrap();
        drop(stream);
        let output = asking.unwrap().wait_with_output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        let (shown, problem) = (text(output.stdout), text(output.stderr));
        (output.status.success(), shown, problem)
    };
    let status = |state: &str| {
        let microphone = r#"{"name":"mic","description":"The mic","default":true,"muted":null}"#;
        format!(
            "{{\"state\":\"{state}\",\"manual\":false,\"microphones\":[{microphone}],\"buttons\":[]}}\n"
        )
    };
    for (command, successes) in [
        ("mute", &["muted"][..]),
        ("unmute", &["open"]),
        ("toggle", &["muted", "open"]),
        ("status", &["muted", "open"]),
    ] {
        for state in ["muted", "open", "unknown"] {
            let list = "  The mic: unknown, default\nButtons:\n";
            let list = if command == "status" { list } else { "" };
            let shown = format!("Microphones: {state}\n{list}");
            let expected = (successes.contains(&state), shown, String::new());
            assert_eq!(ask(command, &status(state)), expected, "{command}");
        }
        let silence = "susku: The service does not answer\n";
        assert_eq!(ask(command, ""), (false, String::new(), silence.into()));
        let (success, shown, problem) = ask(command, "nonsense\n");
        assert!(!success && shown.is_empty());
        let start = "susku: The answer of the service is not valid: ";
        assert!(problem.starts_with(start), "{problem}");
    }
}

#[test]
fn the_command_line_explains_itself() {
    let session = Session::empty();
    let (success, usage, errors) = run(&session, &["help"]);
    assert!(success && errors.is_empty());
    assert!(usage.starts_with("Usage: susku <command>\n"));
    for arguments in [
        &["--help"][..],
        &["-h"],
        &["status", "--help"],
        &["run", "-h"],
    ] {
        assert_eq!(
            run(&session, arguments),
            (true, usage.clone(), String::new())
        );
    }
    assert_eq!(run(&session, &[]), (false, String::new(), usage.clone()));
    let version = format!("susku {}\n", env!("CARGO_PKG_VERSION"));
    for arguments in [&["version"][..], &["--version"], &["-V"]] {
        assert_eq!(
            run(&session, arguments),
            (true, version.clone(), String::new())
        );
    }
    for (arguments, problem) in [
        (&["mut"][..], "Unknown command: mut"),
        (&["--json"], "Unknown command: --json"),
        (&[""], "Unknown command: "),
        (&["status", "--jsn"], "Unknown option: --jsn"),
        (&["status", "--json", "now"], "Unknown option: now"),
        (&["mute", "all"], "mute takes no arguments"),
        (&["unmute", "all"], "unmute takes no arguments"),
        (&["toggle", "--json"], "toggle takes no arguments"),
        (&["run", "now"], "run takes no arguments"),
        (&["mute-all", "now"], "mute-all takes no arguments"),
        (&["detect", "now"], "detect takes no arguments"),
        (&["check", "config.toml"], "check takes no arguments"),
    ] {
        let expected = format!("susku: {problem}\n\n{usage}");
        assert_eq!(run(&session, arguments), (false, String::new(), expected));
    }
}

#[test]
fn the_configuration_is_found_and_checked() {
    let session = Session::empty();
    let check = |change: &dyn Fn(&mut Command) -> &mut Command| {
        let mut command = session.susku(&["check"]);
        change(&mut command);
        let output = command.output().unwrap();
        let text = String::from_utf8([output.stdout, output.stderr].concat()).unwrap();
        (output.status.success(), text)
    };
    let missing = |path: &str| {
        let path = session.path(path);
        let reason = "No such file or directory";
        (
            false,
            format!(
                "susku: Cannot read the configuration {}: {reason}\n",
                path.display()
            ),
        )
    };
    let valid = (true, "The configuration is valid\n".to_owned());
    assert_eq!(
        check(&|command| command),
        missing("config/susku/config.toml")
    );
    session.configure("releaseDelayMs = 200");
    assert_eq!(check(&|command| command), valid);
    // Without that variable or with a useless one, it is in the home directory.
    let usual = missing("home/.config/susku/config.toml");
    assert_eq!(
        check(&|command| command.env_remove("XDG_CONFIG_HOME")),
        usual
    );
    assert_eq!(
        check(&|command| command.env("XDG_CONFIG_HOME", "config")),
        usual
    );
    let homeless = check(&|command| command.env_remove("XDG_CONFIG_HOME").env("HOME", ""));
    assert_eq!(
        homeless,
        (false, "susku: The home directory is unknown\n".into())
    );
    // This one comes first.
    let other = session.path("other.toml");
    std::fs::write(&other, "releaseDelayMs = 1\nbuttons = 2").unwrap();
    let (success, text) = check(&|command| command.env("SUSKU_CONFIG", &other));
    let start = format!(
        "susku: In the configuration {}: TOML parse error at line 2",
        other.display()
    );
    assert!(!success && text.starts_with(&start), "{text}");

    // Nothing starts with a configuration that is not valid.
    session.configure("holdLimitSeconds = -1");
    let (success, _, text) = run(&session, &["run"]);
    assert!(!success && text.contains("holdLimitSeconds"), "{text}");
    session.configure("");
    let start = |directory: Option<&std::path::Path>| {
        let mut command = session.susku(&["run"]);
        command
            .env_remove("XDG_RUNTIME_DIR")
            .envs(directory.map(|path| ("XDG_RUNTIME_DIR", path)));
        String::from_utf8(command.output().unwrap().stderr).unwrap()
    };
    assert_eq!(start(None), "susku: XDG_RUNTIME_DIR is not set\n");
    let path = other.join("susku");
    let expected = format!("susku: Cannot use {}: Not a directory\n", path.display());
    assert_eq!(start(Some(&other)), expected);
}

/// The output of a command, line by line.
struct Lines(Process, BufReader<std::process::ChildStdout>);

impl Lines {
    fn new(session: &Session, arguments: &[&str]) -> Self {
        let mut child = session
            .susku(arguments)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self(Process(child), output)
    }

    fn next(&mut self) -> String {
        let mut line = String::new();
        self.1.read_line(&mut line).unwrap();
        line.trim_end().into()
    }
}

#[test]
fn changes_can_be_followed_even_over_a_restart() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    let mut early = Lines::new(&session, &["status", "--follow"]);
    assert_eq!(early.next(), "unknown");
    let service = session.serve();
    let mut words = Lines::new(&session, &["status", "--follow"]);
    let mut json = Lines::new(&session, &["status", "--follow", "--json"]);
    let state = |line: String| serde_json::from_str::<Status>(&line).unwrap().state;
    assert_eq!(words.next(), "muted");
    assert_eq!(state(json.next()), Muted);
    assert_eq!(early.next(), "muted");
    for _ in 0..3 {
        service.ask("unmute");
        assert_eq!([early.next(), words.next()], ["open"; 2]);
        assert_eq!(state(json.next()), Open);
        service.ask("mute");
        assert_eq!([early.next(), words.next()], ["muted"; 2]);
        assert_eq!(state(json.next()), Muted);
    }
    assert!(service.stop());
    assert_eq!([early.next(), words.next()], ["unknown"; 2]);
    assert_eq!(state(json.next()), Sound::Unknown);
    let mut service = session.serve();
    assert_eq!([early.next(), words.next()], ["muted"; 2]);
    assert_eq!(state(json.next()), Muted);
    service.process.signal(libc::SIGKILL);
    assert!(!service.end());
    assert_eq!([early.next(), words.next()], ["unknown"; 2]);
    assert_eq!(state(json.next()), Sound::Unknown);
    let service = session.serve();
    assert_eq!([early.next(), words.next()], ["muted"; 2]);
    // It ends when nobody reads any more. Another test that is just starting a
    // program can still have the pipe for a moment.
    let Lines(mut process, output) = words;
    drop(output);
    let status = eventually("it ends", || {
        service.ask("toggle");
        process.0.try_wait().unwrap()
    });
    assert!(status.success());
}

#[test]
fn nobody_can_disturb_the_service() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    let service = session.serve();
    let connect = || {
        let stream = UnixStream::connect(session.path("run/susku/control")).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
    };
    let talk = |parts: &[&[u8]]| {
        let mut stream = connect();
        for part in parts {
            // It may have hung up already.
            let _ = stream.write_all(part);
            sleep(5 * MS);
        }
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        String::from_utf8(answer).unwrap()
    };
    let refused = "{\"error\":\"unknown request\"}\n";
    for request in [
        &b"\n"[..],
        b"MUTE\n",
        b" mute\n",
        b"mute \n",
        b"mute\r\n",
        b"\xff\xfe\0\n",
    ] {
        assert_eq!(talk(&[request]), refused, "{request:?}");
    }
    assert_eq!(talk(&[&[b'a'; 65]]), refused);
    assert_eq!(talk(&[&[b'a'; 100_000]]), refused);
    assert_eq!(talk(&[&[b'a'; 60], b"\n"]), refused);
    assert!(talk(&[b"sta", b"tus", b"\n"]).starts_with("{\"state\":\"muted\""));
    // Only the first line counts.
    assert_eq!(talk(&[b"status\nunmute\nunmute\n"]).lines().count(), 1);
    assert_eq!(service.ask("status").state, Muted);

    // One closes its side after the request.
    let mut stream = connect();
    stream.write_all(b"status\n").unwrap();
    stream.shutdown(std::net::Shutdown::Write).unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("{\"state\":\"muted\""));

    // Many come and go, or stay without a word.
    let idle: Vec<_> = (0..100).map(|_| connect()).collect();
    assert_eq!(service.ask("status").state, Muted);
    for _ in 0..200 {
        let mut stream = connect();
        stream.write_all(b"follow\n").unwrap();
    }
    assert_eq!(service.ask("status").state, Muted);
    drop(idle);

    // Whatever someone says after that does not matter.
    let mut talkative = connect();
    talkative.write_all(b"follow\nmute\n").unwrap();
    let mut lines = BufReader::new(talkative.try_clone().unwrap()).lines();
    for expected in [Muted, Open, Muted] {
        let status: Status = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert_eq!(status.state, expected);
        talkative.write_all(&[b'\n'; 1000]).unwrap();
        service.ask("toggle");
    }
    service.ask("mute");
    drop((talkative, lines));

    // Nobody is told the same thing twice.
    let mut changes = service.follow();
    assert_eq!(changes.next().unwrap().state, Muted);
    for state in [Open, Muted, Open, Muted] {
        for _ in 0..3 {
            service.ask("status");
        }
        assert_eq!(service.ask("toggle").state, state);
        assert_eq!(changes.next().unwrap().state, state);
    }

    // Someone who does not read gets the latest state in the end.
    let mut slow = connect();
    slow.write_all(b"follow\n").unwrap();
    for _ in 0..3000 {
        service.ask("toggle");
    }
    session.create("last", true);
    session.expect(&[("last", true)]);
    let mut lines = BufReader::new(slow).lines();
    let mut count = 0;
    eventually("the latest state arrives", || {
        count += 1;
        let status: Status = serde_json::from_str(&lines.next()?.unwrap()).unwrap();
        (status.microphones.len() == 2).then_some(())
    });
    assert!(count < 3000, "nobody keeps everything for it");
    service.is_quiet();
}

#[test]
fn it_ends_when_it_cannot_accept_connections() {
    let session = Session::empty();
    session.configure("");
    let mut command = session.command("sh");
    let limited = "ulimit -n 30; exec \"$0\" run";
    command.args(["-c", limited, env!("CARGO_BIN_EXE_susku")]);
    let mut service = session.launch(&mut command);
    let address = session.path("run/susku/control");
    eventually("it starts", || UnixStream::connect(&address).ok());
    // Otherwise it would try again and again.
    let connections: Vec<_> = (0..30).map(|_| UnixStream::connect(&address)).collect();
    let mut messages = std::iter::repeat_with(|| service.message());
    let last = messages.find(|message| message != "PipeWire cannot be reached");
    let problem = "susku: Cannot accept connections: Too many open files";
    assert_eq!(last.as_deref(), Some(problem));
    assert!(!service.end());
    drop(connections);
}

#[test]
fn its_memory_does_not_grow_as_microphones_come_and_go() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    let service = session.serve();
    let listed = |count: usize| {
        eventually(&format!("it knows {count} microphones"), || {
            (service.ask("status").microphones.len() == count).then_some(())
        });
    };
    let mut memory = Vec::new();
    // It keeps a little for the next time, and more after it had to deal with
    // more of them at once. That has an end, unlike a leak.
    while memory.len() < 8 || memory[memory.len() - 1] > memory[memory.len() - 7] + 100 {
        assert!(memory.len() < 25, "{memory:?} kB");
        let mut owner = session.console("pw-cli.log", &session.id("mic"));
        for number in 0..50 {
            owner.say(&format!(
                "create-node adapter {{ factory.name=support.null-audio-sink \
                 node.name=guest-{number} media.class=Audio/Source device.id=4242 }}"
            ));
        }
        listed(51);
        // They go with the program that has created them.
        drop(owner);
        listed(1);
        service.rest();
        memory.push(service.memory());
    }
    println!("{memory:?} kB");
    service.is_quiet();
}

#[test]
fn it_sleeps_when_there_is_nothing_to_do() {
    let session = Session::new();
    session.create("mic", true);
    session.configure("");
    let service = session.serve();
    // It also sleeps while others are connected or have gone.
    let mut stream = UnixStream::connect(session.path("run/susku/control")).unwrap();
    stream.write_all(b"follow\n").unwrap();
    let silent = UnixStream::connect(session.path("run/susku/control")).unwrap();
    for request in ["status", "unmute"] {
        // Some do not wait for the answer.
        for _ in 0..20 {
            let mut hasty = UnixStream::connect(session.path("run/susku/control")).unwrap();
            hasty.write_all(b"status\n").unwrap();
        }
        service.ask(request);
        service.sleeps(1000 * MS);
    }
    drop(silent);
    let tasks = std::fs::read_dir(format!("/proc/{}/task", service.process.0.id())).unwrap();
    assert!(tasks.count() <= 2, "it has more threads than expected");
}
