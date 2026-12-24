//! Looks at the audio devices of a PipeWire without the code that is tested. It asks
//! nobody else, so it also works while the session manager hangs.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire::context::ContextRc;
use pipewire::loop_::Timeout;
use pipewire::main_loop::MainLoopRc;
use pipewire::node::Node;
use pipewire::properties::properties;
use pipewire::spa::param::ParamType;
use pipewire::spa::sys::{SPA_PROP_mute, SPA_PROP_softMute};
use pipewire::spa::utils::Id;
use pipewire::types::ObjectType;

#[derive(Debug, Default)]
pub struct Seen {
    pub id: u32,
    pub muted: Option<bool>,
    /// The mute state that a card gives to its nodes.
    pub soft: Option<bool>,
}

/// All sources and sinks by name. None without a connection.
pub fn look(socket: &Path) -> Option<BTreeMap<String, Seen>> {
    pipewire::init();
    let main_loop = MainLoopRc::new(None).unwrap();
    let context = ContextRc::new(&main_loop, None).unwrap();
    let remote = properties! { "remote.name" => socket.to_str().unwrap() };
    let core = context.connect_rc(Some(remote)).ok()?;
    let registry = core.get_registry_rc().ok()?;

    let done = Rc::new(Cell::new(None));
    let lost = Rc::new(Cell::new(false));
    let (tell, fail) = (done.clone(), lost.clone());
    let _core_listener = core
        .add_listener_local()
        .done(move |id, sign| {
            if id == 0 {
                tell.set(Some(sign.seq()));
            }
        })
        .error(move |id, _, _, _| fail.set(id == 0 || fail.get()))
        .register();
    let wait = || {
        let sign = core.sync(0).ok()?.seq();
        let start = Instant::now();
        while done.get() != Some(sign) {
            assert!(
                start.elapsed() < Duration::from_secs(8),
                "PipeWire does not answer"
            );
            main_loop
                .loop_()
                .iterate(Timeout::Finite(Duration::from_millis(100)));
            if lost.get() {
                return None;
            }
        }
        Some(())
    };

    let found = Rc::new(RefCell::new(BTreeMap::new()));
    let nodes = Rc::new(RefCell::new(Vec::new()));
    let (add, bound, registry_weak) = (found.clone(), nodes.clone(), registry.downgrade());
    let _registry_listener = registry
        .add_listener_local()
        .global(move |object| {
            let Some(props) = object.props.filter(|_| object.type_ == ObjectType::Node) else {
                return;
            };
            if props
                .get("media.class")
                .is_some_and(|class| class.starts_with("Audio/"))
            {
                let name = props.get("node.name").unwrap_or_default().to_owned();
                let seen = Seen {
                    id: object.id,
                    ..Seen::default()
                };
                add.borrow_mut().insert(name.clone(), seen);
                let node: Node = registry_weak.upgrade().unwrap().bind(object).unwrap();
                let add = add.clone();
                let listener = node
                    .add_listener_local()
                    .param(move |_, _, _, _, props| {
                        let state = |key| {
                            let props = props?.as_object().ok()?;
                            props.find_prop(Id(key))?.value().get_bool().ok()
                        };
                        let mut found = add.borrow_mut();
                        let seen = found.get_mut(&name).unwrap();
                        seen.muted = seen.muted.or_else(|| state(SPA_PROP_mute));
                        seen.soft = seen.soft.or_else(|| state(SPA_PROP_softMute));
                    })
                    .register();
                node.enum_params(0, Some(ParamType::Props), 0, u32::MAX);
                bound.borrow_mut().push((listener, node));
            }
        })
        .register();
    // The first time for the list, the second time for the states.
    wait()?;
    wait()?;
    nodes.borrow_mut().clear();
    Some(found.take())
}
