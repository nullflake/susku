//! A PipeWire and a WirePlumber without any hardware, only for one test, and
//! the service that runs with them.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use susku::status::{Sound, Status};
use tempfile::TempDir;

use crate::observer::{self, Seen};

const PIPEWIRE: &str = r#"
context.properties = {
    core.daemon = true
    core.name = pipewire-0
    module.rt = false
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-client-device }
    { name = libpipewire-module-access }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
    { name = libpipewire-module-session-manager }
]
context.objects = [
    {
        factory = spa-node-factory
        args = {
            factory.name = support.node.driver
            node.name = Dummy-Driver
            node.group = pipewire.dummy
            priority.driver = 200000
        }
    }
]
"#;

const WIREPLUMBER: &str = r#"
wireplumber.profiles = {
    main = {
        hardware.audio = disabled
        hardware.bluetooth = disabled
        hardware.video-capture = disabled
    }
}
"#;

/// Long enough for a busy computer. Nothing usually takes that long.
const PATIENCE: Duration = Duration::from_secs(8);

/// Wait until the result is something.
#[track_caller]
pub fn eventually<T>(what: &str, mut attempt: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(result) = attempt() {
            return result;
        }
        assert!(start.elapsed() < PATIENCE, "in vain: {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// A program that ends with the test.
pub struct Process(pub Child);

impl Process {
    pub fn signal(&self, signal: libc::c_int) {
        let pid = self.0.id().try_into().unwrap();
        // SAFETY: the process is a child that has not been waited for.
        assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

pub struct Session {
    directory: TempDir,
    pub pipewire: Option<Process>,
    pub wireplumber: Option<Process>,
}

/// Show what the programs have said if the test has failed.
impl Drop for Session {
    fn drop(&mut self) {
        if thread::panicking() {
            for log in ["pipewire.log", "wireplumber.log"] {
                let text = fs::read_to_string(self.path(log)).unwrap_or_default();
                // Without D-Bus, there are many of these.
                let lines = text.lines().filter(|line| !line.contains("comp-loader"));
                eprintln!("--- {log}\n{}", lines.collect::<Vec<_>>().join("\n"));
            }
        }
    }
}

impl Session {
    pub fn new() -> Self {
        let mut session = Self::empty();
        session.start();
        session
    }

    /// Without any program yet.
    pub fn empty() -> Self {
        let directory = tempfile::tempdir().unwrap();
        for part in ["run", "home", "config/wireplumber/wireplumber.conf.d"] {
            fs::create_dir_all(directory.path().join(part)).unwrap();
        }
        let session = Self {
            directory,
            pipewire: None,
            wireplumber: None,
        };
        fs::write(session.path("pipewire.conf"), PIPEWIRE).unwrap();
        let wireplumber = "config/wireplumber/wireplumber.conf.d/test.conf";
        fs::write(session.path(wireplumber), WIREPLUMBER).unwrap();
        session
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    /// The output of a program that must not take long.
    pub fn output(&self, program: &str, arguments: &[&str]) -> Output {
        let mut command = self.command("timeout");
        command
            .arg(PATIENCE.as_secs().to_string())
            .arg(program)
            .args(arguments);
        let output = command.output().unwrap();
        assert_ne!(
            output.status.code(),
            Some(124),
            "{program} {arguments:?} hangs"
        );
        output
    }

    /// A command that knows nothing of the session of the user.
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        let kept = [
            "PATH",
            "SPA_PLUGIN_DIR",
            "PIPEWIRE_MODULE_DIR",
            "RUST_BACKTRACE",
        ];
        let kept = kept
            .iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?)));
        command.env_clear().envs(kept).stdin(Stdio::null());
        command
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"));
        command.env("XDG_RUNTIME_DIR", self.path("run"));
        command
    }

    /// Start a program that writes to this file.
    pub fn spawn(&self, log: &str, command: &mut Command) -> Process {
        let log = File::options()
            .append(true)
            .create(true)
            .open(self.path(log))
            .unwrap();
        command.stdout(log.try_clone().unwrap()).stderr(log);
        Process(
            command
                .spawn()
                .expect("the test needs PipeWire and WirePlumber"),
        )
    }

    pub fn start(&mut self) {
        self.start_pipewire();
        self.start_wireplumber();
    }

    pub fn start_pipewire(&mut self) {
        let mut command = self.command("pipewire");
        command.arg("-c").arg(self.path("pipewire.conf"));
        self.pipewire = Some(self.spawn("pipewire.log", &mut command));
        eventually("PipeWire starts", || {
            self.output("pw-cli", &["info", "0"])
                .status
                .success()
                .then_some(())
        });
    }

    pub fn start_wireplumber(&mut self) {
        self.wireplumber = Some(self.spawn("wireplumber.log", &mut self.command("wireplumber")));
        eventually("WirePlumber starts", || {
            let list = text(&self.output("pw-metadata", &["-l"]));
            list.contains("Found \"default\" metadata").then_some(())
        });
    }

    pub fn id(&self, name: &str) -> String {
        eventually(name, || self.find(name))
    }

    fn find(&self, name: &str) -> Option<String> {
        Some(self.sources().get(name)?.id.to_string())
    }

    fn sources(&self) -> BTreeMap<String, Seen> {
        observer::look(&self.path("run/pipewire-0")).unwrap_or_default()
    }

    /// Create a source. With `card` it counts as a part of the sound card with
    /// this number, which does not exist.
    pub fn create(&self, name: &str, card: bool) {
        self.create_with(name, if card { "device.id=4242" } else { "" });
    }

    pub fn create_with(&self, name: &str, more: &str) {
        let properties = format!(
            "{{ factory.name=support.null-audio-sink node.name={name} \
             node.description=\"The {name}\" media.class=Audio/Source \
             object.linger=true audio.position=[FL FR] {more} }}"
        );
        self.succeed("pw-cli", &["create-node", "adapter", &properties]);
        self.id(name);
        // The first one becomes the default source, which ends an opening.
        if self.wireplumber.is_some() {
            self.wait_for_default("\"name\"");
        }
    }

    /// Start a program that has a source of its own.
    pub fn host(&self, name: &str, more: &str) -> Process {
        let mut command = self.command("pw-loopback");
        let source = format!("media.class=Audio/Source node.name={name} {more}");
        command
            .arg("--capture-props=node.name=ears node.passive=true")
            .arg(format!("--playback-props={source}"));
        let program = self.spawn("pw-loopback.log", &mut command);
        self.id(name);
        program
    }

    /// Start a pw-cli that takes commands. It knows this object already, so it
    /// also works when the session manager hangs.
    pub fn console(&self, log: &'static str, id: &str) -> Console {
        let mut command = self.command("stdbuf");
        command.args(["-oL", "pw-cli"]).stdin(Stdio::piped());
        let mut console = Console {
            process: self.spawn(log, &mut command),
            log: self.path(log),
        };
        eventually("pw-cli knows the object", || {
            console.say(&format!("info {id}"));
            thread::sleep(Duration::from_millis(20));
            console.text().contains("properties:").then_some(())
        });
        console
    }

    pub fn destroy(&self, name: &str) {
        self.succeed("pw-cli", &["destroy", &self.id(name)]);
    }

    pub fn succeed(&self, program: &str, arguments: &[&str]) {
        let output = self.output(program, arguments);
        assert!(
            output.status.success(),
            "{program} {arguments:?}: {output:?}"
        );
    }

    /// The mute state of a source, as others see it.
    pub fn muted(&self, name: &str) -> Option<bool> {
        self.sources().get(name)?.muted
    }

    /// Mute or open it with another program.
    pub fn set_muted(&self, name: &str, muted: bool) {
        self.succeed(
            "wpctl",
            &["set-mute", &self.id(name), if muted { "1" } else { "0" }],
        );
    }

    pub fn set_default(&self, name: &str) {
        let value = format!("{{\"name\":\"{name}\"}}");
        self.succeed(
            "pw-metadata",
            &["0", "default.configured.audio.source", &value],
        );
        self.wait_for_default(&value);
    }

    fn wait_for_default(&self, value: &str) {
        eventually("it becomes the default", || {
            let output = self.output("pw-metadata", &["0", "default.audio.source"]);
            text(&output).contains(value).then_some(())
        });
    }

    #[track_caller]
    pub fn expect(&self, expected: &[(&str, bool)]) {
        self.wait_for(expected, |seen| seen.muted);
    }

    /// Also look at the mute state that a card gives to its nodes.
    #[track_caller]
    pub fn expect_both(&self, expected: &[(&str, bool)]) {
        self.wait_for(expected, |seen| {
            seen.muted.filter(|muted| seen.soft == Some(*muted))
        });
    }

    #[track_caller]
    fn wait_for(&self, expected: &[(&str, bool)], state: fn(&Seen) -> Option<bool>) {
        let start = Instant::now();
        loop {
            let sources = self.sources();
            if expected
                .iter()
                .all(|(name, muted)| sources.get(*name).and_then(state) == Some(*muted))
            {
                return;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "{sources:?} instead of {expected:?}"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// The command that is tested.
    pub fn susku(&self, arguments: &[&str]) -> Command {
        let mut command = self.command(env!("CARGO_BIN_EXE_susku"));
        command.args(arguments);
        command
    }

    pub fn run(&self, command: &str) {
        self.succeed(env!("CARGO_BIN_EXE_susku"), &[command]);
    }

    pub fn configure(&self, text: &str) {
        fs::create_dir_all(self.path("config/susku")).unwrap();
        fs::write(self.path("config/susku/config.toml"), text).unwrap();
    }

    /// Start the service and wait until it knows everything.
    pub fn serve(&self) -> Service {
        let service = self.start_service();
        service.wait_for_default();
        service
    }

    /// Start the service and wait until it answers.
    pub fn start_service(&self) -> Service {
        let service = self.launch(&mut self.susku(&["run"]));
        eventually("the service starts", || service.try_ask("status"));
        service
    }

    pub fn launch(&self, command: &mut Command) -> Service {
        let child = command.stderr(Stdio::piped()).spawn().unwrap();
        let mut process = Process(child);
        let (sender, log) = mpsc::channel();
        let output = BufReader::new(process.0.stderr.take().unwrap());
        thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        Service {
            directory: self.path("run/susku"),
            process,
            log,
        }
    }
}

pub struct Console {
    pub process: Process,
    log: PathBuf,
}

impl Console {
    pub fn say(&mut self, command: &str) {
        let input = self.process.0.stdin.as_mut().unwrap();
        writeln!(input, "{command}").unwrap();
    }

    pub fn text(&self) -> String {
        fs::read_to_string(&self.log).unwrap()
    }
}

/// A running service.
pub struct Service {
    directory: PathBuf,
    pub process: Process,
    log: Receiver<String>,
}

impl Drop for Service {
    fn drop(&mut self) {
        if thread::panicking() {
            let messages = self.messages();
            eprintln!(
                "--- the service said {messages:?}\n{:?}",
                self.try_ask("status")
            );
        }
    }
}

impl Service {
    pub fn try_ask(&self, request: &str) -> Option<Status> {
        let answer = susku::control::ask(&self.directory, request)
            .ok()?
            .next()?
            .ok()?;
        Some(serde_json::from_str(&answer).expect(&answer))
    }

    #[track_caller]
    pub fn ask(&self, request: &str) -> Status {
        self.try_ask(request).expect("the service answers")
    }

    /// The state at first, and then whenever something has changed.
    pub fn follow(&self) -> impl Iterator<Item = Status> + use<> {
        let answers = susku::control::ask(&self.directory, "follow").unwrap();
        answers.map(|answer| serde_json::from_str(&answer.unwrap()).unwrap())
    }

    /// Without waiting for the answer, unless the result is joined.
    pub fn ask_later(&self, request: &'static str) -> JoinHandle<()> {
        let directory = self.directory.clone();
        thread::spawn(move || drop(susku::control::ask(&directory, request).unwrap().next()))
    }

    /// It learns of the default source a moment later, which ends an opening.
    pub fn wait_for_default(&self) {
        eventually("the default source is known", || {
            let Status {
                state, microphones, ..
            } = self.ask("status");
            // Before they are listed, the state is not known either.
            let none = microphones.is_empty() && state == Sound::Muted;
            (none || microphones.iter().any(|m| m.default)).then_some(())
        });
    }

    #[track_caller]
    pub fn expect(&self, state: Sound) {
        eventually(&format!("the state is {state:?}"), || {
            (self.ask("status").state == state).then_some(())
        });
    }

    /// The next message in its log.
    #[track_caller]
    pub fn message(&self) -> String {
        self.log
            .recv_timeout(PATIENCE)
            .expect("the service says something")
    }

    /// All messages since the last one that has been looked at.
    pub fn messages(&self) -> Vec<String> {
        self.log.try_iter().collect()
    }

    #[track_caller]
    pub fn is_quiet(&self) {
        assert_eq!(self.messages(), [""; 0]);
    }

    /// Wait until it has nothing to do. An answer that it is still waiting for
    /// would not come any more if someone hangs now.
    #[track_caller]
    pub fn rest(&self) {
        eventually("it has nothing to do", || {
            let before = self.effort();
            thread::sleep(Duration::from_millis(100));
            (self.effort() == before).then_some(())
        });
    }

    /// Nothing wakes it up for this long, once it has nothing to do.
    #[track_caller]
    pub fn sleeps(&self, time: Duration) {
        self.rest();
        let before = self.effort();
        thread::sleep(time);
        assert_eq!(self.effort(), before, "it was woken up");
    }

    /// What it has in memory in kB, apart from files.
    pub fn memory(&self) -> u64 {
        let path = format!("/proc/{}/smaps_rollup", self.process.0.id());
        let text = fs::read_to_string(path).unwrap();
        let mut lines = text.lines();
        let line = lines.find_map(|line| line.strip_prefix("Anonymous:"));
        let number = line.unwrap().trim().strip_suffix(" kB").unwrap();
        number.parse().unwrap()
    }

    /// The time that it has used, and how often it has been woken up.
    pub fn effort(&self) -> (u64, u64) {
        let read = |name| fs::read_to_string(format!("/proc/{}/{name}", self.process.0.id()));
        let stat = read("stat").unwrap();
        let (_, fields) = stat.rsplit_once(')').unwrap();
        let fields: Vec<_> = fields.split_whitespace().collect();
        let ticks = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
        let status = read("status").unwrap();
        let switches = status
            .lines()
            .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"));
        (ticks, switches.unwrap().trim().parse().unwrap())
    }

    /// Ask it to end, and return whether it did so successfully.
    pub fn stop(mut self) -> bool {
        self.process.signal(libc::SIGTERM);
        self.end()
    }

    pub fn end(&mut self) -> bool {
        eventually("the service ends", || self.process.0.try_wait().unwrap()).success()
    }
}
