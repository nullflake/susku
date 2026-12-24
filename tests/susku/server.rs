//! A sound server with cards, headsets and virtual sources, a session manager
//! that takes care of the cards, and a program with a source of its own. Both
//! can hang.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem;
use std::time::Duration;

use susku::engine::{Source, Time};
use susku::mixer::{Event, Route, Server};

/// A small generator, so that a failing run can be repeated from its seed.
#[derive(Default)]
pub struct Random(pub u64);

impl Random {
    pub fn below(&mut self, limit: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (z ^ (z >> 31)) % limit
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    pub fn micros(&mut self, limit: u64) -> Duration {
        Duration::from_micros(self.below(limit))
    }

    pub fn pick<T: Copy>(&mut self, choices: &[T]) -> Option<T> {
        (!choices.is_empty()).then(|| choices[self.below(choices.len() as u64) as usize])
    }
}

/// Something to record from, as it really is.
#[derive(Clone, Debug)]
pub struct Node {
    pub source: Source,
    pub card: Option<u32>,
    pub port: Option<i32>,
    /// Stands in for a headset, which has an input only while it is in use.
    pub loopback: bool,
    /// Another program has to carry out what it is told.
    pub remote: bool,
    pub muted: bool,
    pub soft: bool,
    /// Which one of these two has an effect. Nobody can ask for that.
    pub uses_soft: bool,
    /// Another program or a lost order is to blame for that.
    pub crude: bool,
}

impl Node {
    pub fn is_silent(&self) -> bool {
        if self.uses_soft {
            self.soft
        } else {
            self.muted
        }
    }

    /// The session manager runs what belongs to a card.
    pub fn is_of_program(&self) -> bool {
        self.remote && self.card.is_none()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Card {
    pub routes: Vec<Route>,
    /// When Susku learns of the latest change of the route itself.
    pub told: Time,
    /// What PipeWire has read of it last.
    read: Vec<Route>,
    /// PipeWire takes that for up to date and answers with it, without asking
    /// the session manager.
    cached: bool,
    /// Another program has asked for the routes, and ends at this moment,
    /// before the answer. Up to and including 1.6, PipeWire takes what it has
    /// read before for the answer then.
    abandoned: Option<Time>,
}

impl Card {
    fn uses(&self, route: Route) -> bool {
        has(&self.routes, route)
    }

    /// Whether PipeWire tells the truth to whoever asks now.
    pub fn is_known(&self) -> bool {
        !self.cached || self.read == self.routes
    }

    /// What PipeWire tells of a port to whoever asks now.
    pub fn answer(&self, port: i32) -> Option<Route> {
        let routes = if self.cached {
            &self.read
        } else {
            &self.routes
        };
        routes.iter().find(|route| route.port == port).copied()
    }
}

fn has(routes: &[Route], route: Route) -> bool {
    let mut routes = routes.iter();
    routes.any(|other| (other.index, other.port) == (route.index, route.port))
}

/// Requests about an object that has to answer itself.
#[derive(Clone, Copy, Debug)]
struct Pending {
    latest: i32,
    /// The first one of them was to read, and so was any of them.
    begins: bool,
    reads: bool,
}

#[derive(Clone, Copy, Debug)]
enum Request {
    Follow(u32),
    Read(u32),
    Node {
        id: u32,
        muted: bool,
        both: bool,
    },
    Route {
        card: u32,
        route: Route,
        muted: bool,
        sent: Time,
    },
    Sync,
}

/// What another program has to answer.
#[derive(Clone, Copy, Debug)]
enum Passed {
    Request(i32, Request),
    /// The same, over a connection that no longer exists.
    Rest(Request),
}

/// One that has to answer.
#[derive(Default)]
pub struct Program {
    /// It does nothing until this moment.
    pub hangs_until: Time,
    passed: VecDeque<(Time, Passed)>,
}

impl Program {
    fn next(&self) -> Option<Time> {
        let (time, _) = self.passed.front()?;
        Some(self.hangs_until.max(*time))
    }

    /// Nothing is due while it hangs.
    fn due(&self, now: Time) -> Time {
        if self.hangs_until > now {
            Time::ZERO
        } else {
            now
        }
    }
}

#[derive(Default)]
pub struct Fake {
    pub now: Time,
    pub random: Random,
    pub cards: BTreeMap<u32, Card>,
    pub nodes: BTreeMap<u32, Node>,
    pub defaults: Option<u32>,
    pub default: Option<String>,
    pub manager: Program,
    /// The one with the virtual sources that PipeWire does not run itself.
    pub program: Program,
    /// Some orders get lost or are undone until this moment.
    pub faulty_until: Time,
    /// The last time that PipeWire took something old for up to date.
    pub outdated_at: Time,
    pub orders: u32,
    pub history: Vec<String>,
    pub failure: Option<String>,
    /// Nodes that did not get an order.
    pub lost: BTreeSet<u32>,

    all_defaults: BTreeSet<u32>,
    followed: BTreeSet<u32>,
    requests: VecDeque<(Time, i32, Request)>,
    events: VecDeque<(Time, Event)>,
    /// The mute states of routes that are on their way to the nodes. They have
    /// been sent, even if the session manager hangs by now.
    states: VecDeque<(Time, (u32, bool))>,
    /// A card gets its inputs only after it has been announced.
    inputs: VecDeque<(Time, (u32, Route))>,
    /// When the session manager sets the permissions of the program.
    permission: Option<Time>,
    /// PipeWire reads no more requests until it has an answer, or until the
    /// permissions are set.
    busy: bool,
    pending: BTreeMap<u32, Pending>,
    next_id: u32,
    /// The number of the latest request.
    requested: i32,
}

impl Fake {
    pub fn note(&mut self, what: String) {
        self.history.push(format!("{:>12.6?} {what}", self.now));
    }

    fn tell(&mut self, event: Event) {
        let earliest = self.events.back().map_or(self.now, |(time, _)| *time);
        let time = earliest.max(self.now + self.random.micros(200));
        self.events.push_back((time, event));
    }

    fn tell_change(&mut self, id: u32) {
        let abandoned = self.random.chance(20);
        let time = self.now + self.random.micros(1000);
        if let Some(card) = self.cards.get_mut(&id) {
            card.cached = false;
            card.abandoned = card.abandoned.or(abandoned.then_some(time));
        }
        if self.followed.contains(&id) {
            self.tell(Event::Changed(id));
        }
    }

    /// Every program waits for its answer.
    pub fn nobody_ends(&mut self) {
        for card in self.cards.values_mut() {
            card.abandoned = None;
        }
    }

    /// Nobody waits for the answer about this card any more.
    fn abandon(&mut self, id: u32) {
        if let Some(card) = self.cards.get_mut(&id) {
            let was_cached = mem::replace(&mut card.cached, true);
            if !was_cached && !card.is_known() {
                self.outdated_at = self.now;
                let read = &card.read;
                let what = format!("PipeWire takes card {id} for {read:?}");
                self.note(what);
            }
        }
    }

    fn ask(&mut self, request: Request) -> i32 {
        let earliest = self.requests.back().map_or(self.now, |(time, ..)| *time);
        let time = earliest.max(self.now + self.random.micros(200));
        self.requested += 1;
        self.requests.push_back((time, self.requested, request));
        self.requested
    }

    fn pass(&mut self, id: u32, message: Passed) {
        let limit = if self.random.chance(10) { 5000 } else { 200 };
        let time = self.now + self.random.micros(limit);
        let hosted = self.nodes.get(&id).is_some_and(Node::is_of_program);
        let passed = if hosted {
            &mut self.program.passed
        } else {
            &mut self.manager.passed
        };
        let earliest = passed.back().map_or(self.now, |(time, _)| *time);
        passed.push_back((earliest.max(time), message));
    }

    /// The session manager gets to know the program. What it does then does not
    /// have to wait for anything else.
    pub fn permit(&mut self) {
        let limit = self.random.pick(&[200, 1000, 5000, 50_000]).unwrap();
        self.permission = Some(self.now + self.random.micros(limit));
    }

    /// Start a new connection. Everything is announced again.
    pub fn connect(&mut self) {
        // Only what has been passed on already is still going to happen.
        let passed = [&mut self.manager.passed, &mut self.program.passed];
        for (_, message) in passed.into_iter().flatten() {
            if let Passed::Request(_, request) = *message {
                *message = Passed::Rest(request);
            }
        }
        self.requests.clear();
        self.events.clear();
        self.followed.clear();
        for (id, pending) in mem::take(&mut self.pending) {
            if pending.reads {
                self.abandon(id);
            }
        }
        self.busy = false;
        self.permit();
        let cards = self.cards.keys().map(|id| Event::Card(*id));
        let nodes = self.nodes.iter().map(|(id, node)| announcement(*id, node));
        let defaults = self.defaults.map(Event::Defaults);
        let mut events: Vec<_> = cards.chain(nodes).chain(defaults).collect();
        while !events.is_empty() {
            let pick = self.random.below(events.len() as u64) as usize;
            self.tell(events.swap_remove(pick));
        }
    }

    /// Every one of these objects gets a new number, and it is remembered.
    pub fn was_defaults(&self, id: u32) -> bool {
        self.all_defaults.contains(&id)
    }

    pub fn is_quiet(&self) -> bool {
        let passed = self.manager.passed.len() + self.program.passed.len();
        let manager = self.inputs.is_empty() && self.permission.is_none();
        let sent = self.requests.is_empty() && self.states.is_empty();
        passed == 0 && manager && sent && self.events.is_empty()
    }

    /// When everyone works again, or has done so.
    pub fn hung_until(&self) -> Time {
        self.manager.hangs_until.max(self.program.hangs_until)
    }

    /// The object, if it belongs to another program, which has to answer unless
    /// PipeWire remembers the answer.
    fn passes(&self, request: Request) -> Option<u32> {
        let (id, passes) = match request {
            Request::Follow(id) => (id, self.defaults == Some(id)),
            Request::Read(id) => (id, self.cards.contains_key(&id)),
            Request::Node { id, .. } => (id, self.nodes.get(&id).is_some_and(|node| node.remote)),
            Request::Route { card, .. } => (card, self.cards.contains_key(&card)),
            Request::Sync => return None,
        };
        passes.then_some(id)
    }

    /// The next moment at which something happens.
    pub fn next(&self) -> Option<Time> {
        let request = self
            .requests
            .front()
            .map(|(time, ..)| *time)
            .filter(|_| !self.busy);
        let hangs_until = self.manager.hangs_until;
        let input = self.inputs.front().map(|(time, _)| hangs_until.max(*time));
        let state = self.states.front().map(|(time, _)| *time);
        let permission = self.permission.map(|time| hangs_until.max(time));
        let event = self.events.front().map(|(time, _)| *time);
        let passed = [self.manager.next(), self.program.next()];
        let abandoned = self.cards.values().map(|card| card.abandoned);
        [request, input, state, permission, event]
            .into_iter()
            .chain(passed)
            .chain(abandoned)
            .flatten()
            .min()
    }

    /// Do what is due by now, and return what Susku hears of.
    pub fn advance(&mut self) -> Vec<Event> {
        let mut heard = Vec::new();
        while self.next().is_some_and(|time| time <= self.now) {
            let managed = self.manager.due(self.now);
            let hosted = self.program.due(self.now);
            let now = self.now;
            let mut cards = self.cards.iter_mut();
            let abandoned = cards.find_map(|(id, card)| {
                let ends = card.abandoned.take_if(|time| *time <= now);
                ends.map(|_| *id)
            });
            if let Some(card) = abandoned {
                self.abandon(card);
            } else if let Some(event) = pop_due(&mut self.events, self.now) {
                heard.push(event);
            } else if let Some((node, muted)) = pop_due(&mut self.states, self.now) {
                if let Some(node) = self.nodes.get_mut(&node) {
                    (node.muted, node.soft, node.uses_soft) = (muted, muted, true);
                    node.crude = false;
                }
                self.tell_change(node);
            } else if let Some((card, route)) = pop_due(&mut self.inputs, managed) {
                self.use_route(card, route);
            } else if let Some(message) = pop_due(&mut self.manager.passed, managed) {
                self.finish(message);
            } else if let Some(message) = pop_due(&mut self.program.passed, hosted) {
                self.finish(message);
            } else if self.permission.take_if(|time| *time <= managed).is_some() {
                self.note(format!("permission, busy: {}", self.busy));
                self.busy = false;
            } else {
                let (_, number, request) = self.requests.pop_front().unwrap();
                let reads = matches!(request, Request::Read(_));
                let cached = |id: &u32| reads && self.cards[id].cached;
                if let Some(id) = self.passes(request).filter(|id| !cached(id)) {
                    self.busy = true;
                    let pending = self.pending.entry(id).or_insert(Pending {
                        latest: number,
                        begins: reads,
                        reads,
                    });
                    pending.latest = number;
                    pending.reads |= reads;
                    self.pass(id, Passed::Request(number, request));
                } else {
                    self.answer(number, request);
                }
            }
        }
        heard
    }

    fn finish(&mut self, message: Passed) {
        match message {
            Passed::Request(number, request) => {
                // This is how PipeWire does it, up to and including 1.6.
                let id = self.passes(request);
                let pending = id.and_then(|id| self.pending.get(&id).copied());
                let latest = pending.filter(|pending| pending.latest == number);
                if let Request::Read(id) = request {
                    if latest.is_some_and(|pending| pending.begins) {
                        if let Some(card) = self.cards.get_mut(&id) {
                            card.read.clone_from(&card.routes);
                        }
                        self.answer(number, request);
                    } else {
                        self.note(format!("no answer: {request:?}"));
                    }
                } else {
                    self.answer(number, request);
                }
                if let Some((id, pending)) = id.zip(latest) {
                    self.pending.remove(&id);
                    self.busy = false;
                    if pending.reads {
                        self.abandon(id);
                    }
                }
            }
            Passed::Rest(request) => {
                self.note(format!("a rest: {request:?}"));
                if let Request::Route {
                    card, route, muted, ..
                } = request
                {
                    self.mute_active_route(card, route.port, muted);
                } else if let Request::Node { id, muted, both } = request {
                    self.set_node(id, muted, both);
                }
            }
        }
    }

    fn answer(&mut self, number: i32, request: Request) {
        let fails = self.now < self.faulty_until && self.random.chance(60);
        match request {
            Request::Follow(id) => {
                self.followed.insert(id);
                if let Some(node) = self.nodes.get(&id) {
                    let (port, loopback) = (node.port, node.loopback);
                    self.tell(Event::Details { id, port, loopback });
                }
                self.tell(Event::Changed(id));
                if self.defaults == Some(id) {
                    self.tell(Event::Default(self.default.clone()));
                }
            }
            Request::Read(id) => {
                if let Some(node) = self.nodes.get(&id) {
                    let (muted, soft) = (node.muted, Some(node.soft));
                    self.tell(Event::Mute {
                        id,
                        number,
                        muted,
                        soft,
                    });
                } else if let Some(card) = self.cards.get(&id) {
                    for route in card.read.clone() {
                        self.tell(Event::Route {
                            card: id,
                            number,
                            route,
                        });
                    }
                }
            }
            Request::Node { id, both, .. } if fails => {
                self.note(format!("lost {request:?}"));
                self.lost.insert(id);
                if let Some(node) = self.nodes.get_mut(&id) {
                    node.crude |= both;
                }
            }
            Request::Node { id, muted, both } => self.set_node(id, muted, both),
            Request::Route {
                card: id,
                route,
                muted,
                sent,
            } => {
                let Some(card) = self.cards.get(&id) else {
                    return;
                };
                if card.uses(route) {
                    let mut nodes = self.nodes.values();
                    let wanted = nodes.any(|node| {
                        (node.card, node.port) == (Some(id), Some(route.port))
                            && self.default.as_ref() == Some(&node.source.name)
                    });
                    self.mute_active_route(id, route.port, muted);
                    if fails && !wanted {
                        // A card does not lose anything, but someone else can
                        // insist on another state. For the default source, that
                        // would be a wish.
                        self.note(format!("undone {request:?}"));
                        self.mute_active_route(id, route.port, !muted);
                    }
                } else if sent > card.told && card.read == card.routes {
                    self.failure = Some(format!("{route:?} of {id} is not in use any more"));
                } else {
                    self.note(format!("card {id} goes back to {route:?}"));
                    self.use_route(id, Route { muted, ..route });
                }
            }
            Request::Sync => self.tell(Event::Done(number)),
        }
    }

    pub fn set_node(&mut self, id: u32, muted: bool, both: bool) {
        let Some(node) = self.nodes.get_mut(&id) else {
            return;
        };
        let before = (node.muted, node.soft);
        node.muted = muted;
        node.uses_soft = both;
        node.crude &= !both;
        if both {
            node.soft = muted;
        }
        if before != (node.muted, node.soft) {
            self.tell_change(id);
        }
    }

    pub fn mute_active_route(&mut self, card: u32, port: i32, muted: bool) {
        let mut routes = self
            .cards
            .get_mut(&card)
            .into_iter()
            .flat_map(|card| &mut card.routes);
        let changed = routes.find(|route| route.port == port && route.muted != muted);
        if let Some(route) = changed {
            route.muted = muted;
            self.pass_on(card, port, muted);
            self.tell_change(card);
        }
    }

    fn pass_on(&mut self, card: u32, port: i32, muted: bool) {
        let nodes = self.nodes.iter().filter(|(_, node)| {
            (node.card, node.port, node.loopback) == (Some(card), Some(port), false)
        });
        for node in nodes.map(|(id, _)| *id).collect::<Vec<_>>() {
            let earliest = self.states.back().map_or(self.now, |(time, _)| *time);
            let time = earliest.max(self.now + self.random.micros(8000));
            self.states.push_back((time, (node, muted)));
        }
    }

    /// Another input takes the place of the one before.
    pub fn use_route(&mut self, card: u32, route: Route) {
        if self.cards.contains_key(&card) {
            self.tell_change(card);
            let told = self.events.back().map_or(self.now, |(time, _)| *time);
            let entry = self.cards.get_mut(&card).unwrap();
            entry.routes.retain(|other| other.port != route.port);
            entry.routes.push(route);
            entry.told = told;
            // This is only about the mute state.
            entry.abandoned = None;
            self.pass_on(card, route.port, route.muted);
        }
    }

    pub fn end_route(&mut self, card: u32) {
        self.tell_change(card);
        let told = self.events.back().map_or(self.now, |(time, _)| *time);
        let card = self.cards.get_mut(&card).unwrap();
        card.routes.clear();
        card.told = told;
        card.abandoned = None;
    }

    fn id(&mut self) -> u32 {
        self.next_id += 1;
        30 + self.next_id
    }

    /// Without inputs, which come later.
    pub fn add_card(&mut self) -> u32 {
        let id = self.id();
        self.cards.insert(id, Card::default());
        self.tell(Event::Card(id));
        id
    }

    pub fn add_route_later(&mut self, card: u32, route: Route) {
        let earliest = self.inputs.back().map_or(self.now, |(time, _)| *time);
        let time = earliest.max(self.now + self.random.micros(50_000));
        self.inputs.push_back((time, (card, route)));
    }

    pub fn add_node(&mut self, node: Node) -> u32 {
        let id = self.id();
        self.tell(announcement(id, &node));
        self.nodes.insert(id, node);
        id
    }

    pub fn add_defaults(&mut self) {
        let id = self.id();
        self.defaults = Some(id);
        self.all_defaults.insert(id);
        self.tell(Event::Defaults(id));
    }

    pub fn set_default(&mut self, name: Option<String>) {
        self.default = name;
        if self.defaults.is_some_and(|id| self.followed.contains(&id)) {
            self.tell(Event::Default(self.default.clone()));
        }
    }

    pub fn remove(&mut self, id: u32) {
        self.cards.remove(&id);
        self.nodes.remove(&id);
        self.defaults = self.defaults.filter(|defaults| *defaults != id);
        if self.pending.remove(&id).is_some() {
            self.busy = false;
        }
        self.tell(Event::Gone(id));
    }

    pub fn take_orders(&mut self) -> u32 {
        mem::take(&mut self.orders)
    }
}

fn pop_due<T>(queue: &mut VecDeque<(Time, T)>, now: Time) -> Option<T> {
    let due = queue.front().is_some_and(|(time, _)| *time <= now);
    due.then(|| queue.pop_front().unwrap().1)
}

fn announcement(id: u32, node: &Node) -> Event {
    Event::Node {
        id,
        source: node.source.clone(),
        card: node.card,
        remote: node.remote,
    }
}

impl Server for Fake {
    fn follow(&mut self, id: u32) {
        self.ask(Request::Follow(id));
    }

    fn forget(&mut self, id: u32) {
        self.followed.remove(&id);
    }

    fn read(&mut self, id: u32) {
        self.ask(Request::Read(id));
    }

    fn mute_node(&mut self, id: u32, muted: bool, both: bool) {
        self.note(format!("order: node {id} muted={muted} both={both}"));
        self.orders += 1;
        self.ask(Request::Node { id, muted, both });
    }

    fn mute_route(&mut self, card: u32, route: Route, muted: bool) {
        self.note(format!(
            "order: route {} of {card} muted={muted}",
            route.index
        ));
        self.ask(Request::Route {
            card,
            route,
            muted,
            sent: self.now,
        });
    }

    fn sync(&mut self) -> i32 {
        self.ask(Request::Sync)
    }
}
