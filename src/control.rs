//! The socket through which programs ask about the service and command it.
//!
//! A program sends one line, such as `mute`, and gets the status as a line of
//! JSON. After `follow`, it gets another one whenever the status changes.

use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::Duration;

use crate::engine::{Command, Time};
use crate::error::{Context, Error, Result, fail};
use crate::status::Status;
use crate::wait::{POLLIN, POLLOUT, interest, pollfd};

const SOCKET: &str = "control";
const LONGEST_REQUEST: usize = 64;
/// If there are more, the oldest one has to go.
const MOST_CLIENTS: usize = 32;

/// How long an answer can wait for the microphones to do what they have been
/// told, and how long a change can wait to be told together with the next one.
const PATIENCE: Duration = Duration::from_secs(1);
const PAUSE: Duration = Duration::from_millis(100);

pub struct Control {
    listener: UnixListener,
    clients: Vec<Client>,
    /// Held as long as this exists, so that there is only one service.
    _lock: File,
}

struct Client {
    stream: UnixStream,
    stage: Stage,
    /// What it has not taken yet.
    outgoing: Vec<u8>,
}

enum Stage {
    /// It has sent this much of a request.
    Asking(Vec<u8>),
    /// It gets an answer at this time at the latest.
    Waiting(Time),
    /// It has been told this, and hears of a change at this time at the latest.
    Following {
        told: Option<Status>,
        due: Option<Time>,
    },
    /// Nothing follows what it has not taken yet.
    Leaving,
}

impl Control {
    pub fn new(directory: &Path) -> Result<Self> {
        let failed = || format!("Cannot use {}", directory.display());
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .context(failed())?;
        let lock = File::create(directory.join("lock")).context(failed())?;
        match lock.try_lock() {
            Err(TryLockError::WouldBlock) => return fail("Susku is running already"),
            Err(TryLockError::Error(error)) => return Err(error).context(failed()),
            Ok(()) => {}
        }
        let path = directory.join(SOCKET);
        // It is still there if the last service has been killed.
        match fs::remove_file(&path) {
            Err(error) if error.kind() != ErrorKind::NotFound => {
                return Err(error).context(failed());
            }
            _ => {}
        }
        let listener = UnixListener::bind(&path).context(failed())?;
        listener.set_nonblocking(true).context(failed())?;
        Ok(Self {
            listener,
            clients: Vec::new(),
            _lock: lock,
        })
    }

    /// What to wait for.
    pub fn interests(&self) -> impl Iterator<Item = pollfd> {
        let clients = self.clients.iter().filter_map(|client| {
            let reads = matches!(client.stage, Stage::Asking(_) | Stage::Following { .. });
            let events = if reads { POLLIN } else { 0 };
            let events = events
                | if client.outgoing.is_empty() {
                    0
                } else {
                    POLLOUT
                };
            // Without any, it would still wake up for a client that has gone.
            (events != 0).then(|| interest(client.stream.as_fd(), events))
        });
        [interest(self.listener.as_fd(), POLLIN)]
            .into_iter()
            .chain(clients)
    }

    pub fn deadline(&self) -> Option<Time> {
        let due = |client: &Client| match client.stage {
            Stage::Waiting(due) => Some(due),
            Stage::Following { due, .. } => due,
            _ => None,
        };
        self.clients.iter().filter_map(due).min()
    }

    /// Read what there is, without waiting.
    pub fn read(&mut self, now: Time) -> Result<Vec<Command>> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if self.clients.len() == MOST_CLIENTS {
                        self.clients.remove(0);
                    }
                    let stage = Stage::Asking(Vec::new());
                    if stream.set_nonblocking(true).is_ok() {
                        self.clients.push(Client {
                            stream,
                            stage,
                            outgoing: Vec::new(),
                        });
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error).context("Cannot accept connections"),
            }
        }
        let mut commands = Vec::new();
        self.clients
            .retain_mut(|client| client.read(now, &mut commands).is_ok());
        Ok(commands)
    }

    /// Tell everyone who waits for it. A status is `settled` if the microphones
    /// are as they should be.
    pub fn tell(&mut self, status: &Status, settled: bool, now: Time) {
        self.clients
            .retain_mut(|client| client.tell(status, settled, now).is_ok());
    }
}

fn line(status: &Status) -> Vec<u8> {
    let mut line = serde_json::to_vec(status).expect("a status is always valid JSON");
    line.push(b'\n');
    line
}

/// An error means that the client is done.
impl Client {
    fn read(&mut self, now: Time, commands: &mut Vec<Command>) -> io::Result<()> {
        let mut buffer = [0; 256];
        while let Stage::Asking(_) | Stage::Following { .. } = self.stage {
            let length = match self.stream.read(&mut buffer) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(length) => length,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            };
            let Stage::Asking(request) = &mut self.stage else {
                continue;
            };
            request.extend(&buffer[..length]);
            let end = request.iter().position(|byte| *byte == b'\n');
            if let Some(end) = end {
                let request = request[..end].to_vec();
                self.begin(&request, now, commands);
            } else if request.len() > LONGEST_REQUEST {
                self.begin(b"", now, commands);
            }
        }
        Ok(())
    }

    fn begin(&mut self, request: &[u8], now: Time, commands: &mut Vec<Command>) {
        self.stage = Stage::Waiting(now + PATIENCE);
        match request {
            b"status" => {}
            b"mute" => commands.push(Command::Mute),
            b"unmute" => commands.push(Command::Unmute),
            b"toggle" => commands.push(Command::Toggle),
            b"follow" => {
                self.stage = Stage::Following {
                    told: None,
                    due: Some(now + PATIENCE),
                }
            }
            _ => {
                self.stage = Stage::Leaving;
                self.outgoing = b"{\"error\":\"unknown request\"}\n".to_vec();
            }
        }
    }

    fn tell(&mut self, status: &Status, settled: bool, now: Time) -> io::Result<()> {
        self.write()?;
        match &mut self.stage {
            Stage::Waiting(due) if settled || *due <= now => {
                self.outgoing = line(status);
                self.stage = Stage::Leaving;
            }
            Stage::Following { told, due } if told.as_ref() != Some(status) => {
                let due = *due.get_or_insert(now + PAUSE);
                // Someone who is slow gets the latest one, and not all of them.
                if (settled || due <= now) && self.outgoing.is_empty() {
                    self.outgoing = line(status);
                    self.stage = Stage::Following {
                        told: Some(status.clone()),
                        due: None,
                    };
                }
            }
            Stage::Following { due, .. } => *due = None,
            _ => {}
        }
        self.write()?;
        match self.stage {
            Stage::Leaving if self.outgoing.is_empty() => Err(ErrorKind::UnexpectedEof.into()),
            _ => Ok(()),
        }
    }

    fn write(&mut self) -> io::Result<()> {
        while !self.outgoing.is_empty() {
            match self.stream.write(&self.outgoing) {
                Ok(length) => drop(self.outgoing.drain(..length)),
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// Send a request to the service. The result yields its answers.
pub fn ask(
    directory: &Path,
    request: &str,
) -> Result<impl Iterator<Item = Result<String>> + use<>> {
    let missing = |_| Error("Susku is not running".into());
    let mut stream = UnixStream::connect(directory.join(SOCKET)).map_err(missing)?;
    let sent = stream.write_all(format!("{request}\n").as_bytes());
    sent.context("The service does not listen")?;
    let lines = BufReader::new(stream).lines();
    Ok(lines.map(|line| line.context("The service does not answer")))
}
