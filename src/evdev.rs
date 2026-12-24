//! The few requests to input devices of Linux that Susku needs.

use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::mem::{offset_of, size_of};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use crate::keys;

pub const EV_SYN: u16 = 0;
pub const EV_KEY: u16 = 1;
/// The kernel had to drop events, because they were not read in time.
pub const SYN_DROPPED: u16 = 3;

const EVENT_SIZE: usize = size_of::<libc::input_event>();

pub struct Event {
    pub type_: u16,
    pub code: u16,
    pub value: i32,
}

/// One bit for each key. The kernel wants the length to be a multiple of 8.
#[derive(Clone, Copy, Debug)]
pub struct Keys([u8; keys::HIGHEST as usize / 8 + 1]);

impl Keys {
    fn none() -> Self {
        Self([0; keys::HIGHEST as usize / 8 + 1])
    }

    pub fn contains(&self, code: u16) -> bool {
        self.0
            .get(usize::from(code / 8))
            .is_some_and(|byte| byte >> (code % 8) & 1 == 1)
    }

    fn insert(&mut self, code: u16) {
        self.0[usize::from(code / 8)] |= 1 << (code % 8);
    }
}

fn request<T>(device: &File, request: libc::Ioctl, argument: *mut T) -> io::Result<()> {
    // SAFETY: every request below is made with the type that belongs to it.
    let result = unsafe { libc::ioctl(device.as_raw_fd(), request, argument) };
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Without waiting, neither now nor when reading from it.
pub fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

/// The keys that a device has. Fails for something that is no input device.
pub fn keys_of(device: &File) -> io::Result<Keys> {
    let mut keys = Keys::none();
    request(
        device,
        libc::_IOR::<Keys>(b'E'.into(), 0x20 + u32::from(EV_KEY)),
        &raw mut keys,
    )?;
    Ok(keys)
}

/// The keys that are down now. Events about keys that have not been read yet
/// are dropped, so whatever is read after this is newer.
pub fn keys_down(device: &File) -> io::Result<Keys> {
    let mut keys = Keys::none();
    request(device, libc::_IOR::<Keys>(b'E'.into(), 0x18), &raw mut keys)?;
    Ok(keys)
}

/// Do not wake up for anything but these keys, such as motion of a mouse.
pub fn listen_only_to(device: &File, codes: impl Iterator<Item = u16>) -> io::Result<()> {
    let mut types = [0; 8];
    types[usize::from(EV_KEY / 8)] = 1 << (EV_KEY % 8);
    let mut keys = Keys::none();
    codes.for_each(|code| keys.insert(code));
    // The entry of the first type stands for the types themselves.
    for (type_, bits) in [(EV_SYN, &types[..]), (EV_KEY, &keys.0[..])] {
        let mut mask = libc::input_mask {
            type_: type_.into(),
            codes_size: bits.len() as u32,
            codes_ptr: bits.as_ptr().addr() as u64,
        };
        request(
            device,
            libc::_IOW::<libc::input_mask>(b'E'.into(), 0x93),
            &raw mut mask,
        )?;
    }
    Ok(())
}

/// Some events, or none if there are none at the moment.
pub fn read(mut device: &File) -> io::Result<Vec<Event>> {
    let mut buffer = [0; 64 * EVENT_SIZE];
    match device.read(&mut buffer) {
        Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
        Ok(length) => Ok(buffer[..length].as_chunks().0.iter().map(event).collect()),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

fn event(bytes: &[u8; EVENT_SIZE]) -> Event {
    fn field<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
        std::array::from_fn(|index| bytes[offset + index])
    }

    Event {
        type_: u16::from_ne_bytes(field(bytes, offset_of!(libc::input_event, type_))),
        code: u16::from_ne_bytes(field(bytes, offset_of!(libc::input_event, code))),
        value: i32::from_ne_bytes(field(bytes, offset_of!(libc::input_event, value))),
    }
}
