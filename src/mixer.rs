//! Knows what the sound server has, and passes the orders of the engine on.
//!
//! The server carries out the requests of a program one after the other. Some
//! of them have to be answered by the session manager or another program, and
//! if that one hangs, everything after them waits. So the sequence of requests
//! matters: muting comes before everything else, opening never waits in a
//! queue, and the virtual sources of other programs come last.
//!
//! A microphone of a card has two controls: the route of the card, which
//! desktops show, and the node, which PipeWire itself can mute at once.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem;
use std::time::Duration;

use crate::engine::{Engine, Source, State, Time};

/// An answer usually takes less than a millisecond, and nobody waits longer for
/// one than this.
const PATIENCE: Duration = Duration::from_millis(500);
/// When that time is over already, the next answer still gets this long. It may
/// be on its way.
const USUAL: Duration = Duration::from_millis(20);

/// What can be asked of the sound server. It numbers all requests in sequence.
pub trait Server {
    /// Get to know an announced object, and hear of its changes.
    fn follow(&mut self, id: u32);
    fn forget(&mut self, id: u32);
    /// Ask for the mute state of a node, or for the routes of a card. The
    /// answers carry the number of the request.
    fn read(&mut self, id: u32);
    /// With `both`, also set the mute state that a card gives to its nodes. The
    /// last one to be set counts, and with it the volume of the same kind.
    fn mute_node(&mut self, id: u32, muted: bool, both: bool);
    fn mute_route(&mut self, card: u32, route: Route, muted: bool);
    /// Ask for a sign that everything until now has been answered, and return
    /// its number. PipeWire sometimes gives it too early: it stops waiting for
    /// the session manager when that one sets the permissions of this program.
    fn sync(&mut self) -> i32;
}

/// What the sound server tells.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Node {
        id: u32,
        source: Source,
        card: Option<u32>,
        /// Another program has to carry out what this node is told, and may
        /// hang.
        remote: bool,
    },
    Card(u32),
    /// The object that knows the default source.
    Defaults(u32),
    Gone(u32),

    /// More about a node: the port of the card that it records from, and
    /// whether it only stands in for a headset that is not recording.
    Details {
        id: u32,
        port: Option<i32>,
        loopback: bool,
    },
    /// What has been read of this object is out of date.
    Changed(u32),
    Default(Option<String>),

    // Answers to requests.
    Mute {
        id: u32,
        number: i32,
        muted: bool,
        soft: Option<bool>,
    },
    Route {
        card: u32,
        number: i32,
        route: Route,
    },
    Done(i32),
}

/// The input of a card in use, such as that of a headset, with the mute state
/// that desktops show and change.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Route {
    pub index: i32,
    pub port: i32,
    pub muted: bool,
}

/// Whether what is known about an object is up to date.
#[derive(Debug, Default)]
struct Reading {
    known: bool,
    stale: bool,
    /// The signs before and after the latest request.
    after: i32,
    waiting: Option<i32>,
}

impl Reading {
    /// Whether this is an answer to the latest request.
    fn expects(&mut self, number: i32) -> bool {
        // Nothing is known if it comes after its sign.
        self.stale |= self.waiting.is_none();
        self.waiting
            .is_some_and(|sign| self.after < number && number < sign)
    }

    fn is_current(&self) -> bool {
        self.known && !self.stale && self.waiting.is_none()
    }
}

#[derive(Debug, Default)]
struct Card {
    routes: Vec<Route>,
    incoming: Vec<Route>,
    reading: Reading,
    /// It seems to have no inputs in use any more.
    doubted: bool,
    /// The mute states that its ports have been told since it last announced a
    /// change. It would announce another one, so an answer that says something
    /// else is older: PipeWire remembers what it has read of a card, and takes
    /// that for up to date when a program ends while it is reading.
    told: BTreeMap<i32, bool>,
}

#[derive(Debug)]
struct Node {
    card: Option<u32>,
    remote: bool,
    details: Option<(Option<i32>, bool)>,
    mutes: Option<Mutes>,
    incoming: Option<Mutes>,
    reading: Reading,
    order: Option<Order>,
    /// It has last been told without `both`, so the volume that the card gives
    /// to it has no effect.
    plain: bool,
    /// It has been told something, and has not answered since.
    awaited: bool,
}

impl Node {
    /// The session manager runs what belongs to a card, and any other program
    /// can run a virtual source.
    fn is_foreign(&self) -> bool {
        self.remote && self.card.is_none()
    }
}

/// The mute state of a node, and the one that a card gives to it.
#[derive(Clone, Copy, Debug)]
struct Mutes {
    muted: bool,
    soft: Option<bool>,
}

/// An order that has not been carried out, or only in part.
#[derive(Debug)]
struct Order {
    muted: bool,
    /// The node has been told already, with this value of `both`, or it did not
    /// have to be told.
    told: Option<bool>,
}

pub struct Mixer<S> {
    pub server: S,
    nodes: BTreeMap<u32, Node>,
    cards: BTreeMap<u32, Card>,
    defaults: Option<u32>,
    /// The first list of objects is complete.
    listed: bool,
    /// Cards and defaults that have been announced, but not followed yet.
    /// The session manager has to answer for them, so they come after muting.
    announced: Vec<u32>,
    /// Something that has been followed will answer.
    followed: bool,
    /// The latest sign that has been asked for.
    sign: i32,
    unanswered: VecDeque<(i32, Time)>,
}

impl<S: Server> Mixer<S> {
    pub fn new(mut server: S, now: Time) -> Self {
        let listing = server.sync();
        Self {
            server,
            nodes: BTreeMap::new(),
            cards: BTreeMap::new(),
            defaults: None,
            listed: false,
            announced: Vec::new(),
            followed: false,
            sign: listing,
            unanswered: [(listing, now)].into(),
        }
    }

    /// Whether every object that exists has been announced.
    pub fn is_listed(&self) -> bool {
        self.listed
    }

    /// Whether everything is known, up to date and carried out.
    pub fn is_idle(&self) -> bool {
        self.is_done(|_| true)
    }

    /// The same, but only as far as these nodes are concerned.
    fn is_done(&self, concerns: impl Fn(&Node) -> bool) -> bool {
        let mut nodes = self.nodes.values().filter(|node| concerns(node));
        self.listed
            && self.announced.is_empty()
            && !self.followed
            && self.unanswered.is_empty()
            && self.cards.values().all(|card| card.reading.is_current())
            && nodes.all(|node| node.reading.is_current() && node.order.is_none())
    }

    /// The moment to give up on this connection, because an answer is overdue.
    /// The first reason is that a node may be open that must not be. Its mute
    /// may be waiting behind other requests, but on a new connection it comes
    /// first. The other one is that everything waits for a source that is not
    /// controlled any more. A new connection does not tell that one anything.
    pub fn deadline(&self, engine: &Engine) -> Option<Time> {
        let (_, first) = self.unanswered.front()?;
        let overdue = *first + PATIENCE;
        // These are told last, so nothing else can be to blame.
        let blocks = |node: &Node| node.is_foreign() && node.awaited;
        let blocked = self.nodes.values().any(blocks);
        let may_be_open = |node: &Node| {
            // If a node does not tell, there is no point in asking again.
            let tells = !node.reading.is_current() || node.mutes.is_some();
            // The same goes for what is to blame itself.
            let helps = !node.remote || (blocked && !node.is_foreign());
            helps && tells && !self.lets_nothing_through(node)
        };
        let answer = |node: &Node| {
            let mut signs = self.unanswered.iter();
            let own = signs.find(|(sign, _)| node.reading.waiting == Some(*sign));
            own.map_or(overdue, |(_, asked)| overdue.max(*asked + USUAL))
        };
        let nodes = self.nodes.iter().filter_map(|(id, node)| {
            if engine.controls(*id) {
                (engine.muted() && may_be_open(node)).then(|| answer(node))
            } else {
                blocks(node).then_some(overdue)
            }
        });
        nodes.min()
    }

    /// Whether this node is known to let nothing through, also if its card has
    /// not done what it has been told.
    pub fn is_silent(&self, id: u32) -> bool {
        let node = self.nodes.get(&id);
        node.is_some_and(|node| self.lets_nothing_through(node))
    }

    fn lets_nothing_through(&self, node: &Node) -> bool {
        let soft = |mutes: Mutes| !self.has_both(node) || mutes.soft.unwrap_or(true);
        node.reading.is_current() && node.mutes.is_some_and(|mutes| mutes.muted && soft(mutes))
    }

    pub fn handle(&mut self, event: Event, engine: &mut Engine, now: Time) {
        match event {
            Event::Node {
                id,
                source,
                card,
                remote,
            } => {
                let node = Node {
                    card,
                    remote,
                    details: None,
                    mutes: None,
                    incoming: None,
                    reading: Reading::default(),
                    order: None,
                    plain: false,
                    awaited: false,
                };
                self.nodes.insert(id, node);
                self.server.follow(id);
                self.followed = true;
                engine.add(id, source, now);
            }
            Event::Card(id) => {
                self.cards.insert(id, Card::default());
                self.announced.push(id);
            }
            Event::Defaults(id) => {
                self.defaults = Some(id);
                self.announced.push(id);
            }
            Event::Gone(id) => {
                self.server.forget(id);
                self.announced.retain(|announced| *announced != id);
                self.cards.remove(&id);
                if self.nodes.remove(&id).is_some() {
                    engine.remove(id, now);
                }
                if self.defaults == Some(id) {
                    self.defaults = None;
                    engine.set_default(None, now);
                }
            }
            Event::Details { id, port, loopback } => {
                if let Some(node) = self.nodes.get_mut(&id) {
                    node.details = Some((port, loopback));
                }
            }
            Event::Changed(id) => {
                if let Some(node) = self.nodes.get_mut(&id) {
                    // An answer that is still to come is newer than this.
                    let newer = node.reading.waiting.is_some() && node.incoming.is_none();
                    node.reading.stale |= !newer;
                } else if let Some(card) = self.cards.get_mut(&id) {
                    card.reading.stale = true;
                    card.told.clear();
                }
            }
            Event::Default(name) => engine.set_default(name, now),
            Event::Mute {
                id,
                number,
                muted,
                soft,
            } => {
                if let Some(node) = self.nodes.get_mut(&id)
                    && node.reading.expects(number)
                {
                    node.incoming.get_or_insert(Mutes { muted, soft });
                }
            }
            Event::Route {
                card,
                number,
                route,
            } => {
                if let Some(card) = self.cards.get_mut(&card)
                    && card.reading.expects(number)
                {
                    card.incoming.push(route);
                }
            }
            Event::Done(sign) => self.done(sign, engine, now),
        }
    }

    fn done(&mut self, sign: i32, engine: &mut Engine, now: Time) {
        self.unanswered.retain(|(asked, _)| *asked != sign);
        self.listed = true;
        let mut read = BTreeSet::new();
        for (id, reading) in self.readings() {
            if reading.waiting == Some(sign) {
                reading.waiting = None;
                reading.known = true;
                read.insert(id);
            }
        }
        for id in &read {
            if let Some(node) = self.nodes.get_mut(id) {
                node.mutes = node.incoming.take();
                node.awaited &= node.reading.stale;
            } else if let Some(card) = self.cards.get_mut(id) {
                // PipeWire can lose an answer, so no answer has to come twice.
                card.doubted = card.incoming.is_empty() && !card.doubted;
                card.reading.stale |= card.doubted;
                if !card.doubted {
                    card.routes = mem::take(&mut card.incoming);
                }
                for route in &mut card.routes {
                    route.muted = *card.told.get(&route.port).unwrap_or(&route.muted);
                }
            }
        }
        for (id, node) in &self.nodes {
            let news = read.contains(id) || node.card.is_some_and(|card| read.contains(&card));
            if news && self.is_current(node) {
                engine.report(*id, self.state(node), now);
            }
        }
    }

    fn readings(&mut self) -> impl Iterator<Item = (u32, &mut Reading)> {
        let nodes = self
            .nodes
            .iter_mut()
            .map(|(id, node)| (*id, &mut node.reading));
        nodes.chain(
            self.cards
                .iter_mut()
                .map(|(id, card)| (*id, &mut card.reading)),
        )
    }

    fn card(&self, node: &Node) -> Option<&Card> {
        self.cards.get(&node.card?)
    }

    fn route(&self, node: &Node) -> Option<Route> {
        let (port, _) = node.details?;
        let routes = &self.card(node)?.routes;
        routes
            .iter()
            .find(|route| Some(route.port) == port)
            .copied()
    }

    /// Whether the card gives the node a mute state, which counts for more than
    /// the one that programs set. The stand-in for a headset has none.
    fn has_both(&self, node: &Node) -> bool {
        self.route(node).is_some() && node.details.is_some_and(|(_, loopback)| !loopback)
    }

    fn is_current(&self, node: &Node) -> bool {
        let card = self.card(node).is_none_or(|card| card.reading.is_current());
        card && node.reading.is_current() && node.order.is_none()
    }

    fn state(&self, node: &Node) -> Option<State> {
        let route = self.route(node);
        let muted = route
            .map(|route| route.muted)
            .or(node.mutes.map(|mutes| mutes.muted))?;
        let both = self.has_both(node);
        let agrees = |mutes: Mutes| {
            mutes.muted == muted && (!both || mutes.soft.is_none_or(|soft| soft == muted))
        };
        let agrees = node.mutes.is_none_or(agrees);
        Some(State {
            muted,
            complete: agrees && !(both && node.plain),
            closed: both && !muted && !agrees,
            route: node.card.zip(route.map(|route| route.index)),
        })
    }

    /// Send what there is to send. To be called after every change.
    pub fn flush(&mut self, engine: &mut Engine, now: Time) {
        self.send(engine, now);
        // Finishing an order can show that another one is needed.
        while engine.has_orders() {
            self.send(engine, now);
        }
    }

    fn send(&mut self, engine: &mut Engine, now: Time) {
        for (id, muted) in engine.take_orders() {
            if let Some(node) = self.nodes.get_mut(&id) {
                node.order = Some(Order { muted, told: None });
            }
        }
        // First everything that nobody else has to answer for.
        self.mute_nodes(false);
        self.read(false, now);
        if self.listed {
            self.mute_nodes(true);
            for id in mem::take(&mut self.announced) {
                self.server.follow(id);
                self.followed = true;
            }
            self.carry_out(false, engine, now);
            if self.is_done(|node| !node.is_foreign()) {
                self.carry_out(true, engine, now);
            }
            self.read(true, now);
        }
    }

    /// Muting does not wait until the card is known as well.
    fn mute_nodes(&mut self, remote: bool) {
        let nodes = self.nodes.iter().filter(|(_, node)| {
            let order = node.order.as_ref();
            let order = order.is_some_and(|order| order.muted && order.told.is_none());
            order && node.remote == remote && !node.is_foreign()
        });
        let nodes = nodes.map(|(id, node)| {
            let both = self.has_both(node);
            let done = self.lets_nothing_through(node) && !(both && node.plain);
            (*id, both, done)
        });
        for (id, both, done) in nodes.collect::<Vec<_>>() {
            if !done {
                self.tell(id, true, both);
            }
            let node = self.nodes.get_mut(&id).expect("it is in the list");
            node.order = Some(Order {
                muted: true,
                told: Some(both),
            });
        }
    }

    fn tell(&mut self, id: u32, muted: bool, both: bool) {
        self.server.mute_node(id, muted, both);
        let node = self.nodes.get_mut(&id).expect("only known ones are told");
        node.plain = !both;
        node.awaited = true;
        node.reading.stale = true;
    }

    /// Do the rest, where the card is known and has no news. A card that is
    /// told to use a route that it has just left would go back to it.
    fn carry_out(&mut self, foreign: bool, engine: &mut Engine, now: Time) {
        let answered = self.unanswered.is_empty();
        let ready = |node: &Node| {
            let card = self.card(node).is_none_or(|card| card.reading.is_current());
            let order = node.order.as_ref();
            let order = order.is_some_and(|order| order.muted || answered);
            order && card && node.details.is_some() && node.is_foreign() == foreign
        };
        let ready = self.nodes.iter().filter(|(_, node)| ready(node));
        let ready: Vec<_> = ready.map(|(id, node)| (*id, self.route(node))).collect();
        for (id, route) in ready {
            let both = self.has_both(&self.nodes[&id]);
            let node = self.nodes.get_mut(&id).expect("it is in the list");
            let order = node.order.take().expect("it is in the list because of it");
            // The node opens last, so that it does not if the card cannot.
            if let Some((route, card)) = route.zip(node.card) {
                self.server.mute_route(card, route, order.muted);
                let card = self.cards.get_mut(&card).expect("it has the route");
                card.told.insert(route.port, order.muted);
                card.reading.stale = true;
            }
            // A foreign one is told in any case. It may still have to carry out
            // an earlier order to open, also one from the last connection.
            if order.told != Some(both) {
                self.tell(id, order.muted, both);
            }
            // If nothing was left to do, then the answer may be there already.
            let node = &self.nodes[&id];
            if self.is_current(node) {
                engine.report(id, self.state(node), now);
            }
        }
    }

    /// Ask for everything that is out of date, or only for nodes that answer
    /// whatever happens.
    fn read(&mut self, all: bool, now: Time) {
        let nodes = self.nodes.iter().filter(|(_, node)| all || !node.remote);
        let nodes = nodes.map(|(id, node)| (*id, &node.reading));
        let cards = self
            .cards
            .iter()
            .filter(|_| all)
            .map(|(id, card)| (*id, &card.reading));
        let stale = nodes.chain(cards).filter(|(_, reading)| {
            // The answer to an earlier request comes first.
            reading.stale && reading.waiting.is_none()
        });
        let stale: BTreeSet<_> = stale.map(|(id, _)| id).collect();
        if stale.is_empty() && !(all && self.followed) {
            return;
        }
        for id in &stale {
            self.server.read(*id);
        }
        let sign = self.server.sync();
        self.unanswered.push_back((sign, now));
        self.followed &= !all;
        let after = mem::replace(&mut self.sign, sign);
        for (_, reading) in self.readings().filter(|(id, _)| stale.contains(id)) {
            *reading = Reading {
                stale: false,
                after,
                waiting: Some(sign),
                ..*reading
            };
        }
    }
}
