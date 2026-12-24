//! What Susku tells about itself.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{Action, Config};
use crate::engine::{Engine, Microphone};
use crate::input::Inputs;
use crate::{keys, sound};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Sound {
    Muted,
    /// At least one microphone is not muted.
    Open,
    /// Such as without a connection to PipeWire.
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Status {
    pub state: Sound,
    /// A command, a toggle button or another program decides, and not a button
    /// that is held.
    pub manual: bool,
    pub microphones: Vec<Microphone>,
    pub buttons: Vec<Button>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Button {
    pub device: PathBuf,
    pub key: String,
    pub action: Action,
    pub connected: bool,
    pub held: bool,
}

impl Status {
    pub fn new(config: &Config, engine: &Engine, inputs: &Inputs, sound: &sound::Sound) -> Self {
        let microphones = engine.microphones(|id| sound.is_silent(id));
        let any = |state| {
            microphones
                .iter()
                .any(|microphone| microphone.muted == state)
        };
        let state = if any(Some(false)) {
            Sound::Open
        } else if any(None) || !sound.is_listed() {
            Sound::Unknown
        } else {
            Sound::Muted
        };
        let buttons = config
            .buttons
            .iter()
            .enumerate()
            .map(|(number, button)| Button {
                device: button.device.clone(),
                key: keys::label(button.key),
                action: button.action,
                connected: inputs.is_connected(number),
                held: engine.is_held(number),
            });
        Self {
            state,
            manual: engine.manual(),
            buttons: buttons.collect(),
            microphones,
        }
    }
}
