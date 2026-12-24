//! Decides whether the microphones are muted. Nothing here touches a device:
//! events go in, orders come out, and the time is an argument.

use std::collections::BTreeMap;
use std::mem;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::{Action, Config};

/// Time since any fixed moment.
pub type Time = Duration;

/// The session manager gives a new microphone or route the mute state that it
/// had stored. Until this has passed, also after another source has become the
/// default one, a change is not taken for the user's.
const SETTLING: Duration = Duration::from_secs(2);

/// The second control of a microphone may follow the first one this late.
const LAG: Duration = Duration::from_millis(100);

/// Pauses between repetitions of an order that has no effect. They double each
/// time and start over when there has been no trouble for a while.
const FIRST_PAUSE: Duration = Duration::from_millis(50);
const LONGEST_PAUSE: Duration = Duration::from_secs(2);
const CALM: Duration = Duration::from_secs(5);

/// The number of repetitions after which an order counts as failing.
const PATIENCE: u32 = 3;

/// Something that programs can record from.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub name: String,
    pub description: String,
    /// Part of a sound card, a headset or another device. These are always
    /// controlled, and virtual ones only while they are the default source.
    pub hardware: bool,
}

/// What a source reports after every request to it has been answered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct State {
    /// The mute state that desktops show.
    pub muted: bool,
    /// Some sources can be muted in two places. This says that both agree.
    pub complete: bool,
    /// The place that desktops show is open, but the other one is muted, which
    /// it should not be by itself. What is known of the first one may be old.
    pub closed: bool,
    /// The input of the card in use, such as that of a headset. Each one has a
    /// mute state of its own.
    pub route: Option<(u32, i32)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Command {
    Mute,
    Unmute,
    Toggle,
}

/// A controlled source, for display.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Microphone {
    pub name: String,
    pub description: String,
    pub default: bool,
    /// None if it is not known.
    pub muted: Option<bool>,
}

#[derive(Debug)]
struct Held {
    since: Time,
    /// The hold limit has passed, so this no longer opens the microphones.
    expired: bool,
}

#[derive(Debug)]
struct Entry {
    source: Source,
    /// The inner value is None if the source does not tell whether it is muted.
    report: Option<Option<State>>,
    settled_at: Time,
    /// The mute state that it must have. None if it is not controlled.
    order: Option<bool>,
    /// The order has been seen to be in effect.
    confirmed: bool,
    repeat_at: Option<Time>,
    repeated_at: Option<Time>,
    repetitions: u32,
    /// What a virtual source gets back when it is no longer controlled.
    before: Option<bool>,
}

#[derive(Debug)]
pub struct Engine {
    actions: Vec<Action>,
    release_delay: Duration,
    hold_limit: Option<Duration>,

    held: BTreeMap<usize, Held>,
    /// The end of the release delay.
    closes_at: Option<Time>,
    /// A mute state set by a command, a toggle button or another program. It
    /// lasts until a talk button is used. Being open also ends when the default
    /// source changes or goes, because it was meant for that one.
    manual: Option<bool>,
    stopping: bool,

    default: Option<String>,
    sources: BTreeMap<u32, Entry>,

    /// Not yet collected.
    orders: BTreeMap<u32, bool>,
    complaints: Vec<String>,
}

impl Engine {
    pub fn new(config: &Config) -> Self {
        Self {
            actions: config.buttons.iter().map(|button| button.action).collect(),
            release_delay: config.release_delay(),
            hold_limit: config.hold_limit(),
            held: BTreeMap::new(),
            closes_at: None,
            manual: None,
            stopping: false,
            default: None,
            sources: BTreeMap::new(),
            orders: BTreeMap::new(),
            complaints: Vec::new(),
        }
    }

    /// Whether the microphones are to be muted.
    pub fn muted(&self) -> bool {
        self.stopping || self.holds_mute() || self.manual.unwrap_or(!self.talking())
    }

    /// Whether something other than a held button decides.
    pub fn manual(&self) -> bool {
        self.manual.is_some()
    }

    pub fn is_held(&self, button: usize) -> bool {
        self.held.contains_key(&button)
    }

    fn holds_mute(&self) -> bool {
        self.held
            .keys()
            .any(|button| self.actions[*button] == Action::Mute)
    }

    fn talking(&self) -> bool {
        let talks = |(button, held): (&usize, &Held)| {
            self.actions[*button] == Action::Talk && !held.expired
        };
        self.closes_at.is_some() || self.held.iter().any(talks)
    }

    pub fn press(&mut self, button: usize, now: Time) {
        self.tick(now);
        if self.is_held(button) {
            return;
        }
        let muted = self.muted();
        self.held.insert(
            button,
            Held {
                since: now,
                expired: false,
            },
        );
        match self.actions[button] {
            Action::Talk => {
                self.manual = None;
                self.closes_at = None;
            }
            Action::Mute => {}
            Action::Toggle => self.set(!muted),
        }
        self.update();
    }

    pub fn release(&mut self, button: usize, now: Time) {
        self.tick(now);
        let open = !self.muted();
        if self.held.remove(&button).is_some() && self.actions[button] == Action::Talk {
            self.manual = None;
            self.closes_at = None;
            if open && !self.talking() && !self.release_delay.is_zero() {
                self.closes_at = Some(now + self.release_delay);
            }
        }
        self.update();
    }

    /// Like a release, but without a delay: the device of the button is gone.
    pub fn lose(&mut self, button: usize, now: Time) {
        self.tick(now);
        if self.held.remove(&button).is_some() && self.actions[button] == Action::Talk {
            self.manual = None;
            self.closes_at = None;
        }
        self.update();
    }

    pub fn command(&mut self, command: Command, now: Time) {
        self.tick(now);
        match command {
            Command::Mute => self.set(true),
            Command::Unmute => self.set(false),
            Command::Toggle => self.set(!self.muted()),
        }
        self.update();
    }

    /// While a mute button is held, nothing opens the microphones, not even
    /// after its release.
    fn set(&mut self, muted: bool) {
        if muted || !self.holds_mute() {
            self.manual = Some(muted);
            self.closes_at = None;
        }
    }

    fn end_opening(&mut self) {
        self.manual = self.manual.filter(|muted| *muted);
    }

    pub fn add(&mut self, id: u32, source: Source, now: Time) {
        self.tick(now);
        let entry = Entry {
            source,
            report: None,
            settled_at: now + SETTLING,
            order: None,
            confirmed: false,
            repeat_at: None,
            repeated_at: None,
            repetitions: 0,
            before: None,
        };
        self.sources.insert(id, entry);
        self.update();
    }

    pub fn remove(&mut self, id: u32, now: Time) {
        self.tick(now);
        self.orders.remove(&id);
        let removed = self.sources.remove(&id);
        // It may come back under the same name, and must not be open then.
        if removed.is_some_and(|entry| self.default == Some(entry.source.name)) {
            self.end_opening();
        }
        self.update();
    }

    /// The name of the source that programs use unless told otherwise.
    pub fn set_default(&mut self, name: Option<String>, now: Time) {
        self.tick(now);
        if self.default != name {
            self.end_opening();
            for entry in self.sources.values_mut() {
                if name.as_ref() == Some(&entry.source.name) {
                    entry.settled_at = now + SETTLING;
                }
            }
            self.default = name;
        }
        self.update();
    }

    pub fn report(&mut self, id: u32, state: Option<State>, now: Time) {
        self.tick(now);
        let free = !self.stopping && !self.holds_mute();
        let Some(entry) = self.sources.get_mut(&id) else {
            return;
        };
        let default = self.default.as_deref() == Some(&entry.source.name);
        let previous = entry.report.replace(state).flatten();
        let new_route = previous.is_some_and(|p| Some(p.route) != state.map(|s| s.route));
        if new_route {
            entry.settled_at = now + SETTLING;
            entry.confirmed = false;
        }
        match (entry.order, state) {
            (Some(order), Some(state)) if state.muted == order && state.complete => {
                entry.confirmed = true;
                entry.repeat_at = None;
            }
            (Some(order), Some(state)) => {
                let wish = default && free && entry.takes_wishes(now);
                if state.muted == order || (wish && state.closed) {
                    entry.insist(now, LAG);
                } else if wish {
                    self.set(state.muted);
                } else {
                    entry.insist(now, Duration::ZERO);
                }
            }
            // Nothing to compare, so there is nothing to insist on.
            (_, None) => entry.repeat_at = None,
            (None, Some(_)) => {}
        }
        self.update();
    }

    /// The connection to the sound server is lost, and with it every source.
    pub fn disconnect(&mut self) {
        self.sources.clear();
        self.orders.clear();
        self.default = None;
        self.end_opening();
    }

    /// Mute for good.
    pub fn stop(&mut self, now: Time) {
        self.stopping = true;
        self.tick(now);
    }

    /// The next moment at which something happens without an event.
    pub fn deadline(&self) -> Option<Time> {
        let limits = self.held.iter().filter_map(|(button, held)| {
            let counts = self.actions[*button] == Action::Talk && !held.expired;
            self.hold_limit
                .filter(|_| counts)
                .map(|limit| held.since + limit)
        });
        let repetitions = self.sources.values().filter_map(|entry| entry.repeat_at);
        self.closes_at
            .into_iter()
            .chain(limits)
            .chain(repetitions)
            .min()
    }

    /// Do what was due by now.
    pub fn tick(&mut self, now: Time) {
        self.closes_at = self.closes_at.filter(|end| *end > now);
        if let Some(limit) = self.hold_limit {
            for held in self.held.values_mut() {
                held.expired |= held.since + limit <= now;
            }
        }
        let mut closed = false;
        for (id, entry) in &mut self.sources {
            if entry.repeat_at.is_some_and(|due| due <= now)
                && let Some(order) = entry.order
            {
                entry.repeat_at = None;
                let default = self.default.as_deref() == Some(&entry.source.name);
                let state = entry.report.flatten();
                // Whatever is not clear, this one has been muted by someone.
                if !order
                    && default
                    && entry.takes_wishes(now)
                    && state.is_some_and(|state| state.closed)
                {
                    closed = true;
                    continue;
                }
                entry.repeated_at = Some(now);
                entry.repetitions += 1;
                entry.confirmed = false;
                self.orders.insert(*id, order);
                if entry.repetitions == PATIENCE {
                    let wanted = if order { "muted" } else { "open" };
                    let name = &entry.source.description;
                    self.complaints
                        .push(format!("{name} does not stay {wanted}"));
                }
            }
        }
        if closed {
            self.set(true);
        }
        self.update();
    }

    /// Order every controlled source to be as it must be now.
    fn update(&mut self) {
        // Muted without talking is the normal state, whatever led to it.
        if self.manual == Some(true) && !self.talking() {
            self.manual = None;
        }
        let muted = self.muted();
        for (id, entry) in &mut self.sources {
            let default = self.default.as_deref() == Some(&entry.source.name);
            let state = entry.report.flatten();
            // A virtual source is read first, to give it back as it was.
            let known = entry.order.is_some() || state.is_some();
            let order = (entry.source.hardware || (default && known)).then_some(muted);
            if order == entry.order {
                continue;
            }
            if entry.order.is_none() && !entry.source.hardware {
                entry.before = state.map(|state| state.muted);
            }
            entry.order = order;
            entry.confirmed = false;
            entry.repeat_at = None;
            entry.repetitions = 0;
            if let Some(muted) = order {
                self.orders.insert(*id, muted);
            } else if let Some(muted) = entry.before.take() {
                self.orders.insert(*id, muted);
                // What is known is out of date until this has been answered.
                entry.report = None;
            }
        }
    }

    /// Orders since the last call. Only the latest one for a source counts.
    pub fn take_orders(&mut self) -> BTreeMap<u32, bool> {
        mem::take(&mut self.orders)
    }

    pub fn has_orders(&self) -> bool {
        !self.orders.is_empty()
    }

    /// Messages for the log since the last call.
    pub fn take_complaints(&mut self) -> Vec<String> {
        mem::take(&mut self.complaints)
    }

    pub fn controls(&self, id: u32) -> bool {
        let entry = self.sources.get(&id);
        entry.is_some_and(|entry| entry.order.is_some())
    }

    fn relevant(&self) -> impl Iterator<Item = (u32, &Entry, bool)> {
        let default = self.default.as_deref();
        let entries = self.sources.iter();
        entries
            .map(move |(id, entry)| (*id, entry, default == Some(&entry.source.name)))
            .filter(|(_, entry, default)| entry.source.hardware || *default)
    }

    /// Whether every controlled source is known to be as it must be, except
    /// for those that do not tell.
    pub fn settled(&self) -> bool {
        self.relevant().all(|(_, entry, _)| match entry.report {
            Some(Some(_)) => entry.confirmed && entry.repeat_at.is_none(),
            Some(None) => true,
            None => false,
        })
    }

    /// `silent` tells of a source whether it is known to let nothing through,
    /// whatever else is not known about it.
    pub fn microphones(&self, silent: impl Fn(u32) -> bool) -> Vec<Microphone> {
        let describe = |(id, entry, default): (u32, &Entry, bool)| {
            let muted =
                |state: State| state.muted && (state.complete || entry.repetitions < PATIENCE);
            let reported = entry.report.flatten().map(muted);
            Microphone {
                name: entry.source.name.clone(),
                description: entry.source.description.clone(),
                default,
                muted: silent(id).then_some(true).or(reported),
            }
        };
        self.relevant().map(describe).collect()
    }
}

impl Entry {
    /// Whether another state than the one that it must have is a wish.
    fn takes_wishes(&self, now: Time) -> bool {
        self.confirmed && now >= self.settled_at
    }

    /// Plan to repeat the order, but at a decreasing rate.
    fn insist(&mut self, now: Time, at_least: Duration) {
        if self.repeated_at.is_none_or(|last| now >= last + CALM) {
            self.repetitions = 0;
        }
        let pause = match self.repetitions {
            0 => Duration::ZERO,
            n => (FIRST_PAUSE * 2u32.pow(n.min(10) - 1)).min(LONGEST_PAUSE),
        };
        let due = now + pause.max(at_least);
        self.repeat_at = Some(self.repeat_at.map_or(due, |planned| planned.min(due)));
    }
}
