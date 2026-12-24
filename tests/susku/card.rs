//! A sound card that only exists in a thread of the test. It treats orders for
//! its routes like the ALSA cards of a session manager, which also pass the
//! mute state of a route on to the node.

use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};
use std::io::Cursor;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pipewire::channel;
use pipewire::context::ContextRc;
use pipewire::loop_::Timeout;
use pipewire::main_loop::MainLoopRc;
use pipewire::node::Node;
use pipewire::permissions::PermissionFlags;
use pipewire::properties::{PropertiesBox, properties};
use pipewire::registry::GlobalObject;
use pipewire::spa::param::ParamType;
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Pod, Property, PropertyFlags, Value, ValueArray};
use pipewire::spa::sys as spa;
use pipewire::spa::utils::Id;
use pipewire::sys as pw;
use pipewire::types::ObjectType;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Port {
    pub port: i32,
    /// The route that the port uses.
    pub index: i32,
    pub input: bool,
    pub muted: bool,
}

type Change = Box<dyn FnOnce(&mut Vec<Port>) + Send>;

struct Hang {
    begins: mpsc::Sender<()>,
    /// It is over when this channel is closed.
    ends: mpsc::Receiver<()>,
}

enum Message {
    /// Pass the state of a port on to this node.
    Attach(i32, u32),
    /// Change the routes without being asked, and hang after that.
    Change(Change, Option<Hang>),
    Quit,
}

pub struct Card {
    pub id: u32,
    sender: channel::Sender<Message>,
    ports: Arc<Mutex<Vec<Port>>>,
    orders: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Card {
    pub fn new(socket: PathBuf, ports: &[Port]) -> Self {
        let ports = Arc::new(Mutex::new(ports.to_vec()));
        let orders = Arc::new(Mutex::new(Vec::new()));
        let (sender, receiver) = channel::channel();
        let (tell, id) = mpsc::channel();
        let (its_ports, its_orders) = (ports.clone(), orders.clone());
        let thread = thread::spawn(move || run(socket, its_ports, its_orders, receiver, &tell));
        let id = id
            .recv_timeout(Duration::from_secs(8))
            .expect("the card is there");
        Self {
            id,
            sender,
            ports,
            orders,
            thread: Some(thread),
        }
    }

    fn send(&self, message: Message) {
        assert!(self.sender.send(message).is_ok());
    }

    pub fn attach(&self, port: i32, node: u32) {
        self.send(Message::Attach(port, node));
    }

    pub fn change(&self, change: impl FnOnce(&mut Vec<Port>) + Send + 'static) {
        self.send(Message::Change(Box::new(change), None));
    }

    /// Hang until the result is dropped, beginning before this returns.
    pub fn hang_after(
        &self,
        change: impl FnOnce(&mut Vec<Port>) + Send + 'static,
    ) -> mpsc::Sender<()> {
        let (begins, begun) = mpsc::channel();
        let (hang, ends) = mpsc::channel();
        let ends = Hang { begins, ends };
        self.send(Message::Change(Box::new(change), Some(ends)));
        begun.recv().unwrap();
        hang
    }

    pub fn ports(&self) -> Vec<Port> {
        self.ports.lock().unwrap().clone()
    }

    /// The orders since the last call.
    pub fn orders(&self) -> Vec<String> {
        std::mem::take(&mut self.orders.lock().unwrap())
    }
}

impl Drop for Card {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Quit);
        let _ = self.thread.take().unwrap().join();
    }
}

/// What PipeWire knows of the card. Its address must not change.
#[repr(C)]
struct Device {
    interface: spa::spa_device,
    events: Cell<(*const spa::spa_device_events, *mut c_void)>,
    serial: Cell<u32>,
    ports: Arc<Mutex<Vec<Port>>>,
    orders: Arc<Mutex<Vec<String>>>,
    nodes: RefCell<Vec<(i32, Node)>>,
}

static METHODS: spa::spa_device_methods = spa::spa_device_methods {
    version: 0,
    add_listener: Some(add_listener),
    sync: Some(sync),
    enum_params: Some(enum_params),
    set_param: Some(set_param),
};

unsafe fn device<'a>(object: *mut c_void) -> &'a Device {
    // SAFETY: this is the pointer that `run` has given to PipeWire.
    unsafe { &*object.cast::<Device>() }
}

unsafe extern "C" fn add_listener(
    object: *mut c_void,
    listener: *mut spa::spa_hook,
    events: *const spa::spa_device_events,
    data: *mut c_void,
) -> c_int {
    let device = unsafe { device(object) };
    // There is only one, so it does not have to be a part of a list.
    unsafe { ptr::write_bytes(listener, 0, 1) };
    device.events.set((events, data));
    device.announce();
    0
}

unsafe extern "C" fn sync(object: *mut c_void, seq: c_int) -> c_int {
    let (events, data) = unsafe { device(object) }.events.get();
    unsafe { (*events).result.unwrap()(data, seq, 0, 0, ptr::null()) };
    0
}

unsafe extern "C" fn enum_params(
    object: *mut c_void,
    seq: c_int,
    id: u32,
    start: u32,
    count: u32,
    _filter: *const spa::spa_pod,
) -> c_int {
    let device = unsafe { device(object) };
    if id != spa::SPA_PARAM_Route {
        return -libc::ENOENT;
    }
    let ports = device.ports.lock().unwrap().clone();
    let ports = ports
        .iter()
        .enumerate()
        .skip(start as usize)
        .take(count as usize);
    for (index, port) in ports {
        let bytes = write(&route(port));
        let result = spa::spa_result_device_params {
            id,
            index: index as u32,
            next: index as u32 + 1,
            param: bytes.as_ptr().cast_mut().cast(),
        };
        let (events, data) = device.events.get();
        let type_ = spa::SPA_RESULT_TYPE_DEVICE_PARAMS;
        unsafe { (*events).result.unwrap()(data, seq, 0, type_, (&raw const result).cast()) };
    }
    0
}

unsafe extern "C" fn set_param(
    object: *mut c_void,
    id: u32,
    _flags: u32,
    param: *const spa::spa_pod,
) -> c_int {
    let device = unsafe { device(object) };
    if id != spa::SPA_PARAM_Route || param.is_null() {
        return -libc::ENOENT;
    }
    let route = unsafe { Pod::from_raw(param) }.as_object().unwrap();
    let property = |key| route.find_prop(Id(key)).map(|property| property.value());
    let port = property(spa::SPA_PARAM_ROUTE_device)
        .unwrap()
        .get_int()
        .unwrap();
    let index = property(spa::SPA_PARAM_ROUTE_index)
        .unwrap()
        .get_int()
        .unwrap();
    let save = property(spa::SPA_PARAM_ROUTE_save).is_some_and(|save| save.get_bool().unwrap());
    let props = property(spa::SPA_PARAM_ROUTE_props).and_then(|props| props.as_object().ok());
    let mute = props.and_then(|props| props.find_prop(Id(spa::SPA_PROP_mute)));
    let mute = mute.map(|mute| mute.value().get_bool().unwrap());
    let text = format!("route {index} of port {port}: muted={mute:?} save={save}");
    device.orders.lock().unwrap().push(text);
    device.change(|ports| {
        for known in ports.iter_mut().filter(|known| known.port == port) {
            // This is what makes an old number dangerous.
            known.index = index;
            known.muted = mute.unwrap_or(known.muted);
        }
    });
    0
}

impl Device {
    fn announce(&self) {
        let (events, data) = self.events.get();
        self.serial
            .set(self.serial.get() ^ spa::SPA_PARAM_INFO_SERIAL);
        let mut params = spa::spa_param_info {
            id: spa::SPA_PARAM_Route,
            flags: spa::SPA_PARAM_INFO_READWRITE | self.serial.get(),
            user: 0,
            seq: 0,
            padding: [0; 4],
        };
        let info = spa::spa_device_info {
            version: 0,
            change_mask: spa::SPA_DEVICE_CHANGE_MASK_PARAMS.into(),
            flags: 0,
            props: ptr::null(),
            params: &raw mut params,
            n_params: 1,
        };
        unsafe { (*events).info.unwrap()(data, &raw const info) };
    }

    fn change(&self, change: impl FnOnce(&mut Vec<Port>)) {
        let before = self.ports.lock().unwrap().clone();
        let mut after = before.clone();
        change(&mut after);
        self.ports.lock().unwrap().clone_from(&after);
        for port in after.iter().filter(|port| port.input) {
            let old = before.iter().find(|old| old.port == port.port);
            if old.is_none_or(|old| old.muted != port.muted) {
                self.pass_on(*port);
            }
        }
        if before != after {
            self.announce();
        }
    }

    fn pass_on(&self, port: Port) {
        let muted = [spa::SPA_PROP_mute, spa::SPA_PROP_softMute];
        let muted = muted.map(|key| (key, Value::Bool(port.muted)));
        let bytes = write(&object(
            spa::SPA_TYPE_OBJECT_Props,
            spa::SPA_PARAM_Props,
            &muted,
        ));
        for (_, node) in self
            .nodes
            .borrow()
            .iter()
            .filter(|(known, _)| *known == port.port)
        {
            node.set_param(ParamType::Props, 0, Pod::from_bytes(&bytes).unwrap());
        }
    }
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

fn write(value: &Value) -> Vec<u8> {
    PodSerializer::serialize(Cursor::new(Vec::new()), value)
        .unwrap()
        .0
        .into_inner()
}

/// The properties are in the same order as those of an ALSA card.
fn route(port: &Port) -> Value {
    let direction = if port.input {
        spa::SPA_DIRECTION_INPUT
    } else {
        spa::SPA_DIRECTION_OUTPUT
    };
    let positions = [spa::SPA_AUDIO_CHANNEL_FL, spa::SPA_AUDIO_CHANNEL_FR]
        .map(Id)
        .to_vec();
    // Without a volume, other programs do not take it for a control.
    let props = [
        (spa::SPA_PROP_mute, Value::Bool(port.muted)),
        (
            spa::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(vec![1.0; 2])),
        ),
        (
            spa::SPA_PROP_channelMap,
            Value::ValueArray(ValueArray::Id(positions)),
        ),
        (spa::SPA_PROP_softMute, Value::Bool(false)),
    ];
    let properties = [
        (spa::SPA_PARAM_ROUTE_index, Value::Int(port.index)),
        (spa::SPA_PARAM_ROUTE_direction, Value::Id(Id(direction))),
        (
            spa::SPA_PARAM_ROUTE_name,
            Value::String(format!("route-{}", port.index)),
        ),
        (spa::SPA_PARAM_ROUTE_device, Value::Int(port.port)),
        (
            spa::SPA_PARAM_ROUTE_props,
            object(spa::SPA_TYPE_OBJECT_Props, spa::SPA_PARAM_Route, &props),
        ),
        (spa::SPA_PARAM_ROUTE_save, Value::Bool(true)),
    ];
    object(
        spa::SPA_TYPE_OBJECT_ParamRoute,
        spa::SPA_PARAM_Route,
        &properties,
    )
}

fn run(
    socket: PathBuf,
    ports: Arc<Mutex<Vec<Port>>>,
    orders: Arc<Mutex<Vec<String>>>,
    receiver: channel::Receiver<Message>,
    tell: &mpsc::Sender<u32>,
) {
    pipewire::init();
    let main_loop = MainLoopRc::new(None).unwrap();
    let context = ContextRc::new(&main_loop, None).unwrap();
    let remote = properties! { "remote.name" => socket.to_str().unwrap() };
    let core = context.connect_rc(Some(remote)).unwrap();
    let registry = core.get_registry_rc().unwrap();
    let device = Rc::new(Device {
        interface: spa::spa_device {
            iface: spa::spa_interface {
                type_: spa::SPA_TYPE_INTERFACE_Device.as_ptr().cast(),
                version: spa::SPA_VERSION_DEVICE,
                cb: spa::spa_callbacks {
                    funcs: ptr::null(),
                    data: ptr::null_mut(),
                },
            },
        },
        events: Cell::new((ptr::null(), ptr::null_mut())),
        serial: Cell::new(0),
        ports,
        orders,
        nodes: RefCell::default(),
    });
    let address = Rc::as_ptr(&device).cast_mut();
    let props = properties! {
        "media.class" => "Audio/Device",
        "device.name" => "test_card",
        "device.description" => "The card",
    };
    // SAFETY: the device lives until this function returns, which is after the
    // connection has been closed.
    let proxy = unsafe {
        (*address).interface.iface.cb = spa::spa_callbacks {
            funcs: (&raw const METHODS).cast(),
            data: address.cast(),
        };
        pw::pw_core_export(
            core.as_raw_ptr(),
            spa::SPA_TYPE_INTERFACE_Device.as_ptr().cast(),
            props.dict().as_raw_ptr(),
            address.cast(),
            0,
        )
    };
    assert!(!proxy.is_null());
    let id = loop {
        main_loop
            .loop_()
            .iterate(Timeout::Finite(Duration::from_millis(100)));
        let id = unsafe { pw::pw_proxy_get_bound_id(proxy) };
        if id != spa::SPA_ID_INVALID {
            break id;
        }
    };
    tell.send(id).unwrap();

    let (its_device, its_loop) = (device.clone(), main_loop.clone());
    let _receiver = receiver.attach(main_loop.loop_(), move |message| match message {
        Message::Attach(port, id) => {
            let node = GlobalObject {
                id,
                permissions: PermissionFlags::empty(),
                type_: ObjectType::Node,
                version: 0,
                props: None::<PropertiesBox>,
            };
            its_device
                .nodes
                .borrow_mut()
                .push((port, registry.bind(&node).unwrap()));
        }
        Message::Change(change, hang) => {
            its_device.change(change);
            if let Some(hang) = hang {
                // What it has said so far still has to reach the server.
                core.sync(0).unwrap();
                its_loop.loop_().iterate(Timeout::None);
                hang.begins.send(()).unwrap();
                let _ = hang.ends.recv();
            }
        }
        Message::Quit => its_loop.quit(),
    });
    main_loop.run();
    device.nodes.borrow_mut().clear();
}
