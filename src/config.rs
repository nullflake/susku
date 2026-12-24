//! The configuration, a TOML file.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize};

use crate::error::{Context, Error, Result, fail};
use crate::keys;

/// Long enough for any use, and far from overflowing a clock.
const LONGEST_RELEASE_DELAY_MS: u32 = 10_000;
const LONGEST_HOLD_LIMIT_SECONDS: u32 = 86_400;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    /// How long the microphones stay open after the last button is released.
    pub release_delay_ms: u32,
    /// How long a button can keep them open, or zero for no limit.
    pub hold_limit_seconds: u32,
    pub buttons: Vec<Button>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Button {
    /// The device that has the button, below `/dev/input`.
    pub device: PathBuf,
    #[serde(deserialize_with = "key")]
    pub key: u16,
    #[serde(default)]
    pub action: Action,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// Open the microphones while it is held.
    #[default]
    Talk,
    /// Mute them while it is held, whatever else would open them.
    Mute,
    /// Open or mute them until the next change.
    Toggle,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Talk => "talk",
            Self::Mute => "mute",
            Self::Toggle => "toggle",
        }
    }
}

/// A name such as `BTN_EXTRA`, or a number.
fn key<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<u16, D::Error> {
    struct Key;

    impl Visitor<'_> for Key {
        type Value = u16;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(
                f,
                "the name of a key or a number from 1 to {}",
                keys::HIGHEST
            )
        }

        fn visit_str<E: de::Error>(self, name: &str) -> std::result::Result<u16, E> {
            keys::code(name).ok_or_else(|| E::custom(format!("there is no key called {name:?}")))
        }

        fn visit_i64<E: de::Error>(self, number: i64) -> std::result::Result<u16, E> {
            match u16::try_from(number) {
                Ok(code @ 1..=keys::HIGHEST) => Ok(code),
                _ => Err(E::invalid_value(de::Unexpected::Signed(number), &self)),
            }
        }
    }

    deserializer.deserialize_any(Key)
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .context(format!("Cannot read the configuration {}", path.display()))?;
        Self::parse(&text)
            .map_err(|error| Error(format!("In the configuration {}: {error}", path.display())))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text).map_err(|error| Error(error.to_string()))?;
        if config.release_delay_ms > LONGEST_RELEASE_DELAY_MS {
            return fail(format!(
                "releaseDelayMs is at most {LONGEST_RELEASE_DELAY_MS}"
            ));
        }
        if config.hold_limit_seconds > LONGEST_HOLD_LIMIT_SECONDS {
            return fail(format!(
                "holdLimitSeconds is at most {LONGEST_HOLD_LIMIT_SECONDS}"
            ));
        }
        for (index, button) in config.buttons.iter().enumerate() {
            let device = button.device.to_str().unwrap_or_default();
            let inside = device.strip_prefix("/dev/input/").unwrap_or_default();
            if inside
                .split('/')
                .any(|part| ["", ".", ".."].contains(&part))
            {
                return fail(format!(
                    "{device:?} is not the path of a device in /dev/input"
                ));
            }
            let earlier = &config.buttons[..index];
            if earlier
                .iter()
                .any(|b| (&b.device, b.key) == (&button.device, button.key))
            {
                return fail(format!(
                    "{} of {device} is set twice",
                    keys::label(button.key)
                ));
            }
        }
        Ok(config)
    }

    pub fn release_delay(&self) -> Duration {
        Duration::from_millis(self.release_delay_ms.into())
    }

    pub fn hold_limit(&self) -> Option<Duration> {
        let seconds = u64::from(self.hold_limit_seconds);
        (seconds > 0).then(|| Duration::from_secs(seconds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUSE: &str = "/dev/input/by-id/usb-Logitech_G502-event-mouse";

    fn problem(text: &str) -> String {
        Config::parse(text).expect_err(text).0
    }

    #[test]
    fn everything_but_device_and_key_has_a_default() {
        let config = Config::parse(&format!("[[buttons]]\ndevice = \"{MOUSE}\"\nkey = 276\n"));
        let button = Button {
            device: MOUSE.into(),
            key: 276,
            action: Action::Talk,
        };
        let expected = Config {
            buttons: vec![button],
            ..Config::default()
        };
        assert_eq!(config, Ok(expected.clone()));
        assert_eq!(expected.release_delay(), Duration::ZERO);
        assert_eq!(expected.hold_limit(), None);
        assert_eq!(Config::parse(""), Ok(Config::default()));
    }

    #[test]
    fn reads_every_setting() {
        let config = Config::parse(
            r#"
            releaseDelayMs = 250
            holdLimitSeconds = 120

            [[buttons]]
            device = "/dev/input/event3"
            key = "BTN_EXTRA"
            action = "talk"

            [[buttons]]
            device = "/dev/input/event3"
            key = "BTN_SIDE"
            action = "mute"

            [[buttons]]
            device = "/dev/input/event4"
            key = 276
            action = "toggle"
            "#,
        )
        .unwrap();
        assert_eq!(config.release_delay(), Duration::from_millis(250));
        assert_eq!(config.hold_limit(), Some(Duration::from_secs(120)));
        let buttons: Vec<_> = config.buttons.iter().map(|b| (b.key, b.action)).collect();
        assert_eq!(
            buttons,
            [
                (276, Action::Talk),
                (275, Action::Mute),
                (276, Action::Toggle)
            ]
        );
        assert_eq!(config.buttons[2].device, Path::new("/dev/input/event4"));
    }

    #[test]
    fn names_what_is_wrong() {
        let button = |rest: &str| format!("[[buttons]]\ndevice = \"{MOUSE}\"\n{rest}\n");
        for (text, expected) in [
            (
                button("key = \"BTN_EXTA\""),
                "there is no key called \"BTN_EXTA\"",
            ),
            (button("key = 0"), "a number from 1 to 767"),
            (button("key = 768"), "a number from 1 to 767"),
            (button("key = -276"), "a number from 1 to 767"),
            (button("key = 65812"), "a number from 1 to 767"),
            (button("key = 276.0"), "a number from 1 to 767"),
            (button("key = true"), "the name of a key"),
            (button("action = \"talk\""), "missing field `key`"),
            (
                button("key = 276\naction = \"Talk\""),
                "unknown variant `Talk`",
            ),
            (button("key = 276\nbutton = 1"), "unknown field `button`"),
            ("[[buttons]]\nkey = 276".into(), "missing field `device`"),
            (
                "release_delay_ms = 5".into(),
                "unknown field `release_delay_ms`",
            ),
            ("releaseDelayMs = -1".into(), "releaseDelayMs"),
            (
                "releaseDelayMs = 10001".into(),
                "releaseDelayMs is at most 10000",
            ),
            (
                "holdLimitSeconds = 86401".into(),
                "holdLimitSeconds is at most 86400",
            ),
            ("releaseDelayMs = ".into(), "releaseDelayMs"),
        ] {
            assert!(
                problem(&text).contains(expected),
                "{text}: {}",
                problem(&text)
            );
        }
        assert!(Config::parse("releaseDelayMs = 10000\nholdLimitSeconds = 86400").is_ok());
        assert!(Config::parse(&button("key = 1")).is_ok());
        assert!(Config::parse(&button("key = 767")).is_ok());
    }

    #[test]
    fn a_device_is_a_file_in_dev_input() {
        for path in [
            "",
            "event3",
            "/dev/input",
            "/dev/input/",
            "/dev/inputs/event3",
            "/dev/input//event3",
            "/dev/input/./event3",
            "/dev/input/../sda",
            "/dev/input/by-id/../../sda",
            "/dev/input/by-id/",
            "/home/alice/event3",
        ] {
            let text = format!("[[buttons]]\ndevice = \"{path}\"\nkey = 1");
            assert!(
                problem(&text).contains("is not the path of a device"),
                "{path}"
            );
        }
    }

    #[test]
    fn a_button_has_one_action() {
        let button = |device: &str, key: &str, action: &str| {
            format!(
                "[[buttons]]\ndevice = \"/dev/input/{device}\"\nkey = {key}\naction = \"{action}\"\n"
            )
        };
        let twice = button("event3", "276", "talk") + &button("event3", "\"BTN_EXTRA\"", "mute");
        assert!(problem(&twice).contains("BTN_EXTRA of /dev/input/event3 is set twice"));
        let two_devices = button("event3", "276", "talk") + &button("event4", "276", "talk");
        assert!(Config::parse(&two_devices).is_ok());
        let two_keys = button("event3", "276", "talk") + &button("event3", "275", "talk");
        assert!(Config::parse(&two_keys).is_ok());
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let problem = Config::load(Path::new("/nonexistent/susku.toml"))
            .unwrap_err()
            .0;
        assert!(
            problem.starts_with("Cannot read the configuration /nonexistent/susku.toml: No such")
        );
    }
}
