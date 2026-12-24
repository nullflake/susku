//! One check for every rule of the engine.

use susku::engine::{Command, Engine, State, Time};

use crate::desk::{CARD, Desk, FILTER, HEADSET, MS, SECOND, config, source, state};

const OTHER: u32 = 40;

#[test]
fn a_microphone_is_muted_as_soon_as_it_appears() {
    let mut desk = Desk::empty(&config(&["talk"]));
    desk.engine.add(CARD, source(CARD), desk.now);
    // Its state is not even known yet, nor which source is the default one.
    assert_eq!(
        desk.engine.take_orders().into_iter().collect::<Vec<_>>(),
        [(CARD, true)]
    );
    assert!(!desk.engine.settled());
    desk.engine.report(CARD, Some(state(true)), desk.now);
    assert!(desk.engine.settled());
    assert!(desk.engine.take_orders().is_empty());
}

#[test]
fn holding_the_button_opens_every_microphone() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, false);
    desk.plug(FILTER, false);
    desk.log.clear();
    desk.press(0);
    assert_eq!(desk.orders(), [(CARD, false), (HEADSET, false)]);
    desk.wait(60 * SECOND);
    assert_eq!(desk.orders(), []);
    desk.release(0);
    assert_eq!(desk.orders(), [(CARD, true), (HEADSET, true)]);
}

#[test]
fn nothing_happens_without_an_event() {
    let mut desk = Desk::settled(&["talk", "mute", "toggle"]);
    assert_eq!(desk.engine.deadline(), None);
    desk.press(0);
    assert_eq!(desk.engine.deadline(), None);
    desk.release(0);
    assert_eq!(desk.engine.deadline(), None);
}

#[test]
fn the_last_of_two_talk_buttons_closes() {
    let mut desk = Desk::settled(&["talk", "talk"]);
    desk.press(0);
    desk.press(1);
    desk.release(0);
    assert!(!desk.muted(CARD));
    desk.release(1);
    assert!(desk.muted(CARD));
}

#[test]
fn an_event_that_repeats_the_known_state_is_ignored() {
    let mut desk = Desk::settled(&["talk", "toggle"]);
    desk.release(0);
    desk.press(1);
    desk.release(1);
    // The first release of the talk button has nothing to end.
    desk.release(0);
    assert!(!desk.muted(CARD));
    desk.press(1);
    desk.press(1);
    assert!(desk.muted(CARD));
}

#[test]
fn a_mute_button_wins_and_then_returns_to_the_state_before() {
    let mut desk = Desk::settled(&["talk", "mute"]);
    desk.press(0);
    desk.press(1);
    assert!(desk.muted(CARD));
    desk.release(1);
    assert!(!desk.muted(CARD), "the talk button is still held");
    desk.press(1);
    desk.release(0);
    desk.release(1);
    assert!(desk.muted(CARD), "the talk button was released meanwhile");

    desk.act(|engine, now| engine.command(Command::Unmute, now));
    assert!(!desk.muted(CARD));
    desk.press(1);
    assert!(desk.muted(CARD));
    desk.release(1);
    assert!(!desk.muted(CARD), "it had been opened by a command");
}

#[test]
fn nothing_opens_while_a_mute_button_is_held_not_even_later() {
    let mut desk = Desk::settled(&["talk", "mute", "toggle"]);
    desk.press(1);
    desk.act(|engine, now| engine.command(Command::Unmute, now));
    desk.act(|engine, now| engine.command(Command::Toggle, now));
    desk.press(2);
    desk.release(2);
    desk.outside(CARD, false);
    desk.wait(SECOND);
    assert!(desk.muted(CARD));
    desk.release(1);
    desk.wait(SECOND);
    assert!(desk.muted(CARD));

    // Muting is always possible.
    desk.press(0);
    desk.press(1);
    desk.act(|engine, now| engine.command(Command::Mute, now));
    desk.release(1);
    assert!(desk.muted(CARD));
}

#[test]
fn a_toggle_button_switches_until_the_next_talk() {
    let mut desk = Desk::settled(&["talk", "toggle"]);
    desk.press(1);
    assert!(!desk.muted(CARD));
    assert!(desk.engine.manual());
    desk.release(1);
    desk.wait(3600 * SECOND);
    assert!(!desk.muted(CARD));
    desk.press(1);
    desk.release(1);
    assert!(desk.muted(CARD));
    assert!(!desk.engine.manual(), "this is the normal state again");

    desk.press(1);
    desk.release(1);
    desk.press(0);
    assert!(!desk.muted(CARD));
    desk.release(0);
    assert!(desk.muted(CARD), "a talk button always ends muted");
}

#[test]
fn toggling_while_talking_mutes_until_the_next_press() {
    let mut desk = Desk::settled(&["talk", "toggle"]);
    desk.press(0);
    desk.press(1);
    assert!(desk.muted(CARD));
    desk.press(1);
    desk.release(1);
    desk.press(1);
    assert!(!desk.muted(CARD), "toggled back");
    desk.release(1);
    desk.press(1);
    desk.release(0);
    assert!(desk.muted(CARD));
    desk.press(0);
    assert!(!desk.muted(CARD));
}

#[test]
fn a_release_mutes_whatever_was_set_while_talking() {
    let mut desk = Desk::settled(&["talk"]);
    for command in [Command::Unmute, Command::Mute, Command::Toggle] {
        desk.press(0);
        desk.act(|engine, now| engine.command(command, now));
        assert_eq!(desk.muted(CARD), command != Command::Unmute, "{command:?}");
        desk.release(0);
        assert!(desk.muted(CARD), "{command:?}");
        assert!(!desk.engine.manual(), "{command:?}");
    }
}

#[test]
fn commands_do_what_they_say() {
    let mut desk = Desk::settled(&["talk"]);
    for (command, muted) in [
        (Command::Unmute, false),
        (Command::Unmute, false),
        (Command::Toggle, true),
        (Command::Toggle, false),
        (Command::Mute, true),
        (Command::Mute, true),
    ] {
        desk.act(|engine, now| engine.command(command, now));
        assert_eq!(desk.muted(CARD), muted, "{command:?}");
        assert_eq!(desk.engine.manual(), !muted, "{command:?}");
    }
    desk.press(0);
    desk.act(|engine, now| engine.command(Command::Mute, now));
    assert!(desk.muted(CARD), "although the button is held");
    desk.release(0);
    desk.press(0);
    assert!(!desk.muted(CARD));
}

#[test]
fn a_change_of_the_default_microphone_is_the_users_wish() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, true);
    desk.outside(CARD, false);
    assert!(!desk.muted(CARD));
    assert!(!desk.muted(HEADSET), "the others follow");
    assert!(desk.engine.manual());
    desk.wait(3600 * SECOND);
    assert!(!desk.muted(CARD));
    desk.outside(CARD, true);
    assert!(desk.muted(HEADSET));
    assert!(!desk.engine.manual());

    // It also works while talking, until the next press.
    desk.press(0);
    desk.outside(CARD, true);
    assert!(desk.muted(HEADSET));
    desk.release(0);
    desk.press(0);
    assert!(!desk.muted(CARD));
}

#[test]
fn a_change_of_another_microphone_is_undone() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, true);
    desk.wait(3 * SECOND);
    desk.outside(HEADSET, false);
    desk.wait(MS);
    assert!(desk.muted(HEADSET));
    assert!(desk.muted(CARD));
    desk.press(0);
    desk.outside(HEADSET, true);
    desk.wait(MS);
    assert!(!desk.muted(HEADSET));
}

#[test]
fn another_default_source_ends_what_was_set_by_hand() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, true);
    desk.outside(CARD, false);
    desk.default("card");
    assert!(!desk.muted(CARD), "nothing changed");
    desk.default("headset");
    assert!(desk.muted(CARD));
    assert!(desk.muted(HEADSET));

    desk.press(0);
    desk.default("card");
    assert!(!desk.muted(CARD), "the button is still held");
}

#[test]
fn what_was_muted_while_talking_stays_muted() {
    let losses: [fn(&mut Engine, Time); 4] = [
        |engine, now| engine.set_default(Some("headset".into()), now),
        |engine, now| engine.set_default(None, now),
        |engine, now| engine.remove(CARD, now),
        |engine, _| engine.disconnect(),
    ];
    for (n, lose) in losses.iter().enumerate() {
        let mut desk = Desk::settled(&["talk"]);
        desk.press(0);
        desk.act(|engine, now| engine.command(Command::Mute, now));
        assert!(desk.engine.muted(), "{n}");
        desk.act(lose);
        assert!(desk.engine.muted(), "{n}");
        desk.act(|engine, now| engine.command(Command::Unmute, now));
        assert!(!desk.engine.muted() && desk.engine.manual(), "{n}");
        desk.engine.set_default(Some("another".into()), desk.now);
        assert!(
            !desk.engine.muted() && !desk.engine.manual(),
            "still talking, {n}"
        );
        desk.engine.release(0, desk.now);
        assert!(desk.engine.muted(), "{n}");
    }
}

#[test]
fn a_default_microphone_that_returns_is_muted() {
    let mut desk = Desk::settled(&["talk"]);
    desk.outside(CARD, false);
    assert!(desk.engine.manual());
    desk.unplug(CARD);
    desk.plug(CARD, false);
    assert!(desk.muted(CARD));

    // The loss of another one changes nothing.
    desk.wait(3 * SECOND);
    desk.plug(HEADSET, true);
    desk.outside(CARD, false);
    desk.unplug(HEADSET);
    assert!(!desk.muted(CARD));
}

#[test]
fn what_the_session_manager_restores_is_not_the_users_wish() {
    let mut desk = Desk::new(&config(&["talk"]));
    assert!(desk.muted(CARD));
    desk.wait(2 * SECOND - MS);
    desk.outside(CARD, false);
    desk.wait(MS / 2);
    assert!(desk.muted(CARD));
    assert!(!desk.engine.manual());
    desk.wait(MS / 2);
    desk.outside(CARD, false);
    desk.wait(MS);
    assert!(!desk.muted(CARD), "the time for settling is over");
}

#[test]
fn a_new_default_microphone_settles_like_a_new_one() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, true);
    desk.wait(3 * SECOND);
    desk.default("headset");
    desk.wait(2 * SECOND - MS);
    desk.outside(HEADSET, false);
    desk.wait(MS / 2);
    assert!(desk.muted(HEADSET) && !desk.engine.manual());
    desk.wait(MS / 2);
    // It is not a new one if only its name is told again.
    desk.default("headset");
    desk.outside(HEADSET, false);
    assert!(!desk.muted(HEADSET) && desk.engine.manual());
}

#[test]
fn a_new_route_settles_like_a_new_microphone() {
    let mut desk = Desk::settled(&["talk"]);
    let plugged = State {
        route: Some((7, 1)),
        ..state(false)
    };
    desk.states.insert(CARD, plugged);
    desk.tell(CARD);
    desk.wait(MS);
    assert!(desk.muted(CARD));
    assert!(!desk.engine.manual());
    desk.wait(SECOND);
    desk.outside(CARD, false);
    desk.wait(50 * MS);
    assert!(
        desk.muted(CARD),
        "still settling, though this is no longer the first repetition"
    );
    desk.wait(SECOND);
    desk.outside(CARD, false);
    assert!(!desk.muted(CARD));
    assert!(desk.engine.manual());

    // The same goes when it is already muted.
    desk.outside(CARD, true);
    desk.states.insert(
        CARD,
        State {
            route: Some((7, 2)),
            ..state(true)
        },
    );
    desk.tell(CARD);
    desk.outside(CARD, false);
    desk.wait(MS);
    assert!(desk.muted(CARD));
}

#[test]
fn the_second_control_may_lag_behind() {
    let mut desk = Desk::settled(&["talk"]);
    let partly = State {
        complete: false,
        ..state(true)
    };
    desk.engine.report(CARD, Some(partly), desk.now);
    assert!(!desk.engine.settled());
    desk.wait(99 * MS);
    // Being told again does not start the wait anew.
    desk.engine.report(CARD, Some(partly), desk.now);
    assert_eq!(desk.orders(), []);
    desk.wait(MS);
    assert_eq!(desk.orders(), [(CARD, true)]);

    desk.wait(10 * SECOND);
    desk.engine.report(CARD, Some(partly), desk.now);
    desk.wait(50 * MS);
    desk.tell(CARD);
    desk.wait(SECOND);
    assert_eq!(desk.orders(), [], "it came just late");
    assert!(desk.engine.settled());

    // A plain difference does not wait.
    desk.engine.report(CARD, Some(partly), desk.now);
    desk.default("headset");
    desk.engine.report(CARD, Some(state(false)), desk.now);
    desk.wait(MS);
    assert_eq!(desk.orders(), [(CARD, true)]);
}

/// What the card says is open, but it has muted its node.
const CLOSED: State = State {
    muted: false,
    complete: false,
    closed: true,
    route: None,
};

fn unmute(desk: &mut Desk) {
    desk.act(|engine, now| engine.command(Command::Unmute, now));
}

#[test]
fn whoever_mutes_an_open_microphone_is_obeyed_even_if_the_card_denies_it() {
    let openings: [fn(&mut Desk); 2] = [|desk| desk.press(0), unmute];
    for open in openings {
        let mut desk = Desk::settled(&["talk"]);
        desk.plug(HEADSET, true);
        open(&mut desk);
        desk.wait(SECOND);
        desk.orders();
        desk.engine.report(CARD, Some(CLOSED), desk.now);
        assert!(!desk.engine.settled());
        // It could be another input, of which the card is going to tell.
        desk.wait(99 * MS);
        assert!(!desk.engine.muted());
        assert_eq!(desk.orders(), []);
        desk.wait(MS);
        assert!(desk.engine.muted() && desk.engine.settled());
        assert_eq!(desk.orders(), [(CARD, true), (HEADSET, true)]);
        // As always, this lasts until the next press.
        desk.release(0);
        assert!(desk.engine.muted());
        desk.press(0);
        assert!(!desk.engine.muted());
    }

    // If the card agrees in time, there is nothing to do.
    let mut desk = Desk::settled(&["talk"]);
    unmute(&mut desk);
    desk.orders();
    desk.engine.report(CARD, Some(CLOSED), desk.now);
    desk.wait(99 * MS);
    desk.tell(CARD);
    desk.wait(SECOND);
    assert!(!desk.engine.muted() && desk.engine.settled());
    assert_eq!(desk.orders(), []);
}

#[test]
fn a_microphone_that_nobody_can_have_meant_is_opened_again() {
    let opened_again = |desk: &mut Desk, case: &str| {
        desk.orders();
        desk.engine.report(CARD, Some(CLOSED), desk.now);
        desk.wait(100 * MS);
        assert_eq!(desk.orders(), [(CARD, false)], "{case}");
        assert!(!desk.engine.muted(), "{case}");
    };
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, true);
    desk.default("headset");
    desk.wait(3 * SECOND);
    unmute(&mut desk);
    opened_again(&mut desk, "another one is the default");

    desk.default("card");
    unmute(&mut desk);
    desk.wait(1899 * MS);
    opened_again(&mut desk, "it has just become the default");
    desk.orders();
    desk.wait(MS);
    desk.engine.report(CARD, Some(CLOSED), desk.now);
    desk.wait(100 * MS);
    assert!(desk.engine.muted());

    let mut desk = Desk::settled(&["talk"]);
    desk.deaf.push(CARD);
    desk.press(0);
    desk.orders();
    desk.engine.report(CARD, Some(CLOSED), desk.now);
    desk.deaf.clear();
    desk.wait(100 * MS);
    assert!(!desk.engine.muted(), "it has not been open yet");
}

#[test]
fn a_card_opens_nothing_as_long_as_its_node_is_muted() {
    let mut desk = Desk::settled(&["talk"]);
    desk.engine.report(CARD, Some(CLOSED), desk.now);
    desk.wait(99 * MS);
    assert_eq!(desk.orders(), []);
    desk.wait(MS);
    assert_eq!(desk.orders(), [(CARD, true)]);
    assert!(desk.engine.muted() && desk.engine.settled());

    // Another input is muted without a delay.
    desk.wait(10 * SECOND);
    let plugged = State {
        route: Some((7, 1)),
        ..CLOSED
    };
    desk.engine.report(CARD, Some(plugged), desk.now);
    assert_eq!(desk.engine.deadline(), Some(desk.now));
    desk.wait(MS);
    assert_eq!(desk.orders(), [(CARD, true)]);

    // When both are open, someone wants to talk.
    desk.wait(3 * SECOND);
    desk.outside(CARD, false);
    assert!(!desk.engine.muted() && desk.engine.manual());
}

#[test]
fn an_order_without_effect_is_repeated_at_a_decreasing_rate() {
    let mut desk = Desk::settled(&["talk"]);
    desk.deaf.push(CARD);
    let start = desk.now;
    desk.press(0);
    desk.wait(10 * SECOND);
    let times: Vec<_> = desk
        .log
        .iter()
        .map(|(time, ..)| (*time - start).as_millis())
        .collect();
    assert_eq!(
        times,
        [0, 0, 50, 150, 350, 750, 1550, 3150, 5150, 7150, 9150]
    );
    assert!(
        desk.log
            .iter()
            .all(|(_, id, muted)| (*id, *muted) == (CARD, false))
    );
    assert_eq!(
        desk.engine.take_complaints(),
        ["The card does not stay open"]
    );
    assert!(!desk.engine.settled());
    assert!(!desk.engine.manual(), "it never opened, so nobody muted it");

    desk.deaf.clear();
    desk.wait(2 * SECOND);
    assert!(!desk.muted(CARD));
    assert!(desk.engine.settled());
}

#[test]
fn a_program_that_keeps_opening_a_microphone_does_not_cause_a_storm() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, true);
    desk.wait(3 * SECOND);
    desk.log.clear();
    for _ in 0..60_000 {
        desk.outside(HEADSET, false);
        desk.wait(MS);
    }
    assert!(
        (30..=40).contains(&desk.log.len()),
        "{} orders in a minute",
        desk.log.len()
    );
    assert_eq!(
        desk.engine.take_complaints(),
        ["The headset does not stay muted"]
    );

    // Later it reacts at once again.
    desk.outside(HEADSET, true);
    desk.wait(5 * SECOND);
    desk.log.clear();
    desk.outside(HEADSET, false);
    desk.wait(MS);
    assert!(desk.muted(HEADSET));
    assert_eq!(desk.orders(), [(HEADSET, true)]);
}

#[test]
fn the_release_delay_keeps_the_microphones_open() {
    let mut settings = config(&["talk", "mute", "talk"]);
    settings.release_delay_ms = 200;
    let mut desk = Desk::new(&settings);
    let mut talk = |then: &mut dyn FnMut(&mut Desk)| {
        desk.wait(3 * SECOND);
        desk.press(0);
        desk.release(0);
        assert!(!desk.muted(CARD));
        desk.wait(199 * MS);
        assert!(!desk.muted(CARD));
        then(&mut desk);
    };
    talk(&mut |desk| {
        desk.wait(MS);
        assert!(desk.muted(CARD));
    });
    // Another press ends the delay, and its release starts a new one.
    talk(&mut |desk| {
        desk.press(0);
        desk.wait(SECOND);
        assert!(!desk.muted(CARD));
        desk.release(0);
        desk.wait(199 * MS);
        assert!(!desk.muted(CARD));
        desk.wait(MS);
        assert!(desk.muted(CARD));
    });
    // The release of a button that had been held for too long counts as well.
    let mut limited = config(&["talk", "talk"]);
    (limited.release_delay_ms, limited.hold_limit_seconds) = (200, 1);
    let mut second = Desk::new(&limited);
    second.press(1);
    second.wait(3 * SECOND);
    second.press(0);
    second.release(0);
    second.wait(150 * MS);
    second.release(1);
    second.wait(150 * MS);
    assert!(!second.muted(CARD));
    second.wait(50 * MS);
    assert!(second.muted(CARD));
    // Whatever mutes does not wait.
    talk(&mut |desk| {
        desk.press(1);
        assert!(desk.muted(CARD));
        desk.release(1);
        desk.wait(MS);
        assert!(desk.muted(CARD));
    });
    talk(&mut |desk| {
        desk.act(|engine, now| engine.command(Command::Mute, now));
        assert!(desk.muted(CARD));
        assert_eq!(desk.engine.deadline(), None);
    });
    talk(&mut |desk| {
        desk.outside(CARD, true);
        assert!(desk.muted(CARD));
        assert_eq!(desk.engine.deadline(), None);
    });
    // Opening them meanwhile lasts.
    talk(&mut |desk| {
        desk.act(|engine, now| engine.command(Command::Unmute, now));
        desk.wait(SECOND);
        assert!(!desk.muted(CARD));
        desk.act(|engine, now| engine.command(Command::Mute, now));
    });
    // With another button still held, there is nothing to delay.
    desk.press(0);
    desk.press(2);
    desk.release(0);
    assert_eq!(desk.engine.deadline(), None);
}

#[test]
fn the_release_delay_never_opens_what_was_muted() {
    let mut settings = config(&["talk", "mute"]);
    settings.release_delay_ms = 200;
    let mut desk = Desk::new(&settings);
    desk.wait(3 * SECOND);
    desk.press(0);
    desk.act(|engine, now| engine.command(Command::Mute, now));
    desk.release(0);
    assert!(desk.muted(CARD));
    desk.press(1);
    desk.press(0);
    desk.release(0);
    desk.release(1);
    assert!(desk.muted(CARD));
}

#[test]
fn losing_the_device_of_a_held_button_closes_at_once() {
    let mut settings = config(&["talk", "mute", "toggle", "talk"]);
    settings.release_delay_ms = 200;
    let mut desk = Desk::new(&settings);
    desk.wait(3 * SECOND);
    desk.press(0);
    desk.act(|engine, now| engine.lose(0, now));
    assert!(desk.muted(CARD));
    assert_eq!(desk.engine.deadline(), None);

    desk.press(0);
    desk.press(3);
    desk.act(|engine, now| engine.lose(0, now));
    assert!(!desk.muted(CARD), "the other button is still held");
    desk.act(|engine, now| engine.lose(3, now));

    // Not even the delay of another button goes on.
    desk.press(0);
    desk.press(3);
    desk.act(|engine, now| engine.command(Command::Unmute, now));
    desk.release(3);
    desk.act(|engine, now| engine.lose(0, now));
    assert!(desk.muted(CARD));

    // Only what the button did ends.
    desk.press(2);
    desk.act(|engine, now| engine.lose(2, now));
    desk.act(|engine, now| engine.lose(0, now));
    assert!(!desk.muted(CARD));
    desk.press(1);
    desk.act(|engine, now| engine.lose(1, now));
    assert!(!desk.muted(CARD));
    assert!(!desk.engine.is_held(1));
}

#[test]
fn the_hold_limit_mutes_until_the_next_press() {
    let mut settings = config(&["talk", "talk", "mute"]);
    settings.hold_limit_seconds = 60;
    settings.release_delay_ms = 200;
    let mut desk = Desk::new(&settings);
    desk.wait(3 * SECOND);
    desk.press(0);
    desk.wait(60 * SECOND - MS);
    assert!(!desk.muted(CARD));
    desk.wait(MS);
    assert!(desk.muted(CARD));
    assert!(desk.engine.is_held(0));
    assert_eq!(desk.engine.deadline(), None);
    desk.wait(3600 * SECOND);
    desk.release(0);
    assert!(desk.muted(CARD), "no delay either");
    desk.press(0);
    assert!(!desk.muted(CARD));

    // Each button has its own limit.
    desk.wait(30 * SECOND);
    desk.press(1);
    desk.wait(30 * SECOND);
    assert!(!desk.muted(CARD));
    desk.release(0);
    desk.wait(30 * SECOND);
    assert!(desk.muted(CARD));
    desk.release(1);

    // A mute button has none.
    desk.press(2);
    assert_eq!(desk.engine.deadline(), None);
    desk.wait(3600 * SECOND);
    desk.press(0);
    assert!(desk.muted(CARD));
}

#[test]
fn a_virtual_source_is_only_controlled_while_it_is_the_default() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(FILTER, false);
    desk.plug(OTHER, true);
    desk.press(0);
    desk.release(0);
    assert!(!desk.muted(FILTER));
    desk.outside(FILTER, true);
    desk.outside(FILTER, false);
    desk.log.clear();

    desk.default("filter");
    assert_eq!(desk.orders(), [(FILTER, true)]);
    desk.press(0);
    assert_eq!(desk.orders(), [(CARD, false), (FILTER, false)]);
    desk.release(0);
    desk.wait(3 * SECOND);
    desk.outside(FILTER, false);
    assert!(!desk.muted(CARD), "it is the default source");
    desk.outside(FILTER, true);
    desk.log.clear();

    // It gets its state back, and then it is left alone.
    desk.default("card");
    assert_eq!(desk.orders(), [(FILTER, false)]);
    desk.press(0);
    desk.release(0);
    desk.outside(FILTER, true);
    desk.wait(SECOND);
    assert_eq!(desk.orders(), [(CARD, false), (CARD, true)]);

    desk.default("other");
    desk.press(0);
    desk.default("card");
    assert!(desk.muted(OTHER), "this one had been muted before");
}

#[test]
fn a_virtual_source_is_read_before_it_is_changed() {
    let mut desk = Desk::empty(&config(&["talk"]));
    desk.engine.set_default(Some("filter".into()), desk.now);
    desk.engine.add(FILTER, source(FILTER), desk.now);
    assert!(desk.engine.take_orders().is_empty());
    assert!(!desk.engine.settled());
    desk.states.insert(FILTER, state(false));
    desk.tell(FILTER);
    assert_eq!(desk.orders(), [(FILTER, true)]);
    desk.default("card");
    assert_eq!(desk.orders(), [(FILTER, false)]);
}

#[test]
fn a_virtual_source_is_read_again_after_it_was_given_back() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(FILTER, false);
    desk.default("filter");
    assert!(desk.muted(FILTER));
    desk.log.clear();
    // Back and forth, before the first of the two has had any effect.
    desk.engine.set_default(Some("card".into()), desk.now);
    assert_eq!(
        desk.engine.take_orders().into_iter().collect::<Vec<_>>(),
        [(FILTER, false)]
    );
    desk.engine.set_default(Some("filter".into()), desk.now);
    assert!(
        desk.engine.take_orders().is_empty(),
        "what is known is out of date"
    );
    assert!(!desk.engine.settled());
    desk.outside(FILTER, false);
    assert_eq!(desk.orders(), [(FILTER, true)]);
    desk.default("card");
    assert!(!desk.muted(FILTER));
}

#[test]
fn a_source_that_does_not_tell_its_state_is_not_pestered() {
    let mut desk = Desk::empty(&config(&["talk"]));
    desk.engine.add(CARD, source(CARD), desk.now);
    desk.engine.take_orders();
    desk.engine.report(CARD, None, desk.now);
    assert!(desk.engine.settled());
    assert_eq!(desk.engine.deadline(), None);
    assert_eq!(desk.engine.microphones(|_| false)[0].muted, None);
    desk.engine.press(0, desk.now);
    assert_eq!(desk.engine.take_orders().len(), 1, "it may still work");
    desk.engine.report(CARD, None, desk.now);
    assert_eq!(desk.engine.deadline(), None);

    // A repetition that was planned is dropped as well.
    desk.engine.report(CARD, Some(state(true)), desk.now);
    assert!(desk.engine.deadline().is_some());
    desk.engine.report(CARD, None, desk.now);
    assert_eq!(desk.engine.deadline(), None);
}

#[test]
fn a_new_connection_starts_from_the_buttons() {
    let mut desk = Desk::settled(&["talk"]);
    desk.outside(CARD, false);
    desk.engine.disconnect();
    assert!(desk.engine.microphones(|_| false).is_empty());
    assert!(!desk.engine.manual());
    assert!(desk.engine.muted());

    // A button that is held all the while still counts.
    desk.press(0);
    desk.default("card");
    desk.plug(CARD, true);
    assert!(!desk.muted(CARD));
    desk.release(0);
    assert!(desk.muted(CARD));
}

#[test]
fn stopping_mutes_whatever_happens() {
    let mut settings = config(&["talk", "toggle"]);
    settings.release_delay_ms = 200;
    let mut desk = Desk::new(&settings);
    desk.wait(3 * SECOND);
    desk.press(0);
    desk.act(|engine, now| engine.stop(now));
    assert!(desk.muted(CARD));
    desk.release(0);
    desk.press(0);
    desk.press(1);
    desk.act(|engine, now| engine.command(Command::Unmute, now));
    desk.outside(CARD, false);
    desk.wait(MS);
    assert!(desk.muted(CARD));
}

#[test]
fn only_the_latest_order_counts() {
    let mut desk = Desk::settled(&["talk"]);
    desk.engine.press(0, desk.now);
    desk.engine.release(0, desk.now);
    assert_eq!(
        desk.engine.take_orders().into_iter().collect::<Vec<_>>(),
        [(CARD, true)]
    );
    desk.engine.press(0, desk.now);
    desk.engine.remove(CARD, desk.now);
    assert!(desk.engine.take_orders().is_empty());
    desk.engine.report(CARD, Some(state(false)), desk.now);
    assert!(desk.engine.take_orders().is_empty(), "it is gone");
}

#[test]
fn an_answer_that_is_late_does_not_look_like_a_wish() {
    let mut desk = Desk::settled(&["talk"]);
    desk.engine.press(0, desk.now);
    // Sent before the microphone has received the order.
    desk.engine.report(CARD, Some(state(true)), desk.now);
    assert!(!desk.engine.manual());
    assert!(!desk.engine.muted());
}

#[test]
fn time_passes_before_an_event_counts() {
    let mut settings = config(&["talk", "toggle"]);
    settings.release_delay_ms = 200;
    settings.hold_limit_seconds = 60;
    let mut desk = Desk::new(&settings);
    desk.wait(3 * SECOND);
    // Nobody called tick() when the delay ended, so the event has to.
    desk.press(0);
    desk.release(0);
    desk.now += SECOND;
    desk.press(1);
    assert!(!desk.muted(CARD), "it was muted when toggled");
    desk.release(1);
    desk.press(1);
    desk.press(0);
    desk.now += 61 * SECOND;
    desk.release(0);
    assert!(desk.muted(CARD), "the limit was over, so there is no delay");
}

#[test]
fn shows_what_is_controlled() {
    let mut desk = Desk::settled(&["talk"]);
    desk.plug(HEADSET, true);
    desk.plug(FILTER, false);
    desk.engine.add(OTHER, source(OTHER), desk.now);
    let shown = |desk: &Desk| {
        let microphones = desk.engine.microphones(|_| false).into_iter();
        microphones
            .map(|m| (m.name, m.default, m.muted))
            .collect::<Vec<_>>()
    };
    let expected = [
        ("card".into(), true, Some(true)),
        ("headset".into(), false, Some(true)),
    ];
    assert_eq!(shown(&desk), expected);
    assert_eq!(
        desk.engine.microphones(|_| false)[0].description,
        "The card"
    );
    desk.press(0);
    assert_eq!(shown(&desk)[0], ("card".into(), true, Some(false)));
    desk.default("other");
    assert_eq!(shown(&desk)[2], ("other".into(), true, None));
}

#[test]
fn a_microphone_whose_second_control_stays_open_counts_as_open() {
    let mut desk = Desk::settled(&["talk"]);
    let partly = State {
        complete: false,
        ..state(true)
    };
    for repetition in 0..4 {
        let muted = desk.engine.microphones(|_| false)[0].muted;
        assert_eq!(
            muted,
            Some(repetition < 3),
            "after {repetition} repetitions"
        );
        desk.engine.report(CARD, Some(partly), desk.now);
        desk.now = desk.engine.deadline().unwrap();
        desk.engine.tick(desk.now);
        desk.engine.take_orders();
    }
    desk.engine.report(CARD, Some(state(true)), desk.now);
    assert_eq!(desk.engine.microphones(|_| false)[0].muted, Some(true));
}
