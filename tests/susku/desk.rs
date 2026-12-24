//! An engine with simple microphones that do at once what they are told.

use std::collections::BTreeMap;
use std::time::Duration;

use susku::config::Config;
use susku::engine::{Engine, Source, State, Time};

pub const MS: Duration = Duration::from_millis(1);
pub const SECOND: Duration = Duration::from_secs(1);

pub const CARD: u32 = 10;
pub const HEADSET: u32 = 20;
pub const FILTER: u32 = 30;

pub struct Desk {
    pub engine: Engine,
    pub now: Time,
    pub states: BTreeMap<u32, State>,
    /// Every order so far, with its time.
    pub log: Vec<(Time, u32, bool)>,
    /// These ignore their orders.
    pub deaf: Vec<u32>,
}

/// Buttons with these actions, numbered from zero.
pub fn config(actions: &[&str]) -> Config {
    let button = |(n, action): (usize, &&str)| {
        format!("[[buttons]]\ndevice = \"/dev/input/event{n}\"\nkey = 1\naction = \"{action}\"\n")
    };
    Config::parse(&actions.iter().enumerate().map(button).collect::<String>()).unwrap()
}

pub fn state(muted: bool) -> State {
    State {
        muted,
        complete: true,
        closed: false,
        route: None,
    }
}

pub fn source(id: u32) -> Source {
    let (name, hardware) = match id {
        CARD => ("card", true),
        HEADSET => ("headset", true),
        FILTER => ("filter", false),
        _ => ("other", false),
    };
    Source {
        name: name.into(),
        description: format!("The {name}"),
        hardware,
    }
}

impl Desk {
    /// The card is the default source and open, as after a fresh installation.
    pub fn new(config: &Config) -> Self {
        let mut desk = Self::empty(config);
        desk.engine.set_default(Some("card".into()), desk.now);
        desk.plug(CARD, false);
        desk
    }

    pub fn empty(config: &Config) -> Self {
        Self {
            engine: Engine::new(config),
            now: 1000 * SECOND,
            states: BTreeMap::new(),
            log: Vec::new(),
            deaf: Vec::new(),
        }
    }

    /// With one talk button, and with the time for settling already over.
    pub fn settled(actions: &[&str]) -> Self {
        let mut desk = Self::new(&config(actions));
        desk.wait(3 * SECOND);
        desk.log.clear();
        desk
    }

    pub fn plug(&mut self, id: u32, muted: bool) {
        self.states.insert(id, state(muted));
        self.engine.add(id, source(id), self.now);
        self.carry_out();
        self.tell(id);
    }

    pub fn unplug(&mut self, id: u32) {
        self.states.remove(&id);
        self.engine.remove(id, self.now);
        self.carry_out();
    }

    /// Someone else changes a microphone.
    pub fn outside(&mut self, id: u32, muted: bool) {
        self.states.get_mut(&id).unwrap().muted = muted;
        self.tell(id);
    }

    pub fn tell(&mut self, id: u32) {
        self.engine.report(id, Some(self.states[&id]), self.now);
        self.carry_out();
    }

    fn carry_out(&mut self) {
        loop {
            let orders = self.engine.take_orders();
            if orders.is_empty() {
                return;
            }
            for (id, muted) in orders {
                self.log.push((self.now, id, muted));
                let state = self
                    .states
                    .get_mut(&id)
                    .expect("an order for a missing source");
                if !self.deaf.contains(&id) {
                    state.muted = muted;
                }
                self.engine.report(id, Some(*state), self.now);
            }
        }
    }

    pub fn wait(&mut self, time: Duration) {
        let end = self.now + time;
        let mut at_once = 0;
        while let Some(due) = self.engine.deadline().filter(|due| *due <= end) {
            at_once = if due > self.now { 0 } else { at_once + 1 };
            assert!(at_once < 1000, "time stands still");
            self.now = self.now.max(due);
            self.engine.tick(self.now);
            self.carry_out();
        }
        self.now = end;
        self.engine.tick(end);
        self.carry_out();
    }

    pub fn press(&mut self, button: usize) {
        self.engine.press(button, self.now);
        self.carry_out();
    }

    pub fn release(&mut self, button: usize) {
        self.engine.release(button, self.now);
        self.carry_out();
    }

    pub fn act(&mut self, action: impl FnOnce(&mut Engine, Time)) {
        action(&mut self.engine, self.now);
        self.carry_out();
    }

    pub fn default(&mut self, name: &str) {
        self.engine.set_default(Some(name.into()), self.now);
        self.carry_out();
    }

    pub fn muted(&self, id: u32) -> bool {
        self.states[&id].muted
    }

    /// The orders since the last call, without their times.
    pub fn orders(&mut self) -> Vec<(u32, bool)> {
        self.log
            .drain(..)
            .map(|(_, id, muted)| (id, muted))
            .collect()
    }
}
