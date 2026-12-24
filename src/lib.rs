//! Push-to-talk that keeps every microphone muted until a button is held.

pub mod config;
pub mod connection;
pub mod control;
pub mod daemon;
pub mod detect;
pub mod engine;
pub mod error;
pub mod evdev;
pub mod input;
pub mod keys;
pub mod mixer;
pub mod sound;
pub mod status;
pub mod systemd;
pub mod wait;
