//! Random events in a world where orders take time or get lost, the session
//! manager hangs, and others change microphones too. What must be true does not
//! depend on any of that.

use std::collections::BTreeMap;
use std::mem;
use std::time::Duration;

use susku::config::{Action, Config};
use susku::engine::{Command, Engine, Source, Time};
use susku::mixer::{Event, Mixer, Route};

use crate::desk::{MS, SECOND, config};
use crate::server::{Fake, Node, Random};

struct World {
    seed: u64,
    random: Random,
    config: Config,
    engine: Engine,
    mixer: Mixer<Fake>,
    now: Time,
    held: BTreeMap<usize, Time>,
    /// How the last deciding event left things: None if the buttons decide.
    decided: Option<bool>,
    /// The default source as far as Susku has been told.
    heard: Option<String>,
    /// The end of the release delay.
    delayed_until: Time,
    /// The state of virtual sources that is not for Susku to change for good.
    /// They are missing here if someone else changed them at the same time.
    own: BTreeMap<u32, bool>,
    /// The last time that something else than a button or command happened.
    trouble: Time,
    /// What is expected, and since when.
    muted: (bool, Time),
    /// Since when a node has let sound through, or not.
    open_since: BTreeMap<u32, Time>,
    closed_since: BTreeMap<u32, Time>,
    /// The default source or its route are not new any more after this.
    settled_at: Time,
    index: i32,
}

#[derive(Clone, Copy)]
enum Kind {
    /// With this many microphones.
    Card(i32),
    /// The session manager runs its microphones, because it divides the
    /// channels of the card between them.
    Split(i32),
    /// One that shows all its channels, and has no inputs to choose from.
    Raw,
    Headset,
    /// Of another program, or of PipeWire itself.
    Virtual {
        remote: bool,
    },
}

const THINGS: [(&str, Kind); 7] = [
    ("alsa_card", Kind::Card(1)),
    ("alsa_webcam", Kind::Card(2)),
    ("alsa_interface", Kind::Split(2)),
    ("alsa_pro", Kind::Raw),
    ("bluez_input.1", Kind::Headset),
    ("filter", Kind::Virtual { remote: true }),
    ("null", Kind::Virtual { remote: false }),
];

impl World {
    fn new(seed: u64) -> Self {
        let mut random = Random(seed);
        let mut config = config(&["talk", "talk", "mute", "toggle"]);
        config.release_delay_ms = [0, 0, 150][random.below(3) as usize];
        config.hold_limit_seconds = [0, 0, 2][random.below(3) as usize];
        let now = Duration::from_secs(10 + random.below(1000));
        let mut server = Fake::default();
        (server.now, server.random) = (now, Random(!seed));
        server.connect();
        let mut world = Self {
            seed,
            random,
            engine: Engine::new(&config),
            config,
            mixer: Mixer::new(server, now),
            now,
            held: BTreeMap::new(),
            decided: None,
            heard: None,
            delayed_until: Duration::ZERO,
            own: BTreeMap::new(),
            trouble: now,
            muted: (true, now),
            open_since: BTreeMap::new(),
            closed_since: BTreeMap::new(),
            settled_at: now,
            index: 0,
        };
        world.server().add_defaults();
        world.plug(0);
        world.choose_default();
        world.flush();
        world
    }

    fn server(&mut self) -> &mut Fake {
        self.mixer.server.now = self.now;
        &mut self.mixer.server
    }

    fn note(&mut self, what: String) {
        self.server().note(what);
    }

    fn fail(&self, message: &str) -> ! {
        let history = &self.mixer.server.history;
        let start = history
            .len()
            .saturating_sub(number("SUSKU_LINES", 60) as usize);
        let world = (self.now, self.muted, &self.held, self.decided, self.trouble);
        let engine = format!(
            "{world:?}\n{:?}\n{:?}",
            self.engine, self.mixer.server.nodes
        );
        panic!(
            "seed {}: {message}\n{engine}\n{}",
            self.seed,
            history[start..].join("\n")
        );
    }

    // Things come and go.

    fn plug(&mut self, thing: usize) {
        let (name, kind) = THINGS[thing];
        if self
            .mixer
            .server
            .nodes
            .values()
            .any(|node| node.source.name.starts_with(name))
        {
            return;
        }
        self.trouble = self.now;
        let virtual_ = matches!(kind, Kind::Virtual { .. });
        let card = (!virtual_).then(|| self.server().add_card());
        let (ports, route) = match kind {
            Kind::Card(ports) | Kind::Split(ports) => (ports, true),
            _ => (1, false),
        };
        for port in 0..ports {
            let name = if port > 0 {
                format!("{name}.{port}")
            } else {
                name.into()
            };
            let muted = self.random.chance(50);
            let source = Source {
                name: name.clone(),
                description: name,
                hardware: card.is_some(),
            };
            let node = Node {
                source,
                card,
                port: (route || matches!(kind, Kind::Headset)).then_some(port),
                loopback: matches!(kind, Kind::Headset),
                remote: !matches!(
                    kind,
                    Kind::Card(_) | Kind::Raw | Kind::Virtual { remote: false }
                ),
                muted,
                soft: route && muted,
                uses_soft: route,
                crude: false,
            };
            self.note(format!("plug {node:?}"));
            let id = self.server().add_node(node);
            if card.is_none() {
                self.own.insert(id, muted);
            }
            if let Some(card) = card.filter(|_| route) {
                let route = self.route(port);
                if self.random.chance(50) {
                    self.server().use_route(card, route);
                } else {
                    self.server().add_route_later(card, route);
                }
            }
        }
    }

    /// With the mute state that was stored for it.
    fn route(&mut self, port: i32) -> Route {
        self.index += 1;
        Route {
            index: self.index,
            port,
            muted: self.random.chance(50),
        }
    }

    fn unplug(&mut self, id: u32) {
        self.trouble = self.now;
        self.note(format!("unplug {id}"));
        let node = self.mixer.server.nodes[&id].clone();
        if self.is_default(&node) {
            self.end_opening();
        }
        let card = node.card;
        self.server().remove(id);
        let others = self
            .mixer
            .server
            .nodes
            .values()
            .any(|node| node.card == card);
        if let Some(card) = card.filter(|_| !others) {
            self.server().remove(card);
        }
    }

    /// The session manager picks a default source, sometimes the same again.
    fn choose_default(&mut self) {
        let nodes = self.mixer.server.nodes.values();
        let mut names: Vec<_> = nodes.map(|node| node.source.name.clone()).collect();
        names.push(String::new());
        let pick = self.random.below(names.len() as u64) as usize;
        let default = Some(names.swap_remove(pick)).filter(|name| !name.is_empty());
        self.note(format!("default {default:?}"));
        self.settled_at = self.now + 2 * SECOND;
        if !self.is_quiet() {
            // Nobody knows which of its states Susku is going to see.
            let nodes = self.mixer.server.nodes.iter();
            let new = nodes.filter(|(_, node)| Some(&node.source.name) == default.as_ref());
            let new: Vec<_> = new.map(|(id, _)| *id).collect();
            self.own.retain(|id, _| !new.contains(id));
        }
        self.server().set_default(default);
    }

    fn restart_manager(&mut self) {
        self.note("the session manager restarts".into());
        self.trouble = self.now;
        self.settled_at = self.now + 2 * SECOND;
        let nodes = self.mixer.server.nodes.iter();
        let hardware: Vec<_> = nodes
            .filter(|(_, n)| n.card.is_some())
            .map(|(id, _)| *id)
            .collect();
        hardware.into_iter().for_each(|id| self.unplug(id));
        let defaults = self.mixer.server.defaults.unwrap();
        self.server().remove(defaults);
        self.own.clear();
        self.server().add_defaults();
        self.server().permit();
        self.plug(0);
    }

    fn reconnect(&mut self, why: &str) {
        self.note(format!("a new connection, because {why}"));
        self.end_opening();
        self.settled_at = self.now + 2 * SECOND;
        // It is not remembered what a virtual source was like before.
        self.own.clear();
        let mut server = mem::take(&mut self.mixer.server);
        server.connect();
        self.engine.disconnect();
        self.heard = None;
        self.mixer = Mixer::new(server, self.now);
    }

    /// A manual opening was meant for the default source of that time.
    fn hear(&mut self, event: &Event) {
        let heard = match event {
            Event::Default(name) => name.clone(),
            Event::Gone(id) if !self.mixer.server.nodes.contains_key(id) => {
                if self.mixer.server.was_defaults(*id) {
                    None
                } else {
                    self.heard.clone()
                }
            }
            _ => return,
        };
        if self.heard != heard {
            self.end_opening();
            self.heard = heard;
            self.settled_at = self.now + 2 * SECOND;
        }
    }

    // Time passes.

    fn flush(&mut self) {
        self.server();
        self.mixer.flush(&mut self.engine, self.now);
        self.engine.take_complaints();
        if self.muted.0 != self.expected() {
            self.muted = (self.expected(), self.now);
        }
    }

    fn run(&mut self, time: Duration) {
        let end = self.now + time;
        let mut at_once = 0;
        loop {
            let stuck = self.mixer.deadline(&self.engine);
            let deadlines = self.engine.deadline().into_iter().chain(stuck);
            let next = deadlines.chain(self.mixer.server.next()).min();
            let Some(next) = next.filter(|next| *next <= end) else {
                break;
            };
            at_once = if next > self.now { 0 } else { at_once + 1 };
            if at_once > 1000 {
                self.fail("time stands still");
            }
            self.now = self.now.max(next);
            self.step();
            if stuck.is_some_and(|stuck| stuck <= self.now) {
                self.reconnect("an answer is overdue");
                self.flush();
            }
        }
        self.now = end;
        self.step();
    }

    fn step(&mut self) {
        self.engine.tick(self.now);
        self.flush();
        for event in self.server().advance() {
            self.note(format!("{event:?}"));
            self.hear(&event);
            self.mixer.handle(event, &mut self.engine, self.now);
        }
        self.flush();
        // A virtual source is given back only once, whether it works or not.
        for id in mem::take(&mut self.mixer.server.lost) {
            self.own.remove(&id);
        }
        if let Some(failure) = self.mixer.server.failure.take() {
            self.fail(&failure);
        }
        let muted = self.engine.muted();
        if muted && !self.muted.0 && self.doubts() {
            // Something old that says muted can look like a wish. That is safe.
            self.note("it is muted because of an old answer".into());
            self.decide(Some(true));
            self.muted = (true, self.now);
        }
        if muted != self.muted.0 && self.now > self.muted.1 + self.reaction() {
            self.fail(&format!("nobody wants muted={muted}"));
        }
        self.check_safety();
        self.check_opening();
    }

    fn is_quiet(&self) -> bool {
        self.mixer.is_idle() && self.engine.settled() && self.mixer.server.is_quiet()
    }

    /// Whether PipeWire has told something old a moment ago.
    fn doubts(&self) -> bool {
        self.now < self.mixer.server.outdated_at + 130 * MS
    }

    /// It takes a moment to hear of a change in the desktop, and another one to
    /// believe it if PipeWire tells two different things.
    fn reaction(&self) -> Duration {
        if self.doubts() { 130 * MS } else { 20 * MS }
    }

    // The rules in short, written down a second time.

    fn is_default(&self, node: &Node) -> bool {
        self.mixer.server.default.as_ref() == Some(&node.source.name)
    }

    /// Nobody can change it at the moment.
    fn hangs(&self, node: &Node) -> bool {
        node.is_of_program() && self.now < self.mixer.server.program.hangs_until
    }

    fn talking(&self) -> bool {
        let limit = self.config.hold_limit();
        self.held.iter().any(|(button, since)| {
            self.config.buttons[*button].action == Action::Talk
                && limit.is_none_or(|limit| self.now < *since + limit)
        })
    }

    fn holds_mute(&self) -> bool {
        self.held
            .keys()
            .any(|button| self.config.buttons[*button].action == Action::Mute)
    }

    fn expected(&self) -> bool {
        let open = self.talking() || self.now < self.delayed_until;
        self.holds_mute() || self.decided.unwrap_or(!open)
    }

    fn decide(&mut self, muted: Option<bool>) {
        self.decided = muted;
        self.delayed_until = Duration::ZERO;
    }

    fn end_opening(&mut self) {
        self.decided = self.decided.filter(|muted| *muted);
    }

    // Events.

    fn event(&mut self) {
        let hangs = self.now < self.mixer.server.manager.hangs_until;
        match self.random.below(28) {
            0..=6 => {
                let button = self.random.below(4) as usize;
                if self.held.contains_key(&button) {
                    self.release(button);
                } else {
                    self.press(button);
                }
            }
            7 => {
                if let Some((button, _)) = self.held.pop_first() {
                    self.note(format!("lose {button}"));
                    if button < 2 {
                        self.decide(None);
                    }
                    self.engine.lose(button, self.now);
                }
            }
            8 | 9 => self.command(),
            10 | 11 if !hangs => {
                let thing = self.random.below(THINGS.len() as u64) as usize;
                self.plug(thing);
            }
            12 if !hangs => {
                let ids: Vec<_> = self.mixer.server.nodes.keys().copied().collect();
                if let Some(id) = self.random.pick(&ids).filter(|_| ids.len() > 1) {
                    self.unplug(id);
                }
            }
            13 | 14 if !hangs => self.choose_default(),
            15 => {
                self.trouble = self.now + self.random.micros(1_500_000);
                self.mixer.server.faulty_until = self.trouble;
                self.note(format!("orders have no effect until {:?}", self.trouble));
            }
            16 => {
                let until = self.now + self.random.micros(3_000_000);
                self.mixer.server.manager.hangs_until = until;
                self.note(format!("the session manager hangs until {until:?}"));
            }
            23 | 24 => {
                let until = self.now + self.random.micros(20_000_000);
                self.mixer.server.program.hangs_until = until;
                self.note(format!("the program hangs until {until:?}"));
            }
            17 if !hangs => self.restart_manager(),
            18 => {
                self.reconnect("it was lost");
                self.trouble = self.now;
            }
            19 if !hangs => self.change_route(),
            20 if !hangs => self.tamper(),
            21 | 22 if !hangs => self.wish(),
            _ if !hangs => self.meddle(),
            _ => {}
        }
        self.flush();
        // Nobody knows which one of two events at the same time comes first.
        self.run(MS);
    }

    fn press(&mut self, button: usize) {
        self.note(format!("press {button}"));
        let (before, blocked) = (self.expected(), self.holds_mute());
        self.held.insert(button, self.now);
        match button {
            0 | 1 => self.decide(None),
            3 if !blocked => self.decide(Some(!before)),
            _ => {}
        }
        self.engine.press(button, self.now);
    }

    fn release(&mut self, button: usize) {
        self.note(format!("release {button}"));
        let before = self.expected();
        self.held.remove(&button);
        if button < 2 {
            self.decide(None);
            if !before && !self.talking() {
                self.delayed_until = self.now + self.config.release_delay();
            }
        }
        self.engine.release(button, self.now);
    }

    fn command(&mut self) {
        let commands = [Command::Mute, Command::Unmute, Command::Toggle];
        let command = self.random.pick(&commands).unwrap();
        let muted = match command {
            Command::Mute => true,
            Command::Unmute => false,
            Command::Toggle => !self.expected(),
        };
        if muted || !self.holds_mute() {
            self.decide(Some(muted));
        }
        self.note(format!("{command:?}"));
        self.engine.command(command, self.now);
    }

    /// A plug goes into a card, or a program starts or stops to use a headset.
    fn change_route(&mut self) {
        let ids: Vec<_> = self.mixer.server.cards.keys().copied().collect();
        let Some(card) = self.random.pick(&ids) else {
            return;
        };
        let nodes = self.mixer.server.nodes.values();
        let headset = nodes
            .clone()
            .any(|node| node.card == Some(card) && node.loopback);
        let routes = self.mixer.server.cards[&card].routes.clone();
        self.trouble = self.now;
        self.settled_at = self.now + 2 * SECOND;
        if let Some(old) = routes.first().filter(|_| !headset) {
            let route = self.route(old.port);
            self.note(format!("card {card} uses {route:?}"));
            self.server().use_route(card, route);
        } else if headset && routes.is_empty() {
            let route = self.route(0);
            self.note(format!("headset {card} records, {route:?}"));
            self.server().use_route(card, route);
        } else if headset {
            self.note(format!("headset {card} stops recording"));
            self.server().end_route(card);
        }
    }

    /// Something crude changes only one of the controls.
    fn tamper(&mut self) {
        let nodes = self.mixer.server.nodes.iter();
        let ids = nodes.filter(|(_, node)| node.card.is_some() && !self.is_default(node));
        let ids: Vec<_> = ids.map(|(id, _)| *id).collect();
        if let Some(id) = self.random.pick(&ids) {
            self.trouble = self.now;
            let muted = !self.mixer.server.nodes[&id].muted;
            self.note(format!("only the node {id} is changed to muted={muted}"));
            self.server().set_node(id, muted, false);
            self.server().nodes.get_mut(&id).unwrap().crude = true;
        }
    }

    /// Another program changes a microphone, the way that desktops do.
    fn change(&mut self, id: u32, muted: bool) {
        self.note(format!("outside: {id} muted={muted}"));
        let node = &self.mixer.server.nodes[&id];
        let routes = node.card.map(|card| &self.mixer.server.cards[&card].routes);
        let used = |route: &&Route| Some(route.port) == node.port;
        let route = routes.into_iter().flatten().find(used).copied();
        if let Some((route, card)) = route.zip(node.card) {
            self.server().mute_active_route(card, route.port, muted);
        } else {
            self.server().set_node(id, muted, false);
        }
    }

    /// Of all but the default source, whose change would be a wish.
    fn meddle(&mut self) {
        let nodes = self.mixer.server.nodes.iter();
        let ids: Vec<_> = nodes
            .filter(|(_, n)| !self.is_default(n) && !self.hangs(n))
            .map(|(id, _)| *id)
            .collect();
        if let Some(id) = self.random.pick(&ids) {
            self.trouble = self.now;
            let muted = self.random.chance(30);
            if !self.mixer.server.nodes[&id].source.hardware {
                self.own.remove(&id);
                if self.is_quiet() {
                    self.own.insert(id, muted);
                }
            }
            self.change(id, muted);
        }
    }

    /// The user changes the default microphone in the desktop.
    fn wish(&mut self) {
        let nodes = self.mixer.server.nodes.iter();
        let Some(id) = nodes
            .clone()
            .find(|(_, node)| self.is_default(node) && !self.hangs(node))
            .map(|(id, _)| *id)
        else {
            return;
        };
        // An input may have taken its time, or someone who had to tell of it.
        let server = &self.mixer.server;
        let told = server.cards.values().map(|card| card.told).max();
        let told = told.unwrap_or_default().max(server.hung_until());
        let settled_at = self.settled_at.max(told + 2 * SECOND + 10 * MS);
        let new = self.now < settled_at.max(self.trouble + 3 * SECOND);
        if new || !self.is_quiet() || self.holds_mute() || self.doubts() {
            return;
        }
        let node = &self.mixer.server.nodes[&id];
        let card = node
            .card
            .and_then(|card| self.mixer.server.cards.get(&card));
        if card.is_some_and(|card| !card.is_known()) {
            return;
        }
        let muted = !self.expected();
        let follows = !node.loopback;
        self.change(id, muted);
        self.decide(Some(muted));
        if !(muted && follows) {
            // If PipeWire does not tell of an opening, it gets lost. That is
            // safe, and so is a microphone that is muted by its card alone.
            self.server().nobody_ends();
        }
        // An event at the very same time could come first.
        self.run(5 * MS);
        self.run(self.reaction());
    }

    // What must be true.

    /// Whatever hangs, a microphone of a card does not stay open for long. If
    /// the session manager itself runs it and hangs, nobody can do anything.
    fn check_safety(&mut self) {
        let nodes = &self.mixer.server.nodes;
        self.open_since
            .retain(|id, _| nodes.get(id).is_some_and(|node| !node.is_silent()));
        for (id, node) in nodes {
            if !node.is_silent() {
                self.open_since.entry(*id).or_insert(self.now);
            }
        }
        let (true, since) = self.muted else { return };
        let since = since.max(self.trouble + 8 * SECOND);
        for (id, open_since) in &self.open_since {
            let node = &self.mixer.server.nodes[id];
            let hangs = node.remote && self.mixer.server.manager.hangs_until + SECOND > self.now;
            let ours = node.source.hardware && !hangs;
            // The time to notice what a card has done to its node, and the time
            // to give up on an answer.
            if ours && self.now > since.max(*open_since) + 610 * MS {
                self.fail(&format!("{} is still open", node.source.name));
            }
        }
    }

    /// A program that hangs keeps nobody from talking, unless its source is the
    /// one to talk to.
    fn check_opening(&mut self) {
        let server = &self.mixer.server;
        let nodes = server.nodes.iter();
        let closed = nodes.filter(|(_, node)| node.is_silent());
        let closed = closed.map(|(id, _)| {
            let since = self.closed_since.get(id).copied();
            (*id, since.unwrap_or(self.now))
        });
        self.closed_since = closed.collect();
        let mut used = server.nodes.values().filter(|node| node.is_of_program());
        let (false, since) = self.muted else { return };
        if used.any(|node| self.is_default(node)) {
            return;
        }
        let default_since = self.settled_at.saturating_sub(2 * SECOND);
        let trouble = self.trouble.max(server.manager.hangs_until) + 8 * SECOND;
        let since = since.max(default_since).max(trouble);
        for (id, closed_since) in &self.closed_since {
            let node = &server.nodes[id];
            if node.source.hardware && self.now > since.max(*closed_since) + 610 * MS {
                self.fail(&format!("{} does not open", node.source.name));
            }
        }
    }

    fn check(&self, when: &str) {
        let expected = self.expected();
        let server = &self.mixer.server;
        for (id, node) in &server.nodes {
            let card = node.card.map(|card| &server.cards[&card]);
            let mut routes = card.into_iter().flat_map(|card| &card.routes);
            let route = routes.find(|route| Some(route.port) == node.port);
            // PipeWire can be wrong about the card, but not about the node.
            let told = card.and_then(|card| card.answer(node.port?));
            let route = route.filter(|route| told.is_some_and(|told| told.index == route.index));
            let card_is = |wanted: bool| {
                let agrees = |route: &Route| route.muted == wanted;
                route.is_none_or(agrees) || told.is_some_and(|told| agrees(&told))
            };
            let both = route.is_some() && !node.loopback;
            let controlled = node.source.hardware || self.is_default(node);
            let wanted = if controlled {
                Some(expected)
            } else {
                self.own.get(id).copied()
            };
            let right = wanted.is_none_or(|wanted| {
                // Which volume is in use matters as soon as something is heard.
                let volume = wanted || node.uses_soft || node.crude;
                let soft = !both || (node.soft == wanted && volume);
                node.muted == wanted && soft && card_is(wanted)
            });
            if !right {
                self.fail(&format!(
                    "{when}: {node:?} {route:?}, but muted={wanted:?} is right"
                ));
            }
            if !both && node.uses_soft && node.port.is_none() {
                self.fail(&format!("{when}: the volume of {node:?} has no effect"));
            }
        }
        if self.engine.muted() != expected || !self.is_quiet() {
            self.fail(&format!("{when}: it should be quiet with muted={expected}"));
        }
        let shown = self.engine.microphones(|id| self.mixer.is_silent(id));
        let nodes = server.nodes.values();
        let controlled = nodes.filter(|node| node.source.hardware || self.is_default(node));
        if shown.len() != controlled.count() || shown.iter().any(|m| m.muted != Some(expected)) {
            self.fail(&format!("{when}: it shows {shown:?}"));
        }
    }
}

fn play(seed: u64) {
    let mut world = World::new(seed);
    for round in 0..12 {
        for _ in 0..1 + world.random.below(12) {
            world.event();
            let pause = match world.random.below(4) {
                0 => Duration::ZERO,
                1 => world.random.micros(4_000),
                2 => world.random.micros(120_000),
                _ => world.random.micros(3_000_000),
            };
            world.run(pause);
            // Without any trouble, a few milliseconds are enough.
            let hangs = world.mixer.server.hung_until() + SECOND > world.now;
            let changed = world.now < world.muted.1 + 20 * MS;
            if world.now > world.trouble + 8 * SECOND && !hangs && !changed && pause > 20 * MS {
                world.check("soon");
            }
        }
        // Nothing gets lost for good, so before long everything is right.
        let server = &world.mixer.server;
        let calm = server.faulty_until.max(server.hung_until()).max(world.now);
        world.server().take_orders();
        world.run(calm - world.now + 4 * SECOND);
        world.check(&format!("round {round}"));
        if world.server().take_orders() > 100 {
            world.fail("too many orders");
        }
        // And then there is nothing left to do, apart from the hold limit.
        world.run(60 * SECOND);
        world.check(&format!("round {round}, a minute later"));
        if world.server().take_orders() > 2 * world.mixer.server.nodes.len() as u32 {
            world.fail("orders without a reason");
        }
    }
    world.engine.stop(world.now);
    world.flush();
    world.held.clear();
    world.decide(Some(true));
    world.run(SECOND);
    world.check("stopped");
}

/// A setting for a thorough search.
fn number(variable: &str, usual: u64) -> u64 {
    std::env::var(variable).map_or(usual, |text| text.parse().unwrap())
}

fn play_many(first: u64) {
    (first..first + number("SUSKU_WORLDS", 1000)).for_each(play);
}

/// Repeat a world that has failed.
#[test]
#[ignore = "needs a seed"]
fn one_world() {
    play(number("SUSKU_WORLD", 0));
}

#[test]
fn random_worlds_1() {
    play_many(0);
}

#[test]
fn random_worlds_2() {
    play_many(1_000_000);
}

#[test]
fn random_worlds_3() {
    play_many(2_000_000);
}

#[test]
fn random_worlds_4() {
    play_many(3_000_000);
}
