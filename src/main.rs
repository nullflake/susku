//! The commands that the user and systemd run.

use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread::sleep;
use std::time::Duration;

use susku::config::Config;
use susku::error::{Context, Error, Result, fail};
use susku::status::{Sound, Status};
use susku::{control, daemon, detect};

const USAGE: &str = "\
Usage: susku <command>

  status                Show the microphones and the buttons
      --json            Print this as JSON
      --follow          Print every change of the state, or of the JSON
  mute, unmute, toggle  Change the state until a button is used
  run                   Run the service
  mute-all              Mute every microphone once, without the service
  detect                Show which buttons are pressed, for the configuration
  check                 Check the configuration
  help, version         Show this text or the version

The configuration is $SUSKU_CONFIG or ~/.config/susku/config.toml.";

/// Print without failing if the reader closes the pipe.
macro_rules! say {
    ($($argument:tt)*) => {{
        let _ = writeln!(io::stdout(), $($argument)*);
    }};
}

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match execute(&arguments) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            daemon::log(format_args!("susku: {error}"));
            ExitCode::FAILURE
        }
    }
}

/// Return whether everything is as it should be.
fn execute(arguments: &[&str]) -> Result<bool> {
    let Some((command, rest)) = arguments.split_first() else {
        daemon::log(USAGE);
        return Ok(false);
    };
    if *command == "help" || arguments.iter().any(|a| ["-h", "--help"].contains(a)) {
        say!("{USAGE}");
        return Ok(true);
    }
    match (*command, rest) {
        ("version" | "-V" | "--version", _) => {
            say!("susku {}", env!("CARGO_PKG_VERSION"));
            Ok(true)
        }
        ("status", options) => {
            if let Some(unknown) = options.iter().find(|o| !["--json", "--follow"].contains(o)) {
                return fail(format!("Unknown option: {unknown}\n\n{USAGE}"));
            }
            let json = options.contains(&"--json");
            if options.contains(&"--follow") {
                follow(json)
            } else {
                status(json)
            }
        }
        ("mute" | "unmute" | "toggle", []) => change(command),
        ("run", []) => daemon::run(&load()?, &runtime_directory()?).map(|()| true),
        ("mute-all", []) => daemon::mute_all().map(|()| true),
        ("detect", []) => find_buttons().map(|()| true),
        ("check", []) => load().map(|_| {
            say!("The configuration is valid");
            true
        }),
        ("mute" | "unmute" | "toggle" | "run" | "mute-all" | "detect" | "check", _) => {
            fail(format!("{command} takes no arguments\n\n{USAGE}"))
        }
        _ => fail(format!("Unknown command: {command}\n\n{USAGE}")),
    }
}

/// A directory from the environment. The specification ignores relative ones.
fn directory(variable: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os(variable)?);
    path.is_absolute().then_some(path)
}

fn runtime_directory() -> Result<PathBuf> {
    let directory = directory("XDG_RUNTIME_DIR");
    let directory = directory.ok_or_else(|| Error("XDG_RUNTIME_DIR is not set".into()))?;
    Ok(directory.join("susku"))
}

fn load() -> Result<Config> {
    let usual = || {
        let home = || Some(directory("HOME")?.join(".config"));
        Some(
            directory("XDG_CONFIG_HOME")
                .or_else(home)?
                .join("susku/config.toml"),
        )
    };
    let path = env::var_os("SUSKU_CONFIG")
        .map(PathBuf::from)
        .or_else(usual);
    Config::load(&path.ok_or_else(|| Error("The home directory is unknown".into()))?)
}

fn parse(answer: &str) -> Result<Status> {
    serde_json::from_str(answer).context("The answer of the service is not valid")
}

fn ask(request: &str) -> Result<String> {
    let mut answers = control::ask(&runtime_directory()?, request)?;
    answers
        .next()
        .unwrap_or_else(|| fail("The service does not answer"))
}

fn name(state: Sound) -> &'static str {
    match state {
        Sound::Muted => "muted",
        Sound::Open => "open",
        Sound::Unknown => "unknown",
    }
}

fn status(json: bool) -> Result<bool> {
    let answer = ask("status")?;
    let status = parse(&answer)?;
    if json {
        say!("{answer}");
        return Ok(status.state != Sound::Unknown);
    }
    let manually = if status.manual { " (manually)" } else { "" };
    say!("Microphones: {}{manually}", name(status.state));
    for microphone in &status.microphones {
        let state = match microphone.muted {
            Some(true) => Sound::Muted,
            Some(false) => Sound::Open,
            None => Sound::Unknown,
        };
        let default = if microphone.default { ", default" } else { "" };
        say!("  {}: {}{default}", microphone.description, name(state));
    }
    say!("Buttons:");
    for button in &status.buttons {
        let action = button.action.name();
        let state = match (button.connected, button.held) {
            (false, _) => ", not connected",
            (true, true) => ", held",
            (true, false) => "",
        };
        say!(
            "  {} on {}: {action}{state}",
            button.key,
            button.device.display()
        );
    }
    Ok(status.state != Sound::Unknown)
}

/// Print changes until the reader closes the pipe, also while there is no
/// service, such as during a restart.
fn follow(json: bool) -> Result<bool> {
    let directory = runtime_directory()?;
    let mut last = None;
    loop {
        let answers = control::ask(&directory, "follow").into_iter().flatten();
        // Nothing is known when the service has gone.
        let nothing = || Ok(serde_json::to_string(&Status::default()).unwrap_or_default());
        for answer in answers.chain(std::iter::once_with(nothing)) {
            let Ok(answer) = answer else {
                continue;
            };
            let shown = if json {
                answer
            } else {
                name(parse(&answer)?.state).into()
            };
            if last.as_ref() != Some(&shown) {
                if writeln!(io::stdout(), "{shown}").is_err() {
                    return Ok(true);
                }
                last = Some(shown);
            }
        }
        sleep(Duration::from_secs(1));
    }
}

fn change(command: &str) -> Result<bool> {
    let status = parse(&ask(command)?)?;
    let state = name(status.state);
    if status.microphones.is_empty() && status.state == Sound::Muted {
        say!("There is no microphone");
    } else {
        say!("Microphones: {state}");
    }
    Ok(match command {
        "mute" => status.state == Sound::Muted,
        "unmute" => status.state == Sound::Open,
        _ => status.state != Sound::Unknown,
    })
}

fn find_buttons() -> Result<()> {
    let begin = |refused| {
        if refused > 0 {
            daemon::log(format_args!("{refused} devices can only be read by root"));
        }
        daemon::log("Press the button. Ctrl+C ends this.");
    };
    detect::detect(Path::new(detect::DEVICES), begin, |device, code| {
        writeln!(io::stdout(), "\n{}", detect::describe(device, code)).is_ok()
    })
}
