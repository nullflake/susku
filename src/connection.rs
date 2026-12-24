//! The connection to PipeWire. Its callbacks only write down what they are
//! told, so that nothing changes while the library is at work.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::os::fd::BorrowedFd;
use std::rc::Rc;

use pipewire::context::ContextRc;
use pipewire::core::{self, CoreRc};
use pipewire::device::{Device, DeviceListener};
use pipewire::loop_::Timeout;
use pipewire::main_loop::MainLoopRc;
use pipewire::metadata::{Metadata, MetadataListener};
use pipewire::node::{Node, NodeListener};
use pipewire::permissions::PermissionFlags;
use pipewire::properties::{PropertiesBox, properties};
use pipewire::registry::{self, GlobalObject, RegistryRc};
use pipewire::spa::param::ParamType;
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Pod, Property, PropertyFlags, Value};
use pipewire::spa::sys as spa;
use pipewire::spa::utils::Id;
use pipewire::spa::utils::dict::DictRef;
use pipewire::types::ObjectType;
use serde::Deserialize;

use crate::engine::Source;
use crate::error::{Result, fail};
use crate::mixer::{Event, Route, Server};

/// What the callbacks write down.
#[derive(Default)]
struct Notes {
    events: Vec<Event>,
    /// Objects that exist and are of interest.
    objects: BTreeMap<u32, ObjectType>,
    /// What PipeWire makes nodes with that it runs itself.
    factory: Option<u32>,
    /// Why the connection has ended.
    lost: Option<String>,
}

/// A listener has to go before the object that it listens to.
enum Followed {
    Node {
        _listener: NodeListener,
        node: Node,
    },
    Card {
        _listener: DeviceListener,
        card: Device,
    },
    Defaults {
        _listener: MetadataListener,
        _metadata: Metadata,
    },
}

/// The fields go in this order, because each depends on those below.
pub struct Connection {
    followed: BTreeMap<u32, Followed>,
    _listeners: (registry::Listener, core::Listener),
    registry: RegistryRc,
    core: CoreRc,
    _context: ContextRc,
    main_loop: MainLoopRc,
    notes: Rc<RefCell<Notes>>,
}

impl Connection {
    pub fn open() -> Result<Self> {
        Self::try_open().or_else(|_| fail("PipeWire cannot be reached"))
    }

    fn try_open() -> std::result::Result<Self, pipewire::Error> {
        pipewire::init();
        let main_loop = MainLoopRc::new(None)?;
        // This is only about control, so there is no need for real-time threads.
        let context = ContextRc::new(&main_loop, Some(properties! { "module.rt" => "false" }))?;
        let core = context.connect_rc(Some(properties! { "application.name" => "Susku" }))?;
        let registry = core.get_registry_rc()?;

        let notes = Rc::<RefCell<Notes>>::default();
        let (done, error) = (notes.clone(), notes.clone());
        let core_listener = core
            .add_listener_local()
            .done(move |id, sign| {
                if id == pipewire::core::PW_ID_CORE {
                    done.borrow_mut().events.push(Event::Done(sign.seq()));
                }
            })
            .error(move |id, _, code, message| {
                // PipeWire also says this when a request was for an object that
                // has just gone. Everything else is the end: after that, the
                // library does not receive anything any more.
                if id == pipewire::core::PW_ID_CORE && code != -libc::ENOENT {
                    error.borrow_mut().lost = Some(message.into());
                }
            })
            .register();
        let (come, gone) = (notes.clone(), notes.clone());
        let registry_listener = registry
            .add_listener_local()
            .global(move |object| {
                let mut notes = come.borrow_mut();
                if is_factory(object) {
                    notes.factory = Some(object.id);
                } else if let Some(event) = announcement(object, notes.factory) {
                    notes.objects.insert(object.id, object.type_.clone());
                    notes.events.push(event);
                }
            })
            .global_remove(move |id| {
                let mut notes = gone.borrow_mut();
                if notes.objects.remove(&id).is_some() {
                    notes.events.push(Event::Gone(id));
                }
            })
            .register();
        Ok(Self {
            followed: BTreeMap::new(),
            _listeners: (registry_listener, core_listener),
            registry,
            core,
            _context: context,
            main_loop,
            notes,
        })
    }

    /// Becomes readable when there is something to receive or to send.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.main_loop.loop_().fd()
    }

    /// Send and receive as much as is possible without waiting.
    pub fn exchange(&mut self) -> Result<Vec<Event>> {
        self.main_loop.loop_().iterate(Timeout::None);
        let mut notes = self.notes.borrow_mut();
        match notes.lost.take() {
            Some(reason) => fail(format!("The connection to PipeWire is lost: {reason}")),
            None => Ok(std::mem::take(&mut notes.events)),
        }
    }

    fn bind(&self, id: u32, type_: ObjectType) -> std::result::Result<Followed, pipewire::Error> {
        let object = GlobalObject {
            id,
            permissions: PermissionFlags::empty(),
            type_,
            version: 0,
            props: None::<PropertiesBox>,
        };
        let (info, answer) = (self.notes.clone(), self.notes.clone());
        Ok(match object.type_ {
            ObjectType::Node => {
                let node: Node = self.registry.bind(&object)?;
                let listener = node
                    .add_listener_local()
                    .info(move |node| {
                        let mask = node.as_raw().change_mask;
                        let events = &mut info.borrow_mut().events;
                        let props = mask & u64::from(pipewire::sys::PW_NODE_CHANGE_MASK_PROPS);
                        if let Some(props) = node.props().filter(|_| props != 0) {
                            events.push(details(id, props));
                        }
                        if mask & u64::from(pipewire::sys::PW_NODE_CHANGE_MASK_PARAMS) != 0 {
                            events.push(Event::Changed(id));
                        }
                    })
                    .param(move |number, _, _, _, props| {
                        let muted = |key| boolean(props?, key);
                        if let Some(value) = muted(spa::SPA_PROP_mute) {
                            let soft = muted(spa::SPA_PROP_softMute);
                            let number = number_of(number);
                            let event = Event::Mute {
                                id,
                                number,
                                muted: value,
                                soft,
                            };
                            answer.borrow_mut().events.push(event);
                        }
                    })
                    .register();
                Followed::Node {
                    _listener: listener,
                    node,
                }
            }
            ObjectType::Device => {
                let card: Device = self.registry.bind(&object)?;
                let listener = card
                    .add_listener_local()
                    .info(move |card| {
                        let mask = card.as_raw().change_mask;
                        if mask & u64::from(pipewire::sys::PW_DEVICE_CHANGE_MASK_PARAMS) != 0 {
                            info.borrow_mut().events.push(Event::Changed(id));
                        }
                    })
                    .param(move |number, _, _, _, route| {
                        if let Some(route) = route.and_then(input_route) {
                            let number = number_of(number);
                            let event = Event::Route {
                                card: id,
                                number,
                                route,
                            };
                            answer.borrow_mut().events.push(event);
                        }
                    })
                    .register();
                Followed::Card {
                    _listener: listener,
                    card,
                }
            }
            _ => {
                let metadata: Metadata = self.registry.bind(&object)?;
                let listener = metadata
                    .add_listener_local()
                    .property(move |subject, key, _, value| {
                        // Without a key, all of them have been removed.
                        if subject == 0 && key.is_none_or(|key| key == "default.audio.source") {
                            let name = value.and_then(named);
                            info.borrow_mut().events.push(Event::Default(name));
                        }
                        0
                    })
                    .register();
                Followed::Defaults {
                    _listener: listener,
                    _metadata: metadata,
                }
            }
        })
    }
}

/// Whether this is what PipeWire makes nodes with that it runs itself. Objects
/// are announced in the order in which they were made, so this comes first.
fn is_factory(object: &GlobalObject<&DictRef>) -> bool {
    let name = object.props.and_then(|props| props.get("factory.name"));
    object.type_ == ObjectType::Factory && name == Some("adapter")
}

/// What to say about a new object, if it is of any interest.
fn announcement(object: &GlobalObject<&DictRef>, factory: Option<u32>) -> Option<Event> {
    let id = object.id;
    let props = object.props?;
    let class = props.get("media.class").unwrap_or_default();
    match object.type_ {
        // Programs do not see the internal ones. Each has other nodes for that,
        // such as the stand-in for a headset.
        ObjectType::Node
            if class.starts_with("Audio/Source") && class != "Audio/Source/Internal" =>
        {
            let name = props.get("node.name").unwrap_or_default();
            let description = props.get("node.description").unwrap_or(name);
            let number = |key| props.get(key).and_then(|id| id.parse().ok());
            let card = number("device.id");
            let source = Source {
                name: name.into(),
                description: description.into(),
                hardware: card.is_some(),
            };
            // Programs have factories of their own, with other numbers.
            let remote = factory.is_none() || number("factory.id") != factory;
            Some(Event::Node {
                id,
                source,
                card,
                remote,
            })
        }
        ObjectType::Device if class == "Audio/Device" => Some(Event::Card(id)),
        ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
            Some(Event::Defaults(id))
        }
        _ => None,
    }
}

fn details(id: u32, props: &DictRef) -> Event {
    Event::Details {
        id,
        port: props
            .get("card.profile.device")
            .and_then(|port| port.parse().ok()),
        loopback: props.get("bluez5.loopback") == Some("true"),
    }
}

/// The name in a value such as `{"name":"alsa_input.usb"}`.
fn named(json: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Named {
        name: String,
    }

    serde_json::from_str::<Named>(json)
        .ok()
        .map(|source| source.name)
}

/// The number of a request, without the mark that it will be answered later.
fn number_of(sequence: i32) -> i32 {
    sequence & spa::SPA_ASYNC_SEQ_MASK as i32
}

fn property(object: &Pod, key: u32) -> Option<&Pod> {
    Some(object.as_object().ok()?.find_prop(Id(key))?.value())
}

fn boolean(object: &Pod, key: u32) -> Option<bool> {
    property(object, key)?.get_bool().ok()
}

fn input_route(route: &Pod) -> Option<Route> {
    let direction = property(route, spa::SPA_PARAM_ROUTE_direction)?
        .get_id()
        .ok()?;
    (direction == Id(spa::SPA_DIRECTION_INPUT)).then_some(())?;
    Some(Route {
        index: property(route, spa::SPA_PARAM_ROUTE_index)?
            .get_int()
            .ok()?,
        port: property(route, spa::SPA_PARAM_ROUTE_device)?
            .get_int()
            .ok()?,
        muted: boolean(
            property(route, spa::SPA_PARAM_ROUTE_props)?,
            spa::SPA_PROP_mute,
        )?,
    })
}

fn object(type_: u32, id: u32, properties: &[(u32, Value)]) -> Value {
    let property = |(key, value): &(u32, Value)| Property {
        key: *key,
        flags: PropertyFlags::empty(),
        value: value.clone(),
    };
    Value::Object(Object {
        type_,
        id,
        properties: properties.iter().map(property).collect(),
    })
}

fn send(value: &Value, how: impl FnOnce(&Pod)) {
    let (bytes, _) = PodSerializer::serialize(Cursor::new(Vec::new()), value)
        .expect("writing to memory does not fail");
    how(Pod::from_bytes(bytes.get_ref()).expect("what has been written can be read"));
}

impl Server for Connection {
    fn follow(&mut self, id: u32) {
        let object = self.notes.borrow().objects.get(&id).cloned();
        // If it has gone in the meantime, then this is told as well.
        if let Some(followed) = object.and_then(|type_| self.bind(id, type_).ok()) {
            self.followed.insert(id, followed);
        }
    }

    fn forget(&mut self, id: u32) {
        self.followed.remove(&id);
    }

    fn read(&mut self, id: u32) {
        match self.followed.get(&id) {
            Some(Followed::Node { node, .. }) => {
                node.enum_params(0, Some(ParamType::Props), 0, u32::MAX);
            }
            Some(Followed::Card { card, .. }) => {
                card.enum_params(0, Some(ParamType::Route), 0, u32::MAX);
            }
            _ => {}
        }
    }

    fn mute_node(&mut self, id: u32, muted: bool, both: bool) {
        if let Some(Followed::Node { node, .. }) = self.followed.get(&id) {
            let mutes = [spa::SPA_PROP_mute, spa::SPA_PROP_softMute];
            let mutes = &mutes.map(|key| (key, Value::Bool(muted)))[..if both { 2 } else { 1 }];
            let props = object(spa::SPA_TYPE_OBJECT_Props, spa::SPA_PARAM_Props, mutes);
            send(&props, |props| node.set_param(ParamType::Props, 0, props));
        }
    }

    fn mute_route(&mut self, card: u32, route: Route, muted: bool) {
        if let Some(Followed::Card { card, .. }) = self.followed.get(&card) {
            let mute = [(spa::SPA_PROP_mute, Value::Bool(muted))];
            let props = object(spa::SPA_TYPE_OBJECT_Props, spa::SPA_PARAM_Route, &mute);
            let route = [
                (spa::SPA_PARAM_ROUTE_index, Value::Int(route.index)),
                (spa::SPA_PARAM_ROUTE_device, Value::Int(route.port)),
                (spa::SPA_PARAM_ROUTE_props, props),
                // The session manager restores what has been saved, and that
                // must never be an open microphone.
                (spa::SPA_PARAM_ROUTE_save, Value::Bool(muted)),
            ];
            let route = object(
                spa::SPA_TYPE_OBJECT_ParamRoute,
                spa::SPA_PARAM_Route,
                &route,
            );
            send(&route, |route| card.set_param(ParamType::Route, 0, route));
        }
    }

    fn sync(&mut self) -> i32 {
        // It only fails with the connection, which is told as well.
        self.core.sync(0).map_or(-1, |sign| sign.seq())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with<T>(
        type_: ObjectType,
        properties: &[(&str, &str)],
        look: impl FnOnce(&GlobalObject<&DictRef>) -> T,
    ) -> T {
        let mut props = PropertiesBox::new();
        for (key, value) in properties {
            props.insert(*key, *value);
        }
        look(&GlobalObject {
            id: 7,
            permissions: PermissionFlags::empty(),
            type_,
            version: 3,
            props: Some(props.dict()),
        })
    }

    fn announced(type_: ObjectType, properties: &[(&str, &str)]) -> Option<Event> {
        with(type_, properties, |object| announcement(object, Some(19)))
    }

    #[test]
    fn only_sources_cards_and_defaults_count() {
        let node = |class: &str| {
            announced(
                ObjectType::Node,
                &[("media.class", class), ("node.name", "mic")],
            )
        };
        for class in ["Audio/Source", "Audio/Source/Virtual"] {
            assert!(matches!(node(class), Some(Event::Node { id: 7, .. })));
        }
        for class in [
            "",
            "Audio/Source/Internal",
            "Audio/Sink",
            "Audio/Duplex",
            "Stream/Input/Audio",
            "Video/Source",
        ] {
            assert_eq!(node(class), None, "{class}");
        }
        let card = |class| announced(ObjectType::Device, &[("media.class", class)]);
        assert_eq!(card("Audio/Device"), Some(Event::Card(7)));
        assert_eq!(card("Video/Device"), None);
        let metadata = |name| announced(ObjectType::Metadata, &[("metadata.name", name)]);
        assert_eq!(metadata("default"), Some(Event::Defaults(7)));
        assert_eq!(metadata("settings"), None);
        assert_eq!(
            announced(ObjectType::Client, &[("media.class", "Audio/Source")]),
            None
        );
    }

    #[test]
    fn a_source_is_described_as_well_as_possible() {
        let source = |more: &[(&str, &str)]| {
            let properties = [&[("media.class", "Audio/Source")], more].concat();
            match announced(ObjectType::Node, &properties) {
                Some(Event::Node { source, card, .. }) => (source, card),
                other => panic!("{other:?}"),
            }
        };
        let expected = |name: &str, description: &str, hardware| Source {
            name: name.into(),
            description: description.into(),
            hardware,
        };
        let known = [
            ("node.name", "alsa_input.usb"),
            ("node.description", "A microphone"),
            ("device.id", "46"),
        ];
        assert_eq!(
            source(&known),
            (expected("alsa_input.usb", "A microphone", true), Some(46))
        );
        assert_eq!(
            source(&[("node.name", "filter")]),
            (expected("filter", "filter", false), None)
        );
        assert_eq!(source(&[]), (expected("", "", false), None));
    }

    #[test]
    fn nodes_of_other_programs_are_recognised() {
        let is_remote = |factory, maker: &[(&str, &str)]| {
            let properties = [&[("media.class", "Audio/Source")], maker].concat();
            let event = with(ObjectType::Node, &properties, |object| {
                announcement(object, factory)
            });
            matches!(event, Some(Event::Node { remote: true, .. }))
        };
        assert!(!is_remote(Some(19), &[("factory.id", "19")]));
        assert!(is_remote(Some(19), &[("factory.id", "12")]));
        assert!(is_remote(Some(19), &[]));
        assert!(is_remote(None, &[("factory.id", "12")]));
        assert!(is_remote(None, &[]));

        let factory = |type_, name| with(type_, &[("factory.name", name)], is_factory);
        assert!(factory(ObjectType::Factory, "adapter"));
        assert!(!factory(ObjectType::Factory, "client-node"));
        assert!(!factory(ObjectType::Module, "adapter"));
    }

    #[test]
    fn a_source_tells_its_port_and_whether_it_is_a_stand_in() {
        let told = |properties: &[(&str, &str)]| {
            with(ObjectType::Node, properties, |object| {
                match details(object.id, object.props.unwrap()) {
                    Event::Details { id, port, loopback } => (id, port, loopback),
                    other => panic!("{other:?}"),
                }
            })
        };
        assert_eq!(told(&[]), (7, None, false));
        assert_eq!(told(&[("card.profile.device", "3")]), (7, Some(3), false));
        let headset = [("card.profile.device", "0"), ("bluez5.loopback", "true")];
        assert_eq!(told(&headset), (7, Some(0), true));
        assert_eq!(told(&[("bluez5.loopback", "false")]), (7, None, false));
        assert_eq!(told(&[("card.profile.device", "x")]), (7, None, false));
    }

    #[test]
    fn the_name_of_the_default_source_is_read() {
        assert_eq!(named(r#"{"name":"mic"}"#), Some("mic".into()));
        assert_eq!(
            named(r#"{ "name": "a \"b\"", "more": 1 }"#),
            Some("a \"b\"".into())
        );
        for nothing in ["", "mic", "{}", r#"{"name":1}"#, "null"] {
            assert_eq!(named(nothing), None, "{nothing}");
        }
    }
}
