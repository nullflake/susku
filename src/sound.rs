//! Keeps up a connection to the sound server.

use std::mem;
use std::os::fd::BorrowedFd;
use std::time::Duration;

use crate::connection::Connection;
use crate::engine::{Engine, Time};
use crate::error::{Result, fail};
use crate::mixer::Mixer;

/// The time between attempts to connect.
const RETRY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct Sound {
    mixer: Option<Mixer<Connection>>,
    /// The earliest moment for the next attempt.
    due: Time,
    /// The log says that there is no connection.
    missing: bool,
    messages: Vec<String>,
}

impl Sound {
    pub fn is_connected(&self) -> bool {
        self.mixer.is_some()
    }

    /// Whether everything is known and carried out.
    pub fn is_idle(&self) -> bool {
        self.mixer.as_ref().is_some_and(Mixer::is_idle)
    }

    /// Whether every source has been announced.
    pub fn is_listed(&self) -> bool {
        self.mixer.as_ref().is_some_and(Mixer::is_listed)
    }

    /// Whether this source is known to let nothing through.
    pub fn is_silent(&self, id: u32) -> bool {
        self.mixer.as_ref().is_some_and(|mixer| mixer.is_silent(id))
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.mixer.as_ref().map(|mixer| mixer.server.fd())
    }

    pub fn deadline(&self, engine: &Engine) -> Option<Time> {
        match &self.mixer {
            Some(mixer) => mixer.deadline(engine),
            None => Some(self.due),
        }
    }

    /// Messages for the log since the last call.
    pub fn take_messages(&mut self) -> Vec<String> {
        mem::take(&mut self.messages)
    }

    /// Pass everything on, in both directions, without waiting.
    pub fn update(&mut self, engine: &mut Engine, now: Time) {
        if self.mixer.is_none() && self.due <= now {
            self.connect(now);
        }
        let Some(mixer) = &mut self.mixer else {
            return;
        };
        if let Err(error) = exchange(mixer, engine, now) {
            self.messages.push(error.0);
            self.missing = true;
            self.mixer = None;
            engine.disconnect();
            if self.due <= now {
                self.connect(now);
            }
        }
    }

    fn connect(&mut self, now: Time) {
        self.due = now + RETRY;
        match Connection::open() {
            Ok(connection) => {
                self.mixer = Some(Mixer::new(connection, now));
                if mem::take(&mut self.missing) {
                    self.messages.push("Connected to PipeWire".into());
                }
            }
            Err(error) => {
                if !mem::replace(&mut self.missing, true) {
                    self.messages.push(error.0);
                }
            }
        }
    }
}

fn exchange(mixer: &mut Mixer<Connection>, engine: &mut Engine, now: Time) -> Result<()> {
    mixer.flush(engine, now);
    for event in mixer.server.exchange()? {
        mixer.handle(event, engine, now);
    }
    mixer.flush(engine, now);
    if mixer
        .deadline(engine)
        .is_some_and(|deadline| deadline <= now)
    {
        return fail("PipeWire does not answer");
    }
    Ok(())
}
