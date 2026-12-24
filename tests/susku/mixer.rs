//! The sequence of requests to the sound server, and what its answers mean.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::mem;

use susku::engine::{Engine, Source, Time};
use susku::mixer::{Event, Mixer, Route, Server};

use crate::desk::{MS, SECOND, config};

const CARD: u32 = 5;
const NODE: u32 = 10;
const HEADSET: u32 = 6;
const STAND_IN: u32 = 9;
const VIRTUAL: u32 = 8;
const DEFAULTS: u32 = 3;

/// Writes the requests down, and leaves the answers to the test.
#[derive(Default)]
struct Recorder {
    sent: Vec<String>,
    signs: i32,
    /// The number of the latest request to read each object.
    numbers: BTreeMap<u32, i32>,
    others: i32,
}

/// Signs count 1000, and there are fewer requests between two of them.
const SIGN: i32 = 1000;

fn sign(number: i32) -> Event {
    Event::Done(number * SIGN)
}

impl Server for Recorder {
    fn follow(&mut self, id: u32) {
        self.sent.push(format!("follow {id}"));
    }

    fn forget(&mut self, id: u32) {
        self.sent.push(format!("forget {id}"));
    }

    fn read(&mut self, id: u32) {
        self.others += 1;
        self.numbers.insert(id, self.signs * SIGN + self.others);
        self.sent.push(format!("read {id}"));
    }

    fn mute_node(&mut self, id: u32, muted: bool, both: bool) {
        let mut line = format!("{} node {id}", if muted { "mute" } else { "open" });
        if both {
            line += " both";
        }
        self.sent.push(line);
    }

    fn mute_route(&mut self, card: u32, route: Route, muted: bool) {
        let mut line = String::from(if muted { "mute" } else { "open" });
        write!(line, " route {} of {card} for {}", route.index, route.port).unwrap();
        self.sent.push(line);
    }

    fn sync(&mut self) -> i32 {
        self.signs += 1;
        self.others = 0;
        self.sent.push(format!("sync {}", self.signs));
        self.signs * SIGN
    }
}

struct Bench {
    mixer: Mixer<Recorder>,
    engine: Engine,
    now: Time,
}

fn node(id: u32, name: &str, card: Option<u32>) -> Event {
    node_of(card.is_none() || name.starts_with("bluez_"), id, name, card)
}

/// Of another program, or of PipeWire itself.
fn node_of(remote: bool, id: u32, name: &str, card: Option<u32>) -> Event {
    let source = Source {
        name: name.into(),
        description: name.into(),
        hardware: card.is_some(),
    };
    Event::Node {
        id,
        source,
        card,
        remote,
    }
}

fn details(id: u32, port: Option<i32>, loopback: bool) -> [Event; 2] {
    [Event::Details { id, port, loopback }, Event::Changed(id)]
}

/// Stands for the number of the latest request.
const LATEST: i32 = 0;

fn both(id: u32, muted: bool) -> Event {
    Event::Mute {
        id,
        number: LATEST,
        muted,
        soft: Some(muted),
    }
}

fn plain(id: u32, muted: bool) -> Event {
    Event::Mute {
        id,
        number: LATEST,
        muted,
        soft: Some(false),
    }
}

fn route(card: u32, index: i32, port: i32, muted: bool) -> Event {
    Event::Route {
        card,
        number: LATEST,
        route: Route { index, port, muted },
    }
}

impl Bench {
    fn new() -> Self {
        let now = 1000 * SECOND;
        let mixer = Mixer::new(Recorder::default(), now);
        Self {
            mixer,
            engine: Engine::new(&config(&["talk"])),
            now,
        }
    }

    /// A card with one microphone, open and in use for longer.
    fn with_card() -> Self {
        let mut bench = Self::new();
        bench.tell([
            Event::Card(CARD),
            Event::Defaults(DEFAULTS),
            node(NODE, "alsa_card", Some(CARD)),
        ]);
        bench.done();
        bench.tell(details(NODE, Some(4), false));
        bench.tell([
            Event::Changed(CARD),
            Event::Default(Some("alsa_card".into())),
        ]);
        bench.settle(&[both(NODE, true), route(CARD, 1, 4, true)]);
        assert!(bench.mixer.is_idle() && bench.engine.settled());
        bench.now += 3 * SECOND;
        bench.sent();
        bench
    }

    fn tell(&mut self, events: impl IntoIterator<Item = Event>) {
        for mut event in events {
            if let Event::Mute { id, number, .. }
            | Event::Route {
                card: id, number, ..
            } = &mut event
                && *number == LATEST
            {
                *number = self.mixer.server.numbers.get(id).copied().unwrap_or(-1);
            }
            self.mixer.handle(event, &mut self.engine, self.now);
        }
        self.mixer.flush(&mut self.engine, self.now);
    }

    /// The answer to the latest request, and with it to all before.
    fn done(&mut self) {
        self.answer([]);
    }

    fn answer(&mut self, events: impl IntoIterator<Item = Event>) {
        let signs = self.mixer.server.signs;
        self.tell(events.into_iter().chain((1..=signs).map(sign)));
    }

    /// Answer every request, as long as there are any, with these states.
    fn settle(&mut self, states: &[Event]) {
        for _ in 0..10 {
            let sent = self.sent();
            if sent.is_empty() {
                return;
            }
            let mut answers = Vec::new();
            for line in sent {
                if let Some(id) = line.strip_prefix("read ") {
                    let about = |event: &&Event| match event {
                        Event::Mute { id, .. } | Event::Route { card: id, .. } => id.to_string(),
                        _ => String::new(),
                    };
                    answers.extend(states.iter().filter(|event| about(event) == id).cloned());
                } else if let Some(sign) = line.strip_prefix("sync ") {
                    answers.push(Event::Done(sign.parse::<i32>().unwrap() * SIGN));
                }
            }
            self.tell(answers);
        }
        panic!("there is no end to the requests");
    }

    fn sent(&mut self) -> Vec<String> {
        mem::take(&mut self.mixer.server.sent)
    }

    fn press(&mut self) {
        self.engine.press(0, self.now);
        self.mixer.flush(&mut self.engine, self.now);
    }

    fn release(&mut self) {
        self.engine.release(0, self.now);
        self.mixer.flush(&mut self.engine, self.now);
    }

    fn tick(&mut self) {
        self.engine.tick(self.now);
        self.mixer.flush(&mut self.engine, self.now);
    }

    fn shown(&self) -> Vec<Option<bool>> {
        self.engine
            .microphones(|id| self.mixer.is_silent(id))
            .into_iter()
            .map(|microphone| microphone.muted)
            .collect()
    }
}

#[test]
fn nodes_are_muted_before_anyone_else_is_asked() {
    let mut bench = Bench::new();
    assert_eq!(bench.sent(), ["sync 1"]);
    bench.tell([
        Event::Card(HEADSET),
        Event::Defaults(DEFAULTS),
        node(VIRTUAL, "filter", None),
        node(STAND_IN, "bluez_input.1", Some(HEADSET)),
        node(NODE, "alsa_card", Some(CARD)),
        Event::Card(CARD),
    ]);
    // PipeWire itself mutes the card and tells its state, whoever hangs. The
    // session manager carries out orders for the headset.
    let at_once = [
        "follow 8",
        "follow 9",
        "follow 10",
        "mute node 10",
        "read 10",
        "sync 2",
    ];
    assert_eq!(bench.sent(), at_once);
    assert!(!bench.mixer.is_idle());
    bench.tell([node(NODE + 1, "alsa_card.2", Some(CARD)), sign(1)]);
    let at_once = ["follow 11", "mute node 11", "read 11", "sync 3"];
    let later = [
        "mute node 9",
        "follow 6",
        "follow 3",
        "follow 5",
        "read 9",
        "sync 4",
    ];
    assert_eq!(bench.sent(), [&at_once[..], &later].concat());
}

#[test]
fn what_has_gone_at_once_is_not_followed() {
    let mut bench = Bench::new();
    bench.tell([
        Event::Card(CARD),
        Event::Defaults(DEFAULTS),
        Event::Gone(CARD),
    ]);
    bench.tell([Event::Gone(DEFAULTS), sign(1)]);
    assert_eq!(bench.sent(), ["sync 1", "forget 5", "forget 3"]);
    assert!(bench.mixer.is_idle());
}

#[test]
fn a_microphone_of_a_card_is_muted_in_both_places() {
    let mut bench = Bench::new();
    bench.tell([Event::Card(CARD), node(NODE, "alsa_card", Some(CARD))]);
    bench.done();
    bench.tell(details(NODE, Some(4), false));
    bench.tell([Event::Changed(CARD)]);
    bench.sent();
    // Another port of the card is no business of this node.
    bench.answer([
        both(NODE, false),
        route(CARD, 7, 3, false),
        route(CARD, 1, 4, false),
    ]);
    let expected = [
        "mute route 1 of 5 for 4",
        "mute node 10 both",
        "read 5",
        "read 10",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), expected);
    assert!(!bench.engine.settled());
    bench.answer([
        both(NODE, true),
        route(CARD, 7, 3, false),
        route(CARD, 1, 4, true),
    ]);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
    assert_eq!(bench.sent(), [""; 0]);
}

/// Without the numbers of the signs, which are of no interest.
fn starts(sent: &[String]) -> Vec<&str> {
    sent.iter()
        .map(|line| {
            if line.starts_with("sync") {
                "sync"
            } else {
                line
            }
        })
        .collect()
}

/// The card in the bench is muted. The node comes first, and it is known to be
/// muted before the session manager has to do anything.
const MUTING: [&str; 6] = [
    "mute node 10 both",
    "read 10",
    "sync",
    "mute route 1 of 5 for 4",
    "read 5",
    "sync",
];

#[test]
fn the_node_opens_last_and_mutes_first() {
    let mut bench = Bench::with_card();
    bench.press();
    let expected = [
        "open route 1 of 5 for 4",
        "open node 10 both",
        "read 5",
        "read 10",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), expected);
    bench.answer([both(NODE, false), route(CARD, 1, 4, false)]);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
    bench.release();
    assert_eq!(starts(&bench.sent()), MUTING);
}

#[test]
fn the_stand_in_for_a_headset_has_no_second_state() {
    let mut bench = Bench::new();
    bench.tell([
        Event::Card(HEADSET),
        node(STAND_IN, "bluez_input.1", Some(HEADSET)),
    ]);
    bench.done();
    bench.tell(details(STAND_IN, Some(0), true));
    bench.tell([Event::Changed(HEADSET)]);
    // While it plays music, the headset has no input, so there is only the node.
    bench.settle(&[plain(STAND_IN, true)]);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
    bench.sent();
    bench.press();
    assert_eq!(starts(&bench.sent()), ["open node 9", "read 9", "sync"]);
    bench.answer([plain(STAND_IN, false)]);

    // A program records from it, so the headset changes over.
    bench.tell([Event::Changed(HEADSET)]);
    assert_eq!(starts(&bench.sent()), ["read 6", "sync"]);
    bench.answer([route(HEADSET, 2, 0, true)]);
    assert!(!bench.engine.settled());
    bench.tick();
    let expected = [
        "open route 2 of 6 for 0",
        "open node 9",
        "read 6",
        "read 9",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), expected);
    bench.answer([plain(STAND_IN, false), route(HEADSET, 2, 0, false)]);
    assert!(bench.engine.settled());
    bench.release();
    let expected = [
        "mute node 9",
        "mute route 2 of 6 for 0",
        "read 6",
        "read 9",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), expected);
    // Muted in one place only, which is not enough.
    bench.answer([plain(STAND_IN, false), route(HEADSET, 2, 0, true)]);
    assert!(!bench.engine.settled());
    bench.now += 100 * MS;
    bench.tick();
    assert_eq!(starts(&bench.sent()), expected);
    bench.answer([plain(STAND_IN, true), route(HEADSET, 2, 0, true)]);
    assert!(bench.engine.settled());
}

#[test]
fn what_goes_before_everything_is_listed_is_not_followed() {
    let mut bench = Bench::new();
    bench.sent();
    bench.tell([
        Event::Card(CARD),
        Event::Card(HEADSET),
        Event::Defaults(DEFAULTS),
        Event::Gone(HEADSET),
    ]);
    assert_eq!(bench.sent(), ["forget 6"]);
    bench.done();
    assert_eq!(bench.sent(), ["follow 5", "follow 3", "sync 2"]);
}

#[test]
fn a_node_without_a_port_in_use_is_all_there_is() {
    for (port, routes) in [
        (None, vec![route(CARD, 1, 4, true)]),
        (Some(4), vec![]),
        (Some(4), vec![route(CARD, 1, 3, true)]),
    ] {
        let mut bench = Bench::new();
        bench.tell([Event::Card(CARD), node(NODE, "alsa_pro", Some(CARD))]);
        bench.done();
        bench.tell(details(NODE, port, false));
        bench.tell([Event::Changed(CARD)]);
        bench.settle(&[vec![plain(NODE, true)], routes].concat());
        assert!(bench.engine.settled() && bench.mixer.is_idle());
        bench.press();
        assert_eq!(starts(&bench.sent()), ["open node 10", "read 10", "sync"]);
    }
}

#[test]
fn a_route_that_comes_late_gets_its_volume_back() {
    let mut bench = Bench::new();
    bench.engine.press(0, bench.now);
    bench.tell([Event::Card(CARD), node(NODE, "alsa_card", Some(CARD))]);
    bench.done();
    bench.tell(details(NODE, Some(4), false));
    bench.tell([Event::Changed(CARD)]);
    bench.answer([both(NODE, true)]);
    bench.done();
    assert!(bench.mixer.server.sent.contains(&"open node 10".into()));
    bench.settle(&[both(NODE, false)]);
    bench.tell([Event::Changed(CARD)]);
    let states = [both(NODE, false), route(CARD, 1, 4, false)];
    bench.settle(&states);
    assert!(
        !bench.engine.settled(),
        "it is open, but with the wrong volume"
    );
    bench.now += 100 * MS;
    bench.tick();
    assert_eq!(
        bench.sent()[..2],
        ["open route 1 of 5 for 4", "open node 10 both"]
    );
    bench.answer(states);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
}

#[test]
fn a_route_that_comes_late_is_muted_with_its_node() {
    let mut bench = Bench::new();
    bench.tell([Event::Card(CARD), node(NODE, "alsa_card", Some(CARD))]);
    bench.done();
    bench.tell(details(NODE, Some(4), false));
    bench.tell([Event::Changed(CARD)]);
    bench.settle(&[plain(NODE, true)]);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
    bench.tell([Event::Changed(CARD)]);
    bench.settle(&[route(CARD, 1, 4, true)]);
    // Both are muted, but the volume of the card would have no effect later on.
    assert!(!bench.engine.settled());
    bench.now += 100 * MS;
    bench.tick();
    assert_eq!(starts(&bench.sent()), MUTING);
    bench.answer([both(NODE, true), route(CARD, 1, 4, true)]);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
}

#[test]
fn a_lost_order_is_repeated_at_once() {
    let mut bench = Bench::new();
    bench.tell([
        node(NODE, "one", Some(CARD)),
        node(NODE + 1, "two", Some(CARD)),
    ]);
    bench.tell([Event::Card(CARD)]);
    bench.done();
    bench.tell(details(NODE, None, false));
    bench.tell(details(NODE + 1, None, false));
    bench.answer([plain(NODE, false), plain(NODE + 1, true)]);
    bench.tell([Event::Changed(CARD)]);
    bench.done();
    bench.sent();
    // Now that the card is known, it is clear that nothing else was to be done.
    bench.done();
    assert_eq!(starts(&bench.sent()), ["mute node 10", "read 10", "sync"]);
    bench.answer([plain(NODE, true)]);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
}

#[test]
fn news_of_a_node_count_unless_the_answer_is_newer() {
    let mut bench = Bench::with_card();
    bench.tell([Event::Changed(NODE)]);
    assert_eq!(starts(&bench.sent()), ["read 10", "sync"]);
    bench.tell([Event::Changed(NODE)]);
    bench.answer([both(NODE, true)]);
    assert_eq!(bench.sent(), [""; 0]);
    assert!(bench.mixer.is_idle());
    bench.tell([Event::Changed(NODE)]);
    bench.sent();
    let signs = bench.mixer.server.signs;
    bench.tell([both(NODE, true), Event::Changed(NODE), sign(signs)]);
    assert_eq!(starts(&bench.sent()), ["read 10", "sync"]);
}

#[test]
fn a_card_has_to_say_twice_that_it_has_no_inputs() {
    let mut bench = Bench::with_card();
    bench.tell([Event::Changed(CARD)]);
    let number = bench.mixer.server.numbers[&CARD];
    bench.sent();
    // The sign comes before the answer, which does not count any more.
    bench.done();
    assert_eq!(starts(&bench.sent()), ["read 5", "sync"]);
    assert!(!bench.mixer.is_idle());
    let late = Route {
        index: 3,
        port: 4,
        muted: false,
    };
    bench.tell([Event::Route {
        card: CARD,
        number,
        route: late,
    }]);
    assert_eq!(bench.sent(), [""; 0]);
    bench.answer([route(CARD, 1, 4, true)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    bench.now += 3 * SECOND;
    // The input has not been away, so this is a change by hand.
    bench.tell([Event::Changed(NODE), Event::Changed(CARD)]);
    bench.answer([both(NODE, false), route(CARD, 1, 4, false)]);
    assert!(bench.engine.manual() && !bench.engine.muted());

    let mut bench = Bench::with_card();
    bench.tell([Event::Changed(CARD)]);
    bench.done();
    bench.press();
    assert_eq!(starts(&bench.sent()), ["read 5", "sync", "read 5", "sync"]);
    bench.done();
    assert_eq!(starts(&bench.sent()), ["open node 10", "read 10", "sync"]);
    bench.answer([plain(NODE, false)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    // The next time, it has to do so again.
    bench.tell([Event::Changed(CARD)]);
    bench.done();
    assert_eq!(starts(&bench.sent()), ["read 5", "sync", "read 5", "sync"]);
}

#[test]
fn an_answer_after_its_sign_is_asked_for_again() {
    let mut bench = Bench::with_card();
    bench.tell([Event::Changed(CARD)]);
    let number = bench.mixer.server.numbers[&CARD];
    bench.answer([route(CARD, 1, 4, true)]);
    bench.sent();
    assert!(bench.mixer.is_idle());
    let late = |index, port| Event::Route {
        card: CARD,
        number,
        route: Route {
            index,
            port,
            muted: false,
        },
    };
    bench.tell([late(2, 3), late(3, 2)]);
    assert!(!bench.mixer.is_idle());
    assert_eq!(starts(&bench.sent()), ["read 5", "sync"]);
    // Nothing of it is mixed up with the next answer.
    bench.tell([late(4, 4)]);
    assert_eq!(bench.sent(), [""; 0]);
    bench.answer([route(CARD, 1, 4, true)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    bench.press();
    assert_eq!(bench.sent()[0], "open route 1 of 5 for 4");

    // The same for a node.
    let mut bench = Bench::with_card();
    bench.tell([Event::Changed(NODE)]);
    let number = bench.mixer.server.numbers[&NODE];
    bench.answer([both(NODE, true)]);
    bench.sent();
    bench.tell([Event::Mute {
        id: NODE,
        number,
        muted: false,
        soft: Some(false),
    }]);
    assert_eq!(starts(&bench.sent()), ["read 10", "sync"]);
    bench.answer([both(NODE, true)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
}

#[test]
fn a_card_with_news_is_read_before_it_is_told_anything() {
    let mut bench = Bench::with_card();
    // A headset is plugged in, and the button is pressed before anyone could ask.
    bench.tell([Event::Changed(CARD)]);
    bench.press();
    assert_eq!(starts(&bench.sent()), ["read 5", "sync"]);
    bench.answer([route(CARD, 2, 4, true)]);
    let expected = [
        "open route 2 of 5 for 4",
        "open node 10 both",
        "read 5",
        "read 10",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), expected);
    bench.answer([both(NODE, false), route(CARD, 2, 4, false)]);

    // The other way around, the node does not wait.
    bench.engine.release(0, bench.now);
    bench.tell([Event::Changed(CARD)]);
    let expected = ["mute node 10 both", "read 10", "sync", "read 5", "sync"];
    assert_eq!(starts(&bench.sent()), expected);
    bench.answer([both(NODE, true), route(CARD, 1, 4, false)]);
    assert_eq!(
        starts(&bench.sent()),
        ["mute route 1 of 5 for 4", "read 5", "sync"]
    );
    bench.answer([route(CARD, 1, 4, true)]);
    assert!(bench.engine.settled() && bench.mixer.is_idle());
}

#[test]
fn news_that_come_with_the_answer_make_it_out_of_date() {
    let mut bench = Bench::with_card();
    bench.press();
    bench.sent();
    let signs = bench.mixer.server.signs;
    bench.tell([
        both(NODE, false),
        route(CARD, 1, 4, true),
        Event::Changed(CARD),
        sign(signs),
    ]);
    // Nothing is known, so nothing is wrong yet.
    assert_eq!(starts(&bench.sent()), ["read 5", "sync"]);
    assert_eq!(bench.engine.deadline(), None);
    bench.answer([route(CARD, 1, 4, false)]);
    assert!(bench.engine.settled());
}

#[test]
fn nothing_opens_while_an_answer_is_missing() {
    let mut bench = Bench::with_card();
    bench.tell([node(VIRTUAL, "filter", None)]);
    bench.sent();
    // The session manager hangs, and nobody knows until when.
    bench.press();
    bench.press();
    assert_eq!(bench.sent(), [""; 0]);
    // The node has not been told to open, so it is still muted.
    bench.release();
    assert_eq!(
        starts(&bench.sent()),
        ["mute route 1 of 5 for 4", "read 5", "sync"]
    );
    bench.press();
    assert_eq!(bench.sent(), [""; 0]);
    bench.answer([route(CARD, 1, 4, true)]);
    assert_eq!(
        starts(&bench.sent())[..2],
        ["open route 1 of 5 for 4", "open node 10 both"]
    );
}

#[test]
fn an_answer_from_before_an_order_does_not_count() {
    let mut bench = Bench::with_card();
    bench.press();
    bench.sent();
    bench.release();
    assert_eq!(bench.sent(), ["mute node 10 both"]);
    // Open, exactly as it was ordered at first. This is no change by hand.
    bench.answer([both(NODE, false), route(CARD, 1, 4, false)]);
    assert!(!bench.engine.manual() && !bench.engine.settled());
    assert_eq!(starts(&bench.sent()), &MUTING[1..]);
    bench.answer([both(NODE, true), route(CARD, 1, 4, true)]);
    assert!(!bench.engine.manual() && bench.engine.settled());
}

#[test]
fn the_default_microphone_follows_what_a_desktop_does() {
    let mut bench = Bench::with_card();
    bench.tell([Event::Changed(NODE), Event::Changed(CARD)]);
    bench.answer([both(NODE, false), route(CARD, 1, 4, false)]);
    assert!(bench.engine.manual() && !bench.engine.muted());
    assert_eq!(bench.shown(), [Some(false)]);
    // There is no harm in saying it again.
    let expected = [
        "read 10",
        "sync",
        "read 5",
        "sync",
        "open route 1 of 5 for 4",
        "open node 10 both",
        "read 5",
        "read 10",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), expected);
}

#[test]
fn a_card_announces_a_change_before_an_answer_about_it_counts() {
    let mut bench = Bench::with_card();
    bench.press();
    bench.sent();
    // The order has just gone out, and this is older.
    bench.answer([both(NODE, false), route(CARD, 1, 4, true)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    assert_eq!(bench.sent(), [""; 0]);
    assert_eq!(bench.shown(), [Some(false)]);
    // The same goes for whatever is read before the next announcement.
    bench.now += 3 * SECOND;
    bench.tell([Event::Changed(NODE)]);
    bench.answer([both(NODE, false)]);
    assert!(!bench.engine.muted() && bench.mixer.is_idle());
    bench.sent();

    bench.tell([Event::Changed(CARD)]);
    bench.answer([route(CARD, 1, 4, true)]);
    assert!(bench.engine.muted(), "someone else has muted it");
    bench.settle(&[both(NODE, true), route(CARD, 1, 4, true)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
}

#[test]
fn an_old_answer_does_not_open_what_someone_has_muted() {
    let mut bench = Bench::with_card();
    bench.press();
    bench.settle(&[both(NODE, false), route(CARD, 1, 4, false)]);
    bench.now += 3 * SECOND;
    bench.tell([Event::Changed(NODE), Event::Changed(CARD)]);
    let old = route(CARD, 1, 4, false);
    bench.answer([both(NODE, true), old.clone()]);
    bench.sent();
    bench.now += 99 * MS;
    bench.tick();
    assert_eq!(bench.sent(), [""; 0]);
    bench.now += MS;
    bench.tick();
    assert!(bench.engine.muted());
    // The node is muted already.
    let expected = ["mute route 1 of 5 for 4", "read 5", "sync"];
    assert_eq!(starts(&bench.sent()), expected);
    // The card has been muted all the time, so it announces nothing.
    bench.answer([old]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    assert_eq!(bench.sent(), [""; 0]);
    assert_eq!(bench.shown(), [Some(true)]);
}

#[test]
fn whoever_mutes_the_card_is_obeyed_at_once() {
    let mut bench = Bench::with_card();
    bench.press();
    bench.settle(&[both(NODE, false), route(CARD, 1, 4, false)]);
    bench.now += 3 * SECOND;
    bench.tell([Event::Changed(CARD)]);
    bench.sent();
    // The node is going to follow, but nobody has to wait for that.
    bench.answer([route(CARD, 1, 4, true)]);
    assert!(bench.engine.muted());
    assert_eq!(starts(&bench.sent()), MUTING);
}

#[test]
fn the_route_alone_counts_for_a_headset() {
    let mut bench = Bench::new();
    bench.tell([
        Event::Card(HEADSET),
        Event::Defaults(DEFAULTS),
        node(STAND_IN, "bluez_input.1", Some(HEADSET)),
    ]);
    bench.done();
    bench.tell(details(STAND_IN, Some(0), true));
    bench.tell([
        Event::Changed(HEADSET),
        Event::Default(Some("bluez_input.1".into())),
    ]);
    bench.settle(&[plain(STAND_IN, true), route(HEADSET, 2, 0, true)]);
    bench.press();
    bench.settle(&[plain(STAND_IN, false), route(HEADSET, 2, 0, false)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    bench.now += 3 * SECOND;
    // Its node never follows, so this does not tell of a muted headset.
    bench.tell([Event::Changed(STAND_IN)]);
    bench.sent();
    bench.answer([plain(STAND_IN, true)]);
    bench.now += 100 * MS;
    bench.tick();
    assert!(!bench.engine.muted());
    let expected = [
        "open route 2 of 6 for 0",
        "open node 9",
        "read 6",
        "read 9",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), expected);
}

#[test]
fn the_first_state_of_a_node_counts() {
    let mut bench = Bench::new();
    bench.tell([node(VIRTUAL, "filter", None), Event::Defaults(DEFAULTS)]);
    bench.done();
    bench.tell(details(VIRTUAL, None, false));
    bench.tell([Event::Default(Some("filter".into()))]);
    bench.settle(&[plain(VIRTUAL, true), plain(VIRTUAL, false)]);
    assert_eq!(bench.shown(), [Some(true)]);
}

#[test]
fn a_node_that_does_not_tell_is_told_anyway() {
    let mut bench = Bench::new();
    bench.tell([node(NODE, "alsa_card", Some(CARD))]);
    bench.done();
    bench.tell(details(NODE, None, false));
    bench.settle(&[]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    assert_eq!(bench.shown(), [None]);
    bench.press();
    assert_eq!(starts(&bench.sent()), ["open node 10", "read 10", "sync"]);
}

#[test]
fn what_is_gone_is_forgotten() {
    let mut bench = Bench::with_card();
    bench.press();
    bench.sent();
    bench.tell([Event::Gone(NODE), Event::Gone(CARD), Event::Gone(77)]);
    assert_eq!(bench.sent(), ["forget 10", "forget 5", "forget 77"]);
    // Answers and news that were under way.
    bench.answer([
        both(NODE, false),
        route(CARD, 1, 4, false),
        Event::Changed(NODE),
    ]);
    bench.tell(details(NODE, Some(4), false));
    assert_eq!((bench.sent().len(), bench.shown()), (0, vec![]));
    assert!(bench.engine.settled() && bench.mixer.is_idle());
}

#[test]
fn a_node_outlives_its_card() {
    let mut bench = Bench::with_card();
    bench.tell([Event::Gone(CARD)]);
    bench.sent();
    bench.press();
    assert_eq!(starts(&bench.sent()), ["open node 10", "read 10", "sync"]);
}

#[test]
fn without_a_session_manager_there_is_no_default_source() {
    let mut bench = Bench::with_card();
    bench.tell([node(VIRTUAL, "filter", None)]);
    bench.tell(details(VIRTUAL, None, false));
    bench.settle(&[plain(VIRTUAL, true)]);
    assert_eq!(bench.shown(), [Some(true)]);
    bench.tell([Event::Default(Some("filter".into()))]);
    assert_eq!(bench.shown().len(), 2);
    bench.tell([Event::Gone(DEFAULTS)]);
    assert_eq!(bench.shown().len(), 1);
    // Another one takes over.
    bench.tell([Event::Defaults(DEFAULTS + 1)]);
    assert!(bench.sent().contains(&"follow 4".into()));
    bench.tell([Event::Default(Some("filter".into()))]);
    assert_eq!(bench.shown().len(), 2);
}

#[test]
fn it_is_idle_when_everything_is_known_and_done() {
    let mut bench = Bench::new();
    assert!(!bench.mixer.is_idle());
    bench.done();
    assert!(bench.mixer.is_idle());

    bench.tell([Event::Card(CARD)]);
    assert!(!bench.mixer.is_idle(), "the card has not told anything yet");
    bench.done();
    assert!(!bench.mixer.is_idle(), "nothing is known about the card");
    bench.tell([Event::Changed(CARD)]);
    bench.tell([node(NODE, "alsa_card", Some(CARD))]);
    bench.answer([route(CARD, 1, 4, true)]);
    assert!(
        !bench.mixer.is_idle(),
        "nobody knows where the node belongs"
    );
    bench.tell(details(NODE, Some(4), false));
    assert!(!bench.mixer.is_idle(), "the order has not been answered");
    bench.settle(&[both(NODE, true), route(CARD, 1, 4, true)]);
    assert!(bench.mixer.is_idle());
}

#[test]
fn a_connection_is_given_up_if_something_may_stay_open_because_of_it() {
    let overdue = 500 * MS;
    let mut bench = Bench::with_card();
    let deadline = |bench: &mut Bench, change: &mut dyn FnMut(&mut Bench)| {
        change(bench);
        bench.now += MS;
        bench.mixer.deadline(&bench.engine)
    };
    assert_eq!(deadline(&mut bench, &mut |_| {}), None);
    // The session manager does not answer, but the node is known to be muted.
    let news = &mut |bench: &mut Bench| bench.tell([Event::Changed(CARD)]);
    assert_eq!(deadline(&mut bench, news), None);
    // Now something has happened to the node. The oldest request counts.
    let asked = bench.now - MS;
    let news = &mut |bench: &mut Bench| bench.tell([Event::Changed(NODE)]);
    assert_eq!(deadline(&mut bench, news), Some(asked + overdue));
    bench.settle(&[both(NODE, true), route(CARD, 1, 4, true)]);
    assert_eq!(deadline(&mut bench, &mut |_| {}), None);

    // Being open is as it should be, until the button is released.
    let asked = bench.now;
    assert_eq!(deadline(&mut bench, &mut Bench::press), None);
    assert_eq!(
        deadline(&mut bench, &mut Bench::release),
        Some(asked + overdue)
    );
    let signs = bench.mixer.server.signs;
    let answer = [both(NODE, false), route(CARD, 1, 4, false), sign(signs)];
    let asked = bench.now;
    let news = &mut |bench: &mut Bench| bench.tell(answer.clone());
    assert_eq!(deadline(&mut bench, news), Some(asked + overdue));
    // The node is muted, and only the card hangs.
    bench.sent();
    let muted = [both(NODE, true), sign(signs + 1)];
    let news = &mut |bench: &mut Bench| bench.tell(muted.clone());
    assert_eq!(deadline(&mut bench, news), None);
    // Half muted is not muted.
    bench.tell([Event::Changed(NODE)]);
    bench.answer([plain(NODE, true), route(CARD, 1, 4, true)]);
    let asked = bench.now;
    let news = &mut |bench: &mut Bench| bench.tell([Event::Changed(CARD)]);
    assert_eq!(deadline(&mut bench, news), Some(asked + overdue));
}

#[test]
fn an_answer_can_be_on_its_way_when_the_first_one_is_overdue() {
    let mut bench = Bench::with_card();
    bench.tell([Event::Changed(CARD)]);
    bench.now += 10 * SECOND;
    // It hangs no longer, but the news come before the answer.
    bench.tell([Event::Changed(NODE)]);
    let deadline = bench.mixer.deadline(&bench.engine);
    assert_eq!(deadline, Some(bench.now + 20 * MS));
    // Another reason to ask does not change that.
    bench.now += 5 * MS;
    bench.tell([node(VIRTUAL, "filter", None)]);
    assert_eq!(bench.mixer.deadline(&bench.engine), deadline);
    bench.settle(&[both(NODE, true), route(CARD, 1, 4, true)]);
    bench.answer([]);
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
}

#[test]
fn nothing_can_be_done_about_nodes_of_others_or_silent_ones() {
    let mut bench = Bench::new();
    bench.tell([
        node(STAND_IN, "bluez_input.1", Some(HEADSET)),
        node(VIRTUAL, "filter", None),
    ]);
    bench.done();
    bench.tell([Event::Card(HEADSET)]);
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
    bench.tell([node(NODE, "alsa_card", Some(CARD))]);
    bench.tell(details(NODE, None, false));
    bench.settle(&[]);
    bench.tell([Event::Card(CARD)]);
    assert!(!bench.mixer.is_idle());
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
    // This one is open, but not in use, so that is as it should be.
    bench.tell([node_of(false, NODE + 1, "null", None)]);
    bench.tell(details(NODE + 1, None, false));
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
    bench.tell([plain(NODE + 1, false)]);
    assert!(!bench.mixer.is_idle());
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
}

/// With a virtual source as the default one, which is muted by now.
fn with_filter(program: bool, before: bool) -> Bench {
    let mut bench = Bench::with_card();
    bench.tell([node_of(program, VIRTUAL, "filter", None)]);
    bench.tell(details(VIRTUAL, None, false));
    bench.settle(&[plain(VIRTUAL, before)]);
    bench.tell([Event::Default(Some("filter".into()))]);
    // One of another program may still have to carry out an earlier order.
    let told = bench.mixer.server.sent.contains(&"mute node 8".into());
    assert_eq!(told, program || !before);
    bench.settle(&[plain(VIRTUAL, true)]);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    bench
}

#[test]
fn a_source_of_another_program_comes_last() {
    let mut bench = with_filter(true, true);
    bench.press();
    let open = [
        "open route 1 of 5 for 4",
        "open node 10 both",
        "read 5",
        "read 10",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), open);
    // The card has news, so the program has to wait.
    let answer = [route(CARD, 1, 4, false), both(NODE, false)];
    bench.answer(answer.into_iter().chain([Event::Changed(CARD)]));
    assert_eq!(starts(&bench.sent()), ["read 5", "sync"]);
    bench.answer([route(CARD, 1, 4, false)]);
    let asked = bench.now;
    let last = ["open node 8", "read 8", "sync"];
    assert_eq!(starts(&bench.sent()), last);
    // It hangs, and everything else waits for it now.
    bench.now += MS;
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
    bench.release();
    let mute = [
        "mute node 10 both",
        "read 10",
        "sync",
        "mute route 1 of 5 for 4",
        "read 5",
        "sync",
    ];
    assert_eq!(starts(&bench.sent()), mute);
    let overdue = Some(asked + 500 * MS);
    assert_eq!(bench.mixer.deadline(&bench.engine), overdue);
}

#[test]
fn nobody_waits_for_a_source_that_is_not_controlled_any_more() {
    for (program, before) in [(true, false), (true, true), (false, false)] {
        let mut bench = with_filter(program, before);
        // As long as it is in use, it may take its time.
        bench.press();
        bench.answer([both(NODE, false), route(CARD, 1, 4, false)]);
        let asked = bench.now;
        bench.now += SECOND;
        assert_eq!(bench.mixer.deadline(&bench.engine), None);
        // Now it gets back its own state, and that must not take long.
        bench.tell([Event::Default(Some("alsa_card".into()))]);
        let overdue = program.then_some(asked + 500 * MS);
        assert_eq!(bench.mixer.deadline(&bench.engine), overdue);
        // This is not the answer yet, but the one to what came before.
        let asked = bench.now;
        bench.answer([plain(VIRTUAL, false)]);
        assert_eq!(bench.mixer.is_idle(), !program);
        let overdue = program.then_some(asked + 500 * MS);
        assert_eq!(bench.mixer.deadline(&bench.engine), overdue);
        bench.answer([plain(VIRTUAL, before)]);
        assert_eq!(bench.mixer.deadline(&bench.engine), None);
        // PipeWire answers if there is only something to read.
        bench.tell([Event::Changed(VIRTUAL)]);
        assert!(!bench.mixer.is_idle());
        assert_eq!(bench.mixer.deadline(&bench.engine), None);
    }
}

#[test]
fn a_program_that_hangs_does_not_keep_a_headset_open() {
    let mut bench = with_filter(true, false);
    bench.tell([
        Event::Card(HEADSET),
        node(STAND_IN, "bluez_input.1", Some(HEADSET)),
    ]);
    bench.tell(details(STAND_IN, Some(0), true));
    bench.tell([Event::Changed(HEADSET)]);
    let states = [plain(VIRTUAL, true), plain(STAND_IN, true)];
    bench.settle(&states);
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    // If it is the session manager that hangs, nothing helps.
    bench.tell([Event::Changed(HEADSET), Event::Changed(STAND_IN)]);
    assert!(!bench.mixer.is_idle());
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
    bench.settle(&states);
    assert!(bench.mixer.is_idle());
    // Someone else has opened the virtual source, so it is told again.
    bench.tell([Event::Changed(VIRTUAL)]);
    bench.answer([plain(VIRTUAL, false)]);
    bench.sent();
    let asked = bench.now;
    bench.tick();
    let last = ["mute node 8", "read 8", "sync"];
    assert_eq!(starts(&bench.sent()), last);
    assert_eq!(bench.mixer.deadline(&bench.engine), None);
    bench.now += 100 * MS;
    bench.tell([Event::Changed(STAND_IN)]);
    let overdue = Some(asked + 500 * MS);
    assert_eq!(bench.mixer.deadline(&bench.engine), overdue);
}

#[test]
fn several_microphones_do_not_wait_for_each_other() {
    let mut bench = Bench::with_card();
    bench.tell([
        node(NODE + 1, "alsa_card.2", Some(CARD)),
        Event::Changed(CARD),
    ]);
    bench.tell([Event::Card(HEADSET)]);
    bench.tell([node(STAND_IN, "bluez_input.1", Some(HEADSET))]);
    bench.tell(details(NODE + 1, Some(5), false));
    bench.tell(details(STAND_IN, Some(0), true));
    bench.tell([Event::Changed(HEADSET)]);
    let muted = |muted| {
        [
            both(NODE, muted),
            both(NODE + 1, muted),
            plain(STAND_IN, muted),
            route(CARD, 1, 4, muted),
            route(CARD, 2, 5, muted),
            route(HEADSET, 1, 0, muted),
        ]
    };
    bench.settle(&muted(true));
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    bench.press();
    let opened = bench.sent();
    let expected = [
        "open route 1 of 6 for 0",
        "open node 9",
        "open route 1 of 5 for 4",
    ];
    assert_eq!(opened[..3], expected);
    assert!(opened.contains(&"open node 11 both".into()));
    bench.answer(muted(false));
    assert!(bench.mixer.is_idle() && bench.engine.settled());
    bench.release();
    let expected = [
        "mute node 10 both",
        "mute node 11 both",
        "read 10",
        "read 11",
        "sync",
        "mute node 9",
        "mute route 1 of 6 for 0",
        "mute route 1 of 5 for 4",
        "mute route 2 of 5 for 5",
    ];
    assert_eq!(starts(&bench.sent())[..9], expected);
}
