//! The service: connects the buttons, the sound server and the programs that
//! ask for something with the engine.

use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::control::Control;
use crate::engine::{Engine, Time};
use crate::error::{Result, fail};
use crate::input::{Change, Inputs};
use crate::sound::Sound;
use crate::status::Status;
use crate::systemd::Systemd;
use crate::wait::{POLLIN, Signals, interest, wait};

/// The start of the service lasts until the microphones are known to be muted,
/// but not longer than this.
const LONGEST_START: Duration = Duration::from_secs(2);
/// The time to mute the microphones at the end.
const LONGEST_STOP: Duration = Duration::from_millis(500);
/// The time to mute them without the service.
const LONGEST_MUTE: Duration = Duration::from_secs(2);
/// Nothing has to change for this long, because PipeWire can say that it is
/// done before the session manager has told everything.
const CALM: Duration = Duration::from_millis(50);

/// Unlike `eprintln`, this cannot end the program.
pub fn log(message: impl std::fmt::Display) {
    let _ = writeln!(io::stderr(), "{message}");
}

struct Daemon<'a> {
    config: &'a Config,
    engine: Engine,
    inputs: Inputs,
    sound: Sound,
    control: Control,
    systemd: Systemd,
    signals: Signals,
    clock: Instant,
    ready: bool,
    /// The time to end, with or without success.
    end: Option<Time>,
}

/// Keep the microphones muted until a signal arrives. `directory` is for the
/// socket.
pub fn run(config: &Config, directory: &Path) -> Result<()> {
    let signals = Signals::new()?;
    let mut daemon = Daemon {
        config,
        engine: Engine::new(config),
        inputs: Inputs::new(config),
        sound: Sound::default(),
        control: Control::new(directory)?,
        systemd: Systemd::new(),
        signals,
        clock: Instant::now(),
        ready: false,
        end: None,
    };
    loop {
        let now = daemon.clock.elapsed();
        daemon.update(now)?;
        if let Some(end) = daemon.end {
            if daemon.is_settled() || !daemon.sound.is_connected() {
                return Ok(());
            } else if end <= now {
                return fail("Some microphones may still be open");
            }
        }
        daemon.wait()?;
    }
}

impl Daemon<'_> {
    /// Whether every microphone is known to be as it should be.
    fn is_settled(&self) -> bool {
        self.sound.is_idle() && self.engine.settled()
    }

    fn update(&mut self, now: Time) -> Result<()> {
        if self.signals.arrived() && self.end.is_none() {
            self.systemd.stopping();
            self.engine.stop(now);
            self.end = Some(now + LONGEST_STOP);
        }
        for change in self.inputs.update(now) {
            match change {
                Change::Press(button) => self.engine.press(button, now),
                Change::Release(button) => self.engine.release(button, now),
                Change::Lose(button) => self.engine.lose(button, now),
            }
        }
        for command in self.control.read(now)? {
            self.engine.command(command, now);
        }
        self.engine.tick(now);
        self.sound.update(&mut self.engine, now);

        let status = Status::new(self.config, &self.engine, &self.inputs, &self.sound);
        let settled = self.is_settled() || !self.sound.is_connected();
        self.control.tell(&status, settled, now);
        if !self.ready && (settled || now >= LONGEST_START) {
            self.ready = true;
            self.systemd.ready();
        }
        self.systemd.update(now);

        let messages = self.inputs.take_messages().into_iter();
        let messages = messages.chain(self.sound.take_messages());
        messages.chain(self.engine.take_complaints()).for_each(log);
        Ok(())
    }

    fn wait(&self) -> Result<()> {
        let start = (!self.ready).then_some(LONGEST_START);
        let deadlines = [
            self.engine.deadline(),
            self.inputs.deadline(),
            self.sound.deadline(&self.engine),
            self.control.deadline(),
            self.systemd.deadline(),
            start,
            self.end,
        ];
        let next = deadlines.into_iter().flatten().min();
        let own = [Some(self.signals.fd()), self.sound.fd()]
            .into_iter()
            .flatten();
        let fds = own.chain(self.inputs.fds()).map(|fd| interest(fd, POLLIN));
        let fds = fds.chain(self.control.interests()).collect();
        wait(
            fds,
            next.map(|next| next.saturating_sub(self.clock.elapsed())),
        )
    }
}

/// Mute every microphone once. Without PipeWire, there is nothing to mute.
pub fn mute_all() -> Result<()> {
    let mut engine = Engine::new(&Config::default());
    let mut sound = Sound::default();
    let clock = Instant::now();
    let mut done = None;
    loop {
        let now = clock.elapsed();
        engine.tick(now);
        sound.update(&mut engine, now);
        let settled = sound.is_idle() && engine.settled();
        done = settled.then(|| done.unwrap_or(now + CALM));
        if !sound.is_connected() || done.is_some_and(|done| done <= now) {
            return Ok(());
        } else if now >= LONGEST_MUTE {
            return fail("Some microphones may still be open");
        }
        let deadlines = [
            engine.deadline(),
            sound.deadline(&engine),
            done,
            Some(LONGEST_MUTE),
        ];
        let next = deadlines.into_iter().flatten().min();
        let fds = sound
            .fd()
            .map(|fd| interest(fd, POLLIN))
            .into_iter()
            .collect();
        wait(fds, next.map(|next| next.saturating_sub(clock.elapsed())))?;
    }
}
