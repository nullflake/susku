//! The whole program with a sound card, where a microphone has two controls.

use std::thread::sleep;
use std::time::{Duration, Instant};

use susku::status::Sound::{Muted, Open};

use crate::card::{Card, Port};
use crate::session::{Session, eventually};

const MS: Duration = Duration::from_millis(1);

const SPEAKER: Port = Port {
    port: 3,
    index: 7,
    input: false,
    muted: false,
};
const MICROPHONE: Port = Port {
    port: 4,
    index: 1,
    input: true,
    muted: false,
};

fn session(ports: &[Port]) -> (Session, Card) {
    let session = Session::new();
    let card = Card::new(session.path("run/pipewire-0"), ports);
    session.create_with(
        "mic",
        &format!("device.id={} card.profile.device=4", card.id),
    );
    card.attach(4, session.id("mic").parse().unwrap());
    session.configure("");
    (session, card)
}

#[track_caller]
fn expect(session: &Session, card: &Card, ports: &[Port], muted: bool) {
    session.expect_both(&[("mic", muted)]);
    eventually(&format!("the ports are {ports:?}"), || {
        (card.ports() == ports).then_some(())
    });
}

fn microphone(index: i32, muted: bool) -> Port {
    Port {
        index,
        muted,
        ..MICROPHONE
    }
}

#[test]
fn a_card_is_muted_as_a_desktop_does_it() {
    let (session, card) = session(&[SPEAKER, MICROPHONE]);
    let service = session.serve();
    expect(&session, &card, &[SPEAKER, microphone(1, true)], true);
    let orders = card.orders();
    assert_eq!(orders[0], "route 1 of port 4: muted=Some(true) save=true");
    assert!(orders.len() <= 2, "{orders:?}");
    // By now, the session manager has set the permissions of the service, which
    // makes PipeWire answer too early. After that, an answer means that it has
    // been done, everywhere.
    sleep(500 * MS);
    assert_eq!(service.ask("unmute").state, Open);
    assert_eq!(card.ports(), [SPEAKER, MICROPHONE]);
    session.expect_both(&[("mic", false)]);
    // The session manager restores what has been saved, so this is not.
    assert_eq!(
        card.orders(),
        ["route 1 of port 4: muted=Some(false) save=false"]
    );
    assert_eq!(service.ask("mute").state, Muted);
    assert_eq!(card.ports(), [SPEAKER, microphone(1, true)]);
    session.expect_both(&[("mic", true)]);
    assert_eq!(
        card.orders(),
        ["route 1 of port 4: muted=Some(true) save=true"]
    );
    service.is_quiet();
}

#[test]
fn a_desktop_can_change_a_card() {
    let (session, card) = session(&[SPEAKER, MICROPHONE]);
    let service = session.serve();
    session.set_default("mic");
    sleep(2100 * MS);
    let opens = || {
        session.set_muted("mic", false);
        sleep(200 * MS);
        service.ask("status").state == Open
    };
    // If the computer is busy, PipeWire can tell the old state after a change,
    // and then it is muted again. That is rare, and the safe side.
    assert!(opens() || opens() || opens());
    assert!(service.ask("status").manual);
    expect(&session, &card, &[SPEAKER, MICROPHONE], false);
    session.set_muted("mic", true);
    service.expect(Muted);
    expect(&session, &card, &[SPEAKER, microphone(1, true)], true);
    // The speakers are nobody's business.
    card.change(|ports| ports[0].muted = true);
    sleep(50 * MS);
    let muted = Port {
        muted: true,
        ..SPEAKER
    };
    expect(&session, &card, &[muted, microphone(1, true)], true);
    assert_eq!(service.ask("status").state, Muted);
}

#[test]
fn a_new_input_is_muted_and_the_old_one_does_not_come_back() {
    let (session, card) = session(&[SPEAKER, MICROPHONE]);
    let service = session.serve();
    expect(&session, &card, &[SPEAKER, microphone(1, true)], true);
    card.orders();
    for (index, state) in [(2, true), (3, false), (1, true), (5, false)] {
        assert_eq!(service.ask("toggle").state == Open, state);
        card.orders();
        // Such as when a headset is plugged in, with a state of its own.
        card.change(move |ports| ports[1] = microphone(index, state));
        expect(
            &session,
            &card,
            &[SPEAKER, microphone(index, !state)],
            !state,
        );
        let orders = card.orders();
        let expected = format!("route {index} of port 4");
        assert!(
            orders.iter().all(|order| order.starts_with(&expected)),
            "{orders:?}"
        );
    }
    service.is_quiet();
}

#[test]
fn inputs_come_and_go() {
    let (session, card) = session(&[SPEAKER]);
    let service = session.serve();
    // There is a node, but nobody knows yet which input it uses.
    session.expect(&[("mic", true)]);
    assert_eq!(service.ask("status").state, Muted);
    card.change(|ports| ports.push(MICROPHONE));
    expect(&session, &card, &[SPEAKER, microphone(1, true)], true);
    assert_eq!(service.ask("unmute").state, Open);
    expect(&session, &card, &[SPEAKER, MICROPHONE], false);
    card.change(|ports| ports.truncate(1));
    sleep(50 * MS);
    assert_eq!(service.ask("mute").state, Muted);
    session.expect(&[("mic", true)]);
    card.change(|ports| ports.push(MICROPHONE));
    expect(&session, &card, &[SPEAKER, microphone(1, true)], true);
    // The card can go first.
    drop(card);
    eventually("the node is all that is left", || {
        service.ask("unmute");
        (session.muted("mic") == Some(false)).then_some(())
    });
    service.ask("mute");
    session.expect(&[("mic", true)]);
    service.is_quiet();
}

#[test]
fn a_hanging_card_does_not_keep_its_node_open() {
    let (session, card) = session(&[SPEAKER, MICROPHONE]);
    let service = session.serve();
    assert_eq!(service.ask("unmute").state, Open);
    let mut changes = service.follow();
    assert_eq!(changes.next().unwrap().state, Open);
    service.rest();
    // Nothing waits for the card, so muting takes no time.
    let hang = card.hang_after(|_| {});
    let start = Instant::now();
    service.ask_later("mute");
    session.expect(&[("mic", true)]);
    // Whoever follows does not have to wait for the card either.
    while changes.next().unwrap().state != Muted {}
    assert!(start.elapsed() < 900 * MS, "{:?}", start.elapsed());
    // That is what counts, although the card has not been muted.
    service.expect(Muted);
    assert!(!card.ports()[1].muted);
    service.is_quiet();
    drop(hang);
    expect(&session, &card, &[SPEAKER, microphone(1, true)], true);
    service.expect(Muted);
    // On a busy computer, it can lose its patience just before the answer.
    service.rest();
    service.messages();

    // Now everything waits for the card, and only a new connection helps.
    assert_eq!(service.ask("unmute").state, Open);
    let hang = card.hang_after(|ports| ports[1].index = 2);
    sleep(50 * MS);
    let start = Instant::now();
    service.ask_later("mute");
    session.expect(&[("mic", true)]);
    let time = start.elapsed();
    assert!(time > 300 * MS && time < 2000 * MS, "{time:?}");
    assert_eq!(service.message(), "PipeWire does not answer");
    assert_eq!(service.message(), "Connected to PipeWire");
    // Nothing opens as long as it hangs.
    service.ask_later("unmute");
    sleep(700 * MS);
    session.expect(&[("mic", true)]);
    service.expect(Muted);
    // Neither does this happen later on, when nobody expects it any more.
    drop(hang);
    expect(&session, &card, &[SPEAKER, microphone(2, true)], true);
    service.expect(Muted);
    assert_eq!(service.ask("unmute").state, Open);
    expect(&session, &card, &[SPEAKER, microphone(2, false)], false);
    service.is_quiet();
}

/// PipeWire can tell the old state of a card after it has changed, namely when
/// a program ends while it is reading it. Many do so right after a change.
#[test]
fn a_card_that_is_said_to_be_open_does_not_open_a_muted_microphone() {
    let (session, card) = session(&[MICROPHONE]);
    let service = session.serve();
    session.set_default("mic");
    service.wait_for_default();
    sleep(2100 * MS);
    assert_eq!(service.ask("unmute").state, Open);
    expect(&session, &card, &[MICROPHONE], false);
    card.orders();

    let id = card.id.to_string();
    let mut reader = session.console("reader.log", &id);
    let mut witness = session.console("witness.log", &id);
    // Nobody else reads it in the meantime, which would bring it up to date.
    let manager = session.wireplumber.as_ref().unwrap();
    manager.signal(libc::SIGSTOP);
    service.process.signal(libc::SIGSTOP);
    let hang = card.hang_after(|ports| ports[0].muted = true);
    let read = format!("enum-params {id} Route");
    reader.say(&read);
    sleep(200 * MS);
    drop(reader);
    session.expect_both(&[("mic", true)]);
    drop(hang);
    witness.say(&read);
    let old = eventually("PipeWire tells of the card", || {
        let text = witness.text();
        let (_, rest) = text.split_once("Props:mute")?;
        Some(rest.split("Bool ").nth(1)?.starts_with("false"))
    });
    eprintln!("PipeWire tells the old state of the card: {old}");

    service.process.signal(libc::SIGCONT);
    service.expect(Muted);
    // It does not try again and again to mute what is muted already.
    service.sleeps(2500 * MS);
    expect(&session, &card, &[microphone(1, true)], true);
    let orders = card.orders();
    let muted = "route 1 of port 4: muted=Some(true) save=true";
    assert!(
        orders.len() <= 1 && orders.iter().all(|order| order == muted),
        "{orders:?}"
    );
    manager.signal(libc::SIGCONT);
    assert_eq!(service.ask("unmute").state, Open);
    expect(&session, &card, &[MICROPHONE], false);
    service.is_quiet();
}

#[test]
fn a_change_that_is_taken_back_is_nothing_to_wait_for() {
    let (session, card) = session(&[SPEAKER, MICROPHONE]);
    let service = session.serve();
    let mut changes = service.follow();
    assert_eq!(changes.next().unwrap().state, Muted);
    // What has not been carried out is told a moment later.
    let hang = card.hang_after(|ports| ports[1].index = 2);
    sleep(50 * MS);
    let unmute = service.ask_later("unmute");
    sleep(30 * MS);
    let mute = service.ask_later("mute");
    unmute.join().unwrap();
    mute.join().unwrap();
    service.expect(Muted);
    service.sleeps(500 * MS);
    drop(hang);
}

#[test]
fn the_end_of_the_service_needs_no_card() {
    let (session, card) = session(&[SPEAKER, MICROPHONE]);
    let mut service = session.serve();
    assert_eq!(service.ask("unmute").state, Open);
    // Everything waits for the card, so it takes a new connection.
    let hang = card.hang_after(|ports| ports[1].index = 2);
    sleep(250 * MS);
    service.process.signal(libc::SIGTERM);
    assert!(!service.end());
    assert_eq!(session.muted("mic"), Some(true));
    drop(hang);
}

#[test]
fn a_headset_is_muted_in_its_stand_in_and_in_its_input() {
    let session = Session::new();
    let headset = Port {
        port: 0,
        index: 2,
        input: true,
        muted: false,
    };
    let card = Card::new(session.path("run/pipewire-0"), &[]);
    let properties = format!(
        "device.id={} card.profile.device=0 bluez5.loopback=true",
        card.id
    );
    session.create_with("bluez_input.1", &properties);
    session.configure("");
    let service = session.serve();
    session.expect(&[("bluez_input.1", true)]);
    assert_eq!(service.ask("unmute").state, Open);
    session.expect(&[("bluez_input.1", false)]);
    // A program starts to record, so there is an input now.
    card.change(move |ports| {
        ports.push(Port {
            muted: true,
            ..headset
        })
    });
    eventually("the input is open", || {
        (card.ports() == [headset]).then_some(())
    });
    assert_eq!(service.ask("mute").state, Muted);
    assert_eq!(
        card.ports(),
        [Port {
            muted: true,
            ..headset
        }]
    );
    session.expect(&[("bluez_input.1", true)]);
    card.change(|ports| ports.clear());
    sleep(50 * MS);
    assert_eq!(service.ask("status").state, Muted);
    card.change(move |ports| ports.push(headset));
    let muted = [Port {
        muted: true,
        ..headset
    }];
    eventually("the input is muted", || {
        (card.ports() == muted).then_some(())
    });
    session.expect(&[("bluez_input.1", true)]);
}

#[test]
fn mute_all_also_mutes_a_card() {
    let (session, card) = session(&[SPEAKER, MICROPHONE]);
    let start = Instant::now();
    session.run("mute-all");
    assert!(start.elapsed() < 1500 * MS, "{:?}", start.elapsed());
    expect(&session, &card, &[SPEAKER, microphone(1, true)], true);
}
