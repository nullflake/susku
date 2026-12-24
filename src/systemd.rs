//! Messages to systemd, if it has started this program.

use std::env;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::process;
use std::time::Duration;

use crate::engine::Time;

#[derive(Default)]
pub struct Systemd {
    socket: Option<(UnixDatagram, SocketAddr)>,
    /// It wants to hear from a working service this often.
    interval: Option<Duration>,
    due: Time,
}

impl Systemd {
    pub fn new() -> Self {
        let address = env::var_os("NOTIFY_SOCKET").and_then(|name| {
            match name.as_bytes().strip_prefix(b"@") {
                Some(name) => SocketAddr::from_abstract_name(name).ok(),
                None => SocketAddr::from_pathname(name).ok(),
            }
        });
        let number = |name| env::var(name).ok()?.parse::<u64>().ok();
        let ours = number("WATCHDOG_PID").is_none_or(|pid| pid == u64::from(process::id()));
        let interval = number("WATCHDOG_USEC").filter(|time| ours && *time > 0);
        Self {
            socket: address.and_then(|address| Some((UnixDatagram::unbound().ok()?, address))),
            // Twice as often as necessary.
            interval: interval.map(|time| Duration::from_micros(time) / 2),
            due: Time::ZERO,
        }
    }

    fn tell(&self, message: &str) {
        if let Some((socket, address)) = &self.socket {
            // Without an answer to that, there is nothing to be done about it.
            let _ = socket.send_to_addr(message.as_bytes(), address);
        }
    }

    pub fn ready(&self) {
        self.tell("READY=1");
    }

    pub fn stopping(&self) {
        self.tell("STOPPING=1");
    }

    pub fn deadline(&self) -> Option<Time> {
        self.interval.map(|_| self.due)
    }

    /// Say that everything works, if it is time to do so.
    pub fn update(&mut self, now: Time) {
        if let Some(interval) = self.interval
            && self.due <= now
        {
            self.due = now + interval;
            self.tell("WATCHDOG=1");
        }
    }
}
