//! Headless subcommands for the `spectral` binary. Bare `spectral` launches
//! the GUI; everything here runs against the daemon socket (or the PipeWire
//! registry directly) without touching Slint.

use crate::daemon_launch;
use spectral_lib::platform::audio_devices;
use spectral_lib::platform::ipc::{
    DaemonClient, DaemonCommand, DaemonResponse, DaemonState, PROTOCOL_VERSION,
    wait_for_daemon_exit,
};
use spectral_lib::state::{AudioDevice, Status, is_valid_mic_name, mic_name_rule};
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::process::ExitCode;

/// The action selected by the argument list; `Gui` is the flagless default.
#[derive(Debug, PartialEq)]
pub enum CliCommand {
    Gui,
    Enable {
        device_id: Option<u32>,
        threshold: Option<i32>,
        mic_name: Option<String>,
        rumble_filter: Option<bool>,
        auto_level: Option<bool>,
        system_default: Option<bool>,
    },
    Disable,
    Status,
    Devices,
    Shutdown,
    Help,
    Version,
}

// The three codes documented in `help()` and docs/CLI.md. Only
// EXIT_USAGE_ERROR is single-sourced in the strict sense: it has no std
// spelling, so `main` returns it and `help()` interpolates it. The other
// two exist to render that table — `run` returns std's own
// `ExitCode::SUCCESS`/`FAILURE`, which is the idiomatic spelling and worth
// keeping at every call site. Markdown cannot interpolate, so docs/CLI.md
// spells all three out. Nothing structural ties the two vocabularies
// together, so a test below pins the equivalence instead.

/// Success; mirrors `ExitCode::SUCCESS`.
pub const EXIT_SUCCESS: u8 = 0;
/// Runtime failure; mirrors `ExitCode::FAILURE`.
pub const EXIT_FAILURE: u8 = 1;
/// Usage error — argument parsing failed before any command ran.
pub const EXIT_USAGE_ERROR: u8 = 2;

/// Built at run time so the `--mic-name` line quotes [`mic_name_rule`]
/// instead of restating it; a relaxed rule would otherwise leave `--help`
/// advertising a constraint the parser no longer applies.
fn help() -> String {
    let rule = mic_name_rule();
    let version = env!("CARGO_PKG_VERSION");
    let range = threshold_choice();
    let toggle = toggle_choice();
    let commands = COMMANDS
        .iter()
        .map(|&(word, summary)| format!("  {word:<12}{summary}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "\
spectral {version} — real-time noise suppression for PipeWire

Usage:  spectral [COMMAND]
        spectral                  open the control panel (GUI)

Commands:
{commands}

Flags for `enable` — all optional; an omitted flag keeps its last value, so a
bare `spectral enable` reuses the whole remembered setup:
      --device <ID>              Input device to capture; see `spectral devices`
      --threshold <{range}>        Voice gate threshold; {THRESHOLD_MIN} = denoise only
      --mic-name <NAME>          Virtual mic name;
                                 {rule}
      --rumble-filter <{toggle}>   Cut rumble below ~90 Hz before denoising
      --auto-level <{toggle}>      Even out volume; peak limiter as the ceiling
      --system-default <{toggle}>  Make the virtual mic the default input

Options, in place of a command rather than alongside one:
  -h, --help     Show this help
  -V, --version  Show the version

Examples:
  spectral devices               find an input device id
  spectral enable                start with the remembered settings
  spectral enable --threshold 0  denoise only, no voice gate

Device ids are scoped to the running PipeWire instance; the daemon remembers
your device by node name, so a flagless `enable` survives reboots and
PipeWire restarts.

Exit codes:
  {EXIT_SUCCESS}  success (including a no-op disable or shutdown)
  {EXIT_FAILURE}  runtime failure
  {EXIT_USAGE_ERROR}  usage error"
    )
}

/// The frozen CLI surface. The `match` arms below stay the authority on
/// what parses; these are the list the typo hints and the reference tests
/// both walk, so the tables are no longer test-only scaffolding standing
/// alongside the parser but something the parser itself reads.
///
/// Each subcommand carries the one-line summary [`help`] renders. The man
/// page and the fish and zsh completions restate it word for word and
/// cannot interpolate, so a test holds them all to the same sentence.
const COMMANDS: [(&str, &str); 5] = [
    (
        "enable",
        "Create the virtual microphone and start denoising",
    ),
    ("disable", "Tear down the virtual microphone"),
    ("status", "Show the daemon's state"),
    (
        "devices",
        "List input devices with their current PipeWire ids",
    ),
    ("shutdown", "Stop the daemon"),
];
/// The subcommand words alone, for the candidate lists and the reference
/// scans. Read out of [`COMMANDS`] rather than spelled again, so a word can
/// never disagree with the summary beside it.
const SUBCOMMANDS: [&str; 5] = [
    COMMANDS[0].0,
    COMMANDS[1].0,
    COMMANDS[2].0,
    COMMANDS[3].0,
    COMMANDS[4].0,
];
const ENABLE_FLAGS: [&str; 6] = [
    "--device",
    "--threshold",
    "--mic-name",
    "--rumble-filter",
    "--auto-level",
    "--system-default",
];

/// The `--threshold` range, spelled once. The parser's bounds check, both
/// of its error messages and the `--help` line read it from here; the man
/// page and docs/CLI.md restate it by hand, so a test pins those against
/// the same numbers.
const THRESHOLD_MIN: i32 = 0;
const THRESHOLD_MAX: i32 = 100;

/// The two words the on/off flags accept, likewise spelled once. Every
/// shell's completions offer them, so drift here does not merely
/// misdocument the parser: it completes to a value set the parser rejects.
const TOGGLE_ON: &str = "on";
const TOGGLE_OFF: &str = "off";

/// The `--threshold` range as every surface shows it.
fn threshold_choice() -> String {
    format!("{THRESHOLD_MIN}-{THRESHOLD_MAX}")
}

/// The on/off vocabulary as every surface shows it.
fn toggle_choice() -> String {
    format!("{TOGGLE_ON}|{TOGGLE_OFF}")
}

/// The long options that belong to no subcommand. They parse in first
/// position and nowhere else, so they join the candidates there and stay out
/// of the `enable` ones.
const GLOBAL_OPTIONS: [&str; 2] = ["--help", "--version"];

/// Levenshtein distance, two rows rather than the full matrix because only
/// the previous one is ever read.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];

    for (i, ca) in a.chars().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let substitute = prev[j] + usize::from(ca != cb);
            curr[j + 1] = substitute.min(prev[j + 1] + 1).min(curr[j] + 1);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[b.len()]
}

/// The nearest candidate to `input`, or `None` when nothing is close enough
/// to read as a typo rather than a different word.
///
/// The budget is a third of the shorter of the two words, capped at two
/// edits. Both halves of that matter. Measuring the input alone lets a long
/// unknown flag buy a budget wide enough to reach an unrelated candidate:
/// `--device-name` is four edits from `--mic-name`, and pointing someone
/// reaching for the input device at the flag that renames the virtual mic
/// is worse than saying nothing. Two is the ceiling because a transposition
/// costs two; past that a hint is a guess. `stat` is still left alone — two
/// edits from `status` on four characters — while `--rumble-filtre` still
/// resolves. Ties go to the alphabetically first candidate, so the message
/// does not depend on table order.
fn suggest<'a>(input: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let input_len = input.chars().count();
    candidates
        .iter()
        .filter_map(|&candidate| {
            let budget = (input_len.min(candidate.chars().count()) / 3).clamp(1, 2);
            let distance = edit_distance(input, candidate);
            (distance <= budget).then_some((distance, candidate))
        })
        .min()
        .map(|(_, candidate)| candidate)
}

/// A usage error that offers the nearest spelling when there is one.
fn unknown(what: &str, got: &str, candidates: &[&str]) -> String {
    match suggest(got, candidates) {
        Some(hint) => format!("{what} '{got}'; did you mean '{hint}'?"),
        None => format!("{what} '{got}'"),
    }
}

/// Parses the arguments after argv\[0\]; an `Err` is a usage-error message
/// destined for exit code 2. Both `--flag value` and `--flag=value` forms
/// are accepted.
pub fn parse<A: IntoIterator<Item = OsString>>(args: A) -> Result<CliCommand, String> {
    let mut args = args.into_iter().map(|arg| {
        arg.into_string()
            .map_err(|bad| format!("invalid UTF-8 in argument {bad:?}"))
    });

    let Some(first) = args.next() else {
        return Ok(CliCommand::Gui);
    };

    let command = match first?.as_str() {
        "enable" => parse_enable(&mut args)?,
        "disable" => CliCommand::Disable,
        "status" => CliCommand::Status,
        "devices" => CliCommand::Devices,
        "shutdown" => CliCommand::Shutdown,
        "--help" | "-h" => CliCommand::Help,
        "--version" | "-V" => CliCommand::Version,
        other => {
            let candidates = [SUBCOMMANDS.as_slice(), GLOBAL_OPTIONS.as_slice()].concat();
            return Err(unknown("unknown command", other, &candidates));
        }
    };

    match args.next() {
        None => Ok(command),
        Some(extra) => Err(format!("unexpected argument '{}'", extra?)),
    }
}

fn parse_enable<I>(args: &mut I) -> Result<CliCommand, String>
where
    I: Iterator<Item = Result<String, String>>,
{
    let mut device_id: Option<u32> = None;
    let mut threshold: Option<i32> = None;
    let mut mic_name: Option<String> = None;
    let mut rumble_filter: Option<bool> = None;
    let mut auto_level: Option<bool> = None;
    let mut system_default: Option<bool> = None;

    while let Some(arg) = args.next() {
        let arg = arg?;
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) => (flag.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        match flag.as_str() {
            "--device" => {
                if device_id.is_some() {
                    return Err("duplicate flag --device".to_string());
                }
                let value = take_value(args, inline, "--device")?;
                device_id =
                    Some(value.parse().map_err(|_| {
                        format!("invalid --device '{value}': expected a numeric id")
                    })?);
            }
            "--threshold" => {
                if threshold.is_some() {
                    return Err("duplicate flag --threshold".to_string());
                }
                let value = take_value(args, inline, "--threshold")?;
                let range = threshold_choice();
                let parsed: i32 = value
                    .parse()
                    .map_err(|_| format!("invalid --threshold '{value}': expected {range}"))?;
                if !(THRESHOLD_MIN..=THRESHOLD_MAX).contains(&parsed) {
                    return Err(format!("invalid --threshold '{value}': expected {range}"));
                }
                threshold = Some(parsed);
            }
            "--mic-name" => {
                if mic_name.is_some() {
                    return Err("duplicate flag --mic-name".to_string());
                }
                let value = take_value(args, inline, "--mic-name")?;
                if !is_valid_mic_name(&value) {
                    let rule = mic_name_rule();
                    return Err(format!("invalid --mic-name '{value}': {rule}"));
                }
                mic_name = Some(value);
            }
            "--rumble-filter" => {
                if rumble_filter.is_some() {
                    return Err("duplicate flag --rumble-filter".to_string());
                }
                let value = take_value(args, inline, "--rumble-filter")?;
                rumble_filter = Some(parse_toggle(&value, "--rumble-filter")?);
            }
            "--auto-level" => {
                if auto_level.is_some() {
                    return Err("duplicate flag --auto-level".to_string());
                }
                let value = take_value(args, inline, "--auto-level")?;
                auto_level = Some(parse_toggle(&value, "--auto-level")?);
            }
            "--system-default" => {
                if system_default.is_some() {
                    return Err("duplicate flag --system-default".to_string());
                }
                let value = take_value(args, inline, "--system-default")?;
                system_default = Some(parse_toggle(&value, "--system-default")?);
            }
            other => return Err(unknown("unexpected argument", other, &ENABLE_FLAGS)),
        }
    }

    Ok(CliCommand::Enable {
        device_id,
        threshold,
        mic_name,
        rumble_filter,
        auto_level,
        system_default,
    })
}

fn parse_toggle(value: &str, flag: &str) -> Result<bool, String> {
    match value {
        TOGGLE_ON => Ok(true),
        TOGGLE_OFF => Ok(false),
        other => {
            let toggle = toggle_choice();
            Err(format!("invalid {flag} '{other}': expected {toggle}"))
        }
    }
}

/// The value for `flag`, from `--flag=value` if it was written that way and
/// otherwise from the next argument.
///
/// A separate value that itself looks like a long flag is refused rather
/// than consumed: a token starting with `--` is far likelier to be a
/// forgotten value than a real one. `--mic-name --rumble-filter` would
/// otherwise name the mic `--rumble-filter` — which passes validation,
/// since the name rule allows `-` — and silently drop the filter. The
/// inline form stays the escape hatch for a value that really does begin
/// with two dashes. A single dash is untouched, so a negative
/// `--threshold -1` still reaches the range check that explains it.
fn take_value<I>(args: &mut I, inline: Option<String>, flag: &str) -> Result<String, String>
where
    I: Iterator<Item = Result<String, String>>,
{
    match inline {
        Some(value) => Ok(value),
        None => match args.next().transpose()? {
            Some(value) if !value.starts_with("--") => Ok(value),
            Some(next) => Err(format!("{flag} requires a value, found '{next}'")),
            None => Err(format!("{flag} requires a value")),
        },
    }
}

/// Executes any non-GUI command, mapping outcomes to the exit codes the
/// help text documents.
pub fn run(command: CliCommand) -> ExitCode {
    run_to(command, io::stdout().lock())
}

fn run_to(command: CliCommand, writer: impl Write) -> ExitCode {
    let mut out = Output::new(writer);
    let code = execute(command, &mut out);
    exit_status(code, out.finish())
}

/// A closed pipe means the reader has taken all it wanted, as in
/// `spectral status | head -1`, so the command's own status stands. Any
/// other write error lost output the caller asked for.
fn exit_status(code: ExitCode, written: io::Result<()>) -> ExitCode {
    match written {
        Ok(()) => code,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => code,
        Err(e) => {
            eprintln!("spectral: cannot write output: {e}");
            ExitCode::FAILURE
        }
    }
}

/// A command's result channel; results never go through `println!`, which
/// panics once the reader has closed the pipe. A write error is held rather
/// than returned, so the command still runs to its own exit status, and
/// writes after a failed one are dropped.
struct Output<W> {
    writer: W,
    error: Option<io::Error>,
}

impl<W: Write> Output<W> {
    fn new(writer: W) -> Self {
        Self {
            writer,
            error: None,
        }
    }

    /// What `writeln!(out, ..)` calls.
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) {
        if self.error.is_none() {
            self.error = self.writer.write_fmt(args).err();
        }
    }

    /// Yields the first write error, or else the result of flushing.
    fn finish(mut self) -> io::Result<()> {
        match self.error.take() {
            Some(e) => Err(e),
            None => self.writer.flush(),
        }
    }
}

fn execute(command: CliCommand, out: &mut Output<impl Write>) -> ExitCode {
    match command {
        // Handled by main(); listed so the match stays exhaustive.
        CliCommand::Gui => ExitCode::SUCCESS,
        CliCommand::Help => {
            let text = help();
            writeln!(out, "{text}");
            ExitCode::SUCCESS
        }
        CliCommand::Version => {
            writeln!(out, "spectral {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        CliCommand::Devices => run_devices(out),
        CliCommand::Enable {
            device_id,
            threshold,
            mic_name,
            rumble_filter,
            auto_level,
            system_default,
        } => run_enable(
            out,
            device_id,
            threshold,
            mic_name,
            rumble_filter,
            auto_level,
            system_default,
        ),
        CliCommand::Disable => run_disable(out),
        CliCommand::Status => run_status(out),
        CliCommand::Shutdown => run_shutdown(out),
    }
}

fn run_devices(out: &mut Output<impl Write>) -> ExitCode {
    match audio_devices::get_input_devices() {
        Ok(devices) if devices.is_empty() => {
            writeln!(out, "no input devices found");
            ExitCode::SUCCESS
        }
        Ok(devices) => {
            writeln!(out, "{:>4}  {:>8}  NAME", "ID", "CHANNELS");
            for device in &devices {
                writeln!(
                    out,
                    "{:>4}  {:>8}  {}",
                    device.id, device.channels, device.name
                );
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spectral: failed to list devices: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_enable(
    out: &mut Output<impl Write>,
    device_id: Option<u32>,
    threshold: Option<i32>,
    mic_name: Option<String>,
    rumble_filter: Option<bool>,
    auto_level: Option<bool>,
    system_default: Option<bool>,
) -> ExitCode {
    let mut connection = match daemon_launch::connect_and_fetch_state() {
        Ok(connection) => connection,
        Err(e) => {
            eprintln!("spectral: cannot reach the daemon: {e}");
            return ExitCode::FAILURE;
        }
    };

    match connection.client.send_command(DaemonCommand::Enable {
        device_id,
        device_node_name: None,
        mic_name,
        threshold,
        rumble_filter,
        auto_level,
        system_default,
    }) {
        Ok(DaemonResponse::Ok) => {
            writeln!(out, "noise suppression enabled");
            ExitCode::SUCCESS
        }
        Ok(DaemonResponse::Error(e)) => {
            eprintln!("spectral: {e}");
            // The daemon refuses a bad request before it touches a running
            // mic, but a daemon replaced on the way here took its mic down
            // with it.
            if let Err(e) = daemon_launch::restore(&mut connection) {
                eprintln!("spectral: warning: could not turn the mic back on: {e}");
            }
            ExitCode::FAILURE
        }
        Ok(DaemonResponse::State(_)) => {
            eprintln!("spectral: unexpected response from daemon");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("spectral: failed to enable: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_disable(out: &mut Output<impl Write>) -> ExitCode {
    let mut client = match DaemonClient::connect() {
        Ok(client) => client,
        Err(_) => {
            writeln!(out, "daemon not running; nothing to disable");
            return ExitCode::SUCCESS;
        }
    };

    match client.send_command(DaemonCommand::Disable) {
        Ok(DaemonResponse::Ok) => {
            writeln!(out, "noise suppression disabled");
            ExitCode::SUCCESS
        }
        Ok(DaemonResponse::Error(e)) => {
            eprintln!("spectral: {e}");
            ExitCode::FAILURE
        }
        Ok(DaemonResponse::State(_)) => {
            eprintln!("spectral: unexpected response from daemon");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("spectral: failed to disable: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_status(out: &mut Output<impl Write>) -> ExitCode {
    let mut client = match DaemonClient::connect() {
        Ok(client) => client,
        Err(_) => {
            writeln!(out, "daemon not running");
            return ExitCode::FAILURE;
        }
    };

    match client.send_command(DaemonCommand::GetState) {
        Ok(DaemonResponse::State(state)) if state.protocol_version != PROTOCOL_VERSION => {
            eprintln!("spectral: the daemon is an old version — `spectral enable` replaces it");
            ExitCode::FAILURE
        }
        Ok(DaemonResponse::State(state)) => {
            print_status(out, &state);
            if let Some(note) = version_note(&state) {
                eprintln!("{note}");
            }
            ExitCode::SUCCESS
        }
        Ok(_) => {
            eprintln!("spectral: unexpected response from daemon");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!(
                "spectral: the daemon did not answer (an old version?): {e} — `spectral enable` replaces it"
            );
            ExitCode::FAILURE
        }
    }
}

/// The stderr note for a daemon on this protocol but another version,
/// naming what replaces it. Its state is still accurate, so `status`
/// prints it as usual.
fn version_note(state: &DaemonState) -> Option<String> {
    daemon_launch::restart_reason(state).map(|reason| {
        format!("spectral: warning: {reason}; opening the window or `spectral enable` replaces it")
    })
}

fn print_status(out: &mut Output<impl Write>, state: &DaemonState) {
    let status = match state.status {
        Status::Active => "Active",
        Status::Pending => "Pending",
        Status::Inactive => "Inactive",
    };
    if state.capture_detached {
        writeln!(out, "status:           {status} (reconnecting)");
    } else {
        writeln!(out, "status:           {status}");
    }
    if let Some(in_use) = describe_use(state) {
        writeln!(out, "in use:           {in_use}");
    }
    writeln!(out, "device:           {}", describe_device(state));
    writeln!(out, "mic name:         {}", state.mic_name);
    writeln!(out, "threshold:        {}%", state.threshold);
    writeln!(
        out,
        "rumble filter:    {}",
        if state.rumble_filter { "on" } else { "off" }
    );
    writeln!(
        out,
        "auto level:       {}",
        if state.auto_level { "on" } else { "off" }
    );
    writeln!(
        out,
        "system default:   {}",
        if state.system_default { "on" } else { "off" }
    );
    if let Some(error) = &state.last_error {
        writeln!(out, "last error:       {error}");
    }
}

/// Whether an application has the virtual mic open, or `None` when the
/// daemon cannot tell.
fn describe_use(state: &DaemonState) -> Option<&'static str> {
    Some(match (state.in_use?, state.status) {
        (true, _) => "yes",
        (false, Status::Inactive) => "no",
        (false, Status::Active | Status::Pending) => "no (idle)",
    })
}

/// Best-effort human description of the daemon's device; enumeration
/// failures degrade the label rather than failing `status`.
fn describe_device(state: &DaemonState) -> String {
    let devices = audio_devices::get_input_devices().unwrap_or_default();
    resolve_device_label(state, &devices)
}

/// Name the device from the durable handle, falling back to the id only
/// when there is no handle to use.
///
/// The remembered id can be stale while the device is still present under a
/// new one — and worse, PipeWire reissues freed ids, so a stale one can
/// resolve to a device the mic is not capturing. `status` naming the wrong
/// microphone is a worse answer than naming one it cannot find, so a
/// reported node name is used on its own; the id path is what a daemon too
/// old to send a name gets.
fn resolve_device_label(state: &DaemonState, devices: &[AudioDevice]) -> String {
    if let Some(name) = &state.device_node_name {
        return match devices.iter().find(|device| &device.node_name == name) {
            Some(device) => format!("{} (id {})", device.name, device.id),
            None => format!("{name} (not currently present)"),
        };
    }
    match state.device_id {
        Some(id) => match devices.iter().find(|device| device.id == id) {
            Some(device) => format!("{} (id {id})", device.name),
            None => format!("id {id} (not currently present)"),
        },
        None => "none".to_string(),
    }
}

fn run_shutdown(out: &mut Output<impl Write>) -> ExitCode {
    let mut client = match DaemonClient::connect() {
        Ok(client) => client,
        Err(_) => {
            writeln!(out, "daemon not running");
            return ExitCode::SUCCESS;
        }
    };

    match client.send_command(DaemonCommand::Shutdown) {
        Ok(DaemonResponse::Error(e)) => {
            eprintln!("spectral: {e}");
            return ExitCode::FAILURE;
        }
        Ok(_) => {}
        Err(e) => {
            eprintln!("spectral: failed to send shutdown: {e}");
            return ExitCode::FAILURE;
        }
    }

    match wait_for_daemon_exit() {
        Ok(()) => {
            writeln!(out, "daemon stopped");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("spectral: daemon did not exit: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spectral_lib::platform::{ipc, persistence};
    use spectral_lib::state::MIC_NAME_MAX_LEN;

    /// The [`ENABLE_FLAGS`] that take [`TOGGLE_ON`] or [`TOGGLE_OFF`].
    const TOGGLE_FLAGS: [&str; 3] = ["--rumble-filter", "--auto-level", "--system-default"];

    fn p(args: &[&str]) -> Result<CliCommand, String> {
        parse(args.iter().map(OsString::from))
    }

    fn device(id: u32, name: &str) -> AudioDevice {
        AudioDevice {
            id,
            name: name.to_string(),
            node_name: format!("node.{name}"),
            channels: 2,
        }
    }

    fn state(device_id: Option<u32>, device_node_name: Option<&str>) -> DaemonState {
        DaemonState {
            protocol_version: PROTOCOL_VERSION,
            daemon_version: Some("1.2.3".to_string()),
            status: Status::Active,
            device_id,
            device_node_name: device_node_name.map(str::to_string),
            mic_name: "Spectral-Mic".to_string(),
            threshold: 50,
            rumble_filter: true,
            auto_level: false,
            system_default: true,
            capture_detached: false,
            in_use: None,
            is_recording: false,
            is_playing_original: false,
            is_playing_filtered: false,
            last_error: None,
        }
    }

    #[test]
    fn status_notes_a_daemon_of_another_version_and_what_replaces_it() {
        let current = DaemonState {
            daemon_version: Some(ipc::SPECTRAL_VERSION.to_string()),
            ..state(Some(42), None)
        };
        assert_eq!(version_note(&current), None);

        let note = version_note(&state(Some(42), None)).expect("1.2.3 is another version");
        assert!(
            note.contains("1.2.3") && note.contains(ipc::SPECTRAL_VERSION),
            "{note}"
        );
        assert!(note.contains("`spectral enable`"), "{note}");
    }

    /// `spectral status` has to name the device the mic is capturing. The
    /// daemon keeps reporting the id the device was enabled with even after
    /// the pipeline has recovered it under a new one, and PipeWire reissues
    /// freed ids — so resolving the id would confidently name whichever
    /// device inherited it.
    #[test]
    fn the_status_device_is_named_from_the_node_name_not_the_remembered_id() {
        let devices = [device(44, "HD Webcam Mic"), device(71, "Yeti")];

        assert_eq!(
            resolve_device_label(&state(Some(44), Some("node.Yeti")), &devices),
            "Yeti (id 71)"
        );
        assert_eq!(
            resolve_device_label(&state(Some(44), Some("node.Gone")), &devices),
            "node.Gone (not currently present)"
        );
        // No name to go on: a daemon older than the field, where the id is
        // the only identity there is.
        assert_eq!(
            resolve_device_label(&state(Some(44), None), &devices),
            "HD Webcam Mic (id 44)"
        );
        assert_eq!(resolve_device_label(&state(None, None), &devices), "none");
    }

    #[test]
    fn help_quotes_the_mic_name_rule_the_parser_enforces() {
        assert!(help().contains(&mic_name_rule()));
    }

    /// `--mic-name` is the flag where a swallowed value fails silently: the
    /// name rule allows `-`, so `--rumble-filter` is a legal mic name and
    /// the filter is dropped without a word.
    #[test]
    fn a_flag_never_swallows_the_flag_that_follows_it() {
        for flag in ENABLE_FLAGS {
            assert_eq!(
                p(&["enable", flag, "--auto-level", "on"]),
                Err(format!("{flag} requires a value, found '--auto-level'")),
                "{flag} consumed the following flag as its value"
            );
        }
    }

    /// Only the double-dash form is a flag, so a negative number still
    /// reaches the check that can explain it.
    #[test]
    fn a_negative_number_is_still_read_as_a_value() {
        assert_eq!(
            p(&["enable", "--threshold", "-1"]),
            Err("invalid --threshold '-1': expected 0-100".to_string())
        );
    }

    /// The inline form is the deliberate escape hatch for a value that
    /// really does start with two dashes. The name rule allows `-`, so this
    /// one is legal and must still go through — the guard is about a
    /// missing value, not about the characters in a given one.
    #[test]
    fn an_inline_value_bypasses_the_lookalike_flag_guard() {
        assert!(matches!(
            p(&["enable", "--mic-name=--rumble-filter"]),
            Ok(CliCommand::Enable { mic_name: Some(name), rumble_filter: None, .. })
                if name == "--rumble-filter"
        ));
    }

    #[test]
    fn an_empty_inline_value_is_rejected_by_its_own_flag_rule() {
        assert_eq!(
            p(&["enable", "--rumble-filter="]),
            Err("invalid --rumble-filter '': expected on|off".to_string())
        );
        assert_eq!(
            p(&["enable", "--device="]),
            Err("invalid --device '': expected a numeric id".to_string())
        );
    }

    /// The tables render these constants, but `run` returns std's codes, so
    /// this is what keeps the two vocabularies in agreement. The literal 2
    /// is the contract: changing it has to be a deliberate edit here.
    #[test]
    fn exit_codes_match_the_std_constants_and_the_documented_values() {
        assert_eq!(ExitCode::from(EXIT_SUCCESS), ExitCode::SUCCESS);
        assert_eq!(ExitCode::from(EXIT_FAILURE), ExitCode::FAILURE);
        assert_eq!(EXIT_USAGE_ERROR, 2);
    }

    /// The two commands `run_to` can execute without PipeWire or the daemon
    /// socket. `Gui` is deliberately absent: `main` intercepts it before
    /// delegating, so its arm in `execute` is unreachable and pinning it would
    /// only suggest otherwise.
    #[test]
    fn help_and_version_exit_with_success() {
        assert_eq!(run_to(CliCommand::Help, Vec::new()), ExitCode::SUCCESS);
        assert_eq!(run_to(CliCommand::Version, Vec::new()), ExitCode::SUCCESS);
    }

    struct FailingWriter(io::ErrorKind);

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(self.0.into())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_reader_closing_the_pipe_leaves_the_exit_status_alone() {
        for code in [ExitCode::SUCCESS, ExitCode::FAILURE] {
            let mut out = Output::new(FailingWriter(io::ErrorKind::BrokenPipe));
            writeln!(out, "daemon not running");
            assert_eq!(exit_status(code, out.finish()), code);
        }
    }

    #[test]
    fn any_other_write_error_exits_with_failure() {
        let mut out = Output::new(FailingWriter(io::ErrorKind::StorageFull));
        writeln!(out, "noise suppression enabled");
        assert_eq!(
            exit_status(ExitCode::SUCCESS, out.finish()),
            ExitCode::FAILURE
        );
    }

    #[test]
    fn a_command_settles_its_exit_status_from_what_its_writer_reports() {
        let closed = FailingWriter(io::ErrorKind::BrokenPipe);
        assert_eq!(run_to(CliCommand::Version, closed), ExitCode::SUCCESS);
        let full = FailingWriter(io::ErrorKind::StorageFull);
        assert_eq!(run_to(CliCommand::Help, full), ExitCode::FAILURE);
    }

    #[test]
    fn help_documents_all_three_exit_codes() {
        let text = help();
        let (_, table) = text
            .split_once("Exit codes:")
            .expect("--help must carry an exit-code table");
        for code in [EXIT_SUCCESS, EXIT_FAILURE, EXIT_USAGE_ERROR] {
            assert!(
                table.contains(&format!("\n  {code}  ")),
                "exit code {code} is missing from the help table"
            );
        }
    }

    /// docs/CLI.md is the published reference and part of the same frozen
    /// contract as the parser. Markdown cannot interpolate the constants the
    /// way [`help`] does, so this test is the only thing standing between a
    /// code change and a doc that silently keeps advertising the old number.
    #[test]
    fn the_cli_reference_documents_the_same_exit_codes() {
        let doc = include_str!("../docs/CLI.md");
        let (_, table) = doc
            .split_once("## Exit codes")
            .expect("docs/CLI.md must carry an exit-code table");
        for code in [EXIT_SUCCESS, EXIT_FAILURE, EXIT_USAGE_ERROR] {
            assert!(
                table.contains(&format!("| `{code}` |")),
                "exit code {code} is missing from the docs/CLI.md table"
            );
        }
    }

    /// The rendered surfaces, each normalized to the `--flag` spelling so
    /// one scan can walk them all. `help()` is built here; the rest are read
    /// at compile time, so a file that goes missing fails the build rather
    /// than an assertion. Short forms (`-h`, `-V`) go unchecked; the scan
    /// only looks at `--`.
    ///
    /// Fish contributes the options its `complete` invocations actually
    /// register rather than its raw text: a `-l` inside a `-d "..."`
    /// description would otherwise be read as a flag the file never
    /// documents, and the scan would fail naming something that does not
    /// exist. Bash and zsh contribute their code, through [`shell_code`].
    fn surfaces() -> [(&'static str, String); 6] {
        [
            ("--help", help()),
            ("docs/CLI.md", include_str!("../docs/CLI.md").to_owned()),
            (
                "assets/spectral.1",
                unescape_roff(include_str!("../assets/spectral.1")),
            ),
            (
                "assets/spectral.fish",
                fish_completions()
                    .iter()
                    .flat_map(|completion| completion.long_options.iter().cloned())
                    .collect::<Vec<_>>()
                    .join(" "),
            ),
            (
                "assets/spectral.bash",
                shell_code(include_str!("../assets/spectral.bash")),
            ),
            (
                "assets/spectral.zsh",
                shell_code(include_str!("../assets/spectral.zsh")),
            ),
        ]
    }

    /// roff escapes a literal hyphen as `\-`, so the man page spells
    /// `--device` as `\-\-device`. Normalize before any flag search.
    fn unescape_roff(text: &str) -> String {
        text.replace("\\-", "-")
    }

    /// A Markdown table cell escapes a literal `|` as `\|`, so docs/CLI.md
    /// spells `on|off` as `on\|off`. Normalize the same way.
    fn unescape_markdown(text: &str) -> String {
        text.replace("\\|", "|")
    }

    /// The body of one man-page section, so an assertion about a reference
    /// block cannot be satisfied by the surrounding prose — and so deleting
    /// the block outright fails here rather than going unnoticed.
    fn man_section(man: &str, heading: &str) -> String {
        let (_, body) = man
            .split_once(heading)
            .unwrap_or_else(|| panic!("spectral.1 must carry a {heading} section"));
        body.split_once("\n.SH ")
            .map_or(body, |(section, _)| section)
            .to_owned()
    }

    /// One `complete` invocation from assets/spectral.fish, read as shell
    /// words rather than searched as text.
    ///
    /// A substring search over the raw file is satisfied by things that are
    /// not completions at all: `-l device ` also matches a `set -l device`,
    /// and `-a status ` survives its own `complete -c spectral -n "..."`
    /// header being deleted — which orphans the continuation line, so fish
    /// reports `Unknown command: -a` and drops the completion while the
    /// assertion stays green. Parsing the invocation is what makes an
    /// assertion about it mean anything.
    #[derive(Default)]
    struct FishCompletion {
        /// `-a` values, split the way fish splits them.
        arguments: Vec<String>,
        /// `-l` names, restored to their `--flag` spelling.
        long_options: Vec<String>,
        /// `-d` description, when the invocation carries one.
        description: Option<String>,
    }

    /// Splits a fish line into words, keeping a double-quoted run together.
    /// Only `complete` lines reach this, so fish's quoting corners elsewhere
    /// in the file are out of scope.
    fn fish_words(line: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        let mut started = false;
        for c in line.chars() {
            match c {
                '"' => {
                    quoted = !quoted;
                    started = true;
                }
                c if c.is_whitespace() && !quoted => {
                    if started {
                        words.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                c => {
                    current.push(c);
                    started = true;
                }
            }
        }
        if started {
            words.push(current);
        }
        words
    }

    fn fish_value(words: &[String], i: usize) -> &str {
        words
            .get(i + 1)
            .unwrap_or_else(|| panic!("spectral.fish: `{}` is missing its value", words[i]))
    }

    /// Every `complete` invocation in assets/spectral.fish.
    ///
    /// CRLF is normalized before continuation lines are joined: a `complete`
    /// spread over two lines is one invocation, and on a checkout with CRLF
    /// endings the join would otherwise miss, leaving the second line
    /// looking like something other than a completion. Both of
    /// [`GLOBAL_OPTIONS`] sit on such a line, so the surface would quietly
    /// shrink with no assertion the wiser.
    fn fish_completions() -> Vec<FishCompletion> {
        let text = include_str!("../assets/spectral.fish")
            .replace("\r\n", "\n")
            .replace("\\\n", " ");
        text.lines()
            .filter(|line| line.trim_start().starts_with("complete "))
            .map(|line| {
                let words = fish_words(line);
                let mut completion = FishCompletion::default();
                let mut i = 1;
                while i < words.len() {
                    match words[i].as_str() {
                        "-a" => {
                            completion.arguments.extend(
                                fish_value(&words, i).split_whitespace().map(str::to_owned),
                            );
                            i += 2;
                        }
                        "-l" => {
                            completion
                                .long_options
                                .push(format!("--{}", fish_value(&words, i)));
                            i += 2;
                        }
                        "-d" => {
                            completion.description = Some(fish_value(&words, i).to_owned());
                            i += 2;
                        }
                        // The remaining value-taking options, skipped whole
                        // so a value is never read as an option itself.
                        "-c" | "-n" | "-s" | "-w" | "-p" => i += 2,
                        _ => i += 1,
                    }
                }
                completion
            })
            .collect()
    }

    /// A bash or zsh completion file with its comment lines dropped, so
    /// prose about a flag is not read as the flag, and with the quotes,
    /// brackets and separators that glue a word to its neighbors turned into
    /// spaces: `'--device=[Input device to capture]'`, `"enable:Create ..."`
    /// and `flags='--device --threshold'` all give up their words this way.
    fn shell_code(text: &str) -> String {
        text.lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .map(|line| {
                line.replace(
                    ['\'', '"', '(', ')', '[', ']', '{', '}', ',', ':', '='],
                    " ",
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Forces a new [`CliCommand`] to declare whether it is spelled as a
    /// subcommand: the match is exhaustive, so the variant will not compile
    /// until its arm names a word or says there is none.
    ///
    /// That is the entire guarantee, and it is weaker than it looks. Nothing
    /// iterates the variants, so a word named here does not have to join
    /// [`SUBCOMMANDS`], and the tests below — which walk that table, not this
    /// function — never see it. A new subcommand can still ship undocumented
    /// with the suite green. What the compile error buys is putting whoever
    /// adds one in front of this table; closing the gap for real needs
    /// variant iteration Rust does not offer.
    fn subcommand_word(command: &CliCommand) -> Option<&'static str> {
        match command {
            CliCommand::Enable { .. } => Some("enable"),
            CliCommand::Disable => Some("disable"),
            CliCommand::Status => Some("status"),
            CliCommand::Devices => Some("devices"),
            CliCommand::Shutdown => Some("shutdown"),
            CliCommand::Gui | CliCommand::Help | CliCommand::Version => None,
        }
    }

    #[test]
    fn every_subcommand_parses_and_is_documented_in_both_references() {
        let help = help();
        let doc = include_str!("../docs/CLI.md");
        for word in SUBCOMMANDS {
            let parsed = p(&[word]).unwrap_or_else(|e| panic!("`spectral {word}` must parse: {e}"));
            assert_eq!(subcommand_word(&parsed), Some(word));
            assert!(
                help.contains(&format!("\n  {word}")),
                "`{word}` is missing from the --help command list"
            );
            // Anchored to the start of a command-table row: `devices` and
            // `enable` also occur inside prose and other cells, so an
            // unanchored search stays green when the table drops them. The
            // cell's padding is left free, so an aligned table still passes.
            assert!(
                doc.contains(&format!("\n| `spectral {word}`")),
                "`{word}` is missing from the docs/CLI.md command table"
            );
        }
    }

    #[test]
    fn every_enable_flag_is_recognized_and_documented_in_both_references() {
        let help = help();
        let doc = include_str!("../docs/CLI.md");
        for flag in ENABLE_FLAGS {
            // A flag the parser has dropped answers "unexpected argument"
            // instead, which is what separates this from a spelling check.
            assert_eq!(
                p(&["enable", flag]),
                Err(format!("{flag} requires a value")),
                "the parser no longer recognizes {flag}"
            );
            assert!(help.contains(flag), "{flag} is missing from --help");
            assert!(
                doc.contains(&format!("`{flag} ")),
                "{flag} is missing from the docs/CLI.md flag table"
            );
        }
    }

    #[test]
    fn the_man_page_and_completions_carry_every_subcommand_and_flag() {
        let man = unescape_roff(include_str!("../assets/spectral.1"));
        let completions = fish_completions();

        // Anchored to the entry shapes the COMMANDS and OPTIONS blocks use,
        // for the reason the docs/CLI.md check above spells out: every one of
        // these words also occurs in the surrounding prose, so an unanchored
        // search stays green on a man page whose reference blocks have lost
        // the entry entirely.
        for word in SUBCOMMANDS {
            assert!(
                man.contains(&format!("\n.TP\n.B {word}\n")),
                "`{word}` is missing from the spectral.1 COMMANDS block"
            );
            assert!(
                completions
                    .iter()
                    .any(|completion| completion.arguments.iter().any(|value| value == word)),
                "`{word}` is offered by no fish completion"
            );
        }
        for flag in ENABLE_FLAGS {
            assert!(
                man.contains(&format!("\n.BI {flag} ")),
                "{flag} is missing from the spectral.1 OPTIONS block"
            );
            assert!(
                completions
                    .iter()
                    .any(|completion| completion.long_options.iter().any(|value| value == flag)),
                "{flag} is registered by no fish completion"
            );
        }
    }

    /// `spectral_commands` is a second copy of [`SUBCOMMANDS`] living in the
    /// completions, and it is the one every subcommand gate reads. Drift
    /// there is invisible to the checks above: leave all ten `complete`
    /// invocations intact but drop a word from this list and the gate for
    /// that command never closes, so `spectral shutdown <TAB>` re-offers the
    /// whole command list and completes `spectral shutdown enable`, which
    /// the parser rejects.
    #[test]
    fn the_fish_subcommand_gate_lists_every_subcommand() {
        let fish = include_str!("../assets/spectral.fish").replace("\r\n", "\n");
        let declaration = fish
            .lines()
            .find(|line| line.starts_with("set -l spectral_commands "))
            .expect("spectral.fish must declare the subcommand list its gates read");
        let listed: Vec<&str> = declaration.split_whitespace().skip(3).collect();

        for word in SUBCOMMANDS {
            assert!(
                listed.contains(&word),
                "`{word}` is missing from spectral.fish's spectral_commands"
            );
        }
        assert_eq!(
            listed.len(),
            SUBCOMMANDS.len(),
            "spectral.fish's spectral_commands carries a word the parser does not: {listed:?}"
        );
    }

    /// Bash offers the subcommands and the `enable` flags from one word list
    /// each, and completes a flag's value from the `case $prev` arm naming
    /// it, so the lists and the arms are what it is held to. Searching the
    /// file is not enough in either direction: a flag dropped from `flags`
    /// is still named by its arm, and one dropped from the arms is still in
    /// `flags`, where it falls through to offering flags as its value.
    #[test]
    fn the_bash_completions_offer_every_subcommand_and_option() {
        let bash = include_str!("../assets/spectral.bash");
        let list = |name: &str| -> Vec<&str> {
            let prefix = format!("local {name}='");
            bash.lines()
                .find_map(|line| line.trim_start().strip_prefix(&prefix))
                .and_then(|rest| rest.strip_suffix('\''))
                .unwrap_or_else(|| panic!("spectral.bash must declare its {name} list"))
                .split_whitespace()
                .collect()
        };
        assert_eq!(
            list("commands"),
            SUBCOMMANDS,
            "spectral.bash's commands list"
        );
        assert_eq!(list("flags"), ENABLE_FLAGS, "spectral.bash's flags list");

        let first_position = bash
            .lines()
            .find(|line| line.contains("compgen -W \"$commands "))
            .expect("spectral.bash must offer the commands in first position");
        for option in GLOBAL_OPTIONS {
            assert!(
                first_position
                    .split(|c: char| c.is_whitespace() || c == '"')
                    .any(|word| word == option),
                "spectral.bash does not offer {option} in first position"
            );
        }

        let lines: Vec<&str> = bash.lines().map(str::trim).collect();
        let arms: Vec<(Vec<&str>, &str)> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                let flags: Vec<&str> = line.strip_suffix(')')?.split(" | ").collect();
                flags
                    .iter()
                    .all(|flag| flag.starts_with("--"))
                    .then(|| (flags, lines.get(i + 1).copied().unwrap_or_default()))
            })
            .collect();
        let action = |flag: &str| {
            arms.iter()
                .find(|(flags, _)| flags.contains(&flag))
                .map(|(_, action)| *action)
                .unwrap_or_else(|| panic!("spectral.bash has no case arm for the value of {flag}"))
        };
        for flag in ENABLE_FLAGS {
            action(flag);
        }
        assert!(
            action("--device").contains("_spectral_devices"),
            "spectral.bash does not complete --device to the device ids"
        );
        let pair = format!("'{TOGGLE_ON} {TOGGLE_OFF}'");
        for flag in TOGGLE_FLAGS {
            assert!(
                action(flag).contains(&pair),
                "spectral.bash does not complete {flag} to {pair}"
            );
        }
    }

    /// Zsh offers its subcommands from one `_describe` list, held to
    /// [`SUBCOMMANDS`] the way bash's is. It has no flag list: each flag is
    /// an `_arguments` spec of its own carrying its value's completion, and
    /// each first-position option one half of a brace pair, so those are the
    /// shapes the rest is held to.
    #[test]
    fn the_zsh_completions_offer_every_subcommand_and_option() {
        let zsh = include_str!("../assets/spectral.zsh");
        let commands: Vec<&str> = zsh
            .lines()
            .map(str::trim)
            .skip_while(|line| *line != "commands=(")
            .skip(1)
            .take_while(|line| *line != ")")
            .filter_map(|entry| Some(entry.strip_prefix('"')?.split_once(':')?.0))
            .collect();
        assert_eq!(commands, SUBCOMMANDS, "spectral.zsh's commands list");

        let spec = |flag: &str| {
            zsh.lines()
                .find(|line| line.contains(&format!("'{flag}=[")))
                .unwrap_or_else(|| panic!("spectral.zsh has no _arguments spec for {flag}"))
        };
        for flag in ENABLE_FLAGS {
            spec(flag);
        }
        assert!(
            spec("--device").contains(":_spectral_devices'"),
            "spectral.zsh does not complete --device to the devices"
        );
        let pair = format!(":({TOGGLE_ON} {TOGGLE_OFF})'");
        for flag in TOGGLE_FLAGS {
            assert!(
                spec(flag).contains(&pair),
                "spectral.zsh does not complete {flag} to {pair}"
            );
        }
        for option in GLOBAL_OPTIONS {
            assert!(
                zsh.contains(&format!(",{option}}}'[")),
                "spectral.zsh has no first-position spec for {option}"
            );
        }
    }

    /// [`GLOBAL_OPTIONS`] had no forward coverage at all: it appears only as
    /// an allow-list in the reverse scan, and an allow-list can never fail on
    /// a missing token. Deleting the man page's whole first-position block,
    /// or both fish registrations, or the `--help` options stanza left the
    /// suite green with the shipped surfaces no longer documenting how to
    /// get help or the version.
    #[test]
    fn every_global_option_is_documented_on_every_surface() {
        let help = help();
        let doc = include_str!("../docs/CLI.md");
        let man = unescape_roff(include_str!("../assets/spectral.1"));
        let options = man_section(&man, ".SS First-position options");
        let completions = fish_completions();

        for option in GLOBAL_OPTIONS {
            assert!(
                p(&[option]).is_ok(),
                "the parser no longer accepts {option} in first position"
            );
            assert!(
                help.contains(&format!(", {option} ")),
                "{option} is missing from the --help options stanza"
            );
            assert!(
                doc.contains(&format!("`spectral {option}`")),
                "{option} is missing from docs/CLI.md"
            );
            assert!(
                options.contains(&format!(" {option}\n")),
                "{option} is missing from the spectral.1 first-position block"
            );
            assert!(
                completions
                    .iter()
                    .any(|completion| completion.long_options.iter().any(|value| value == option)),
                "{option} is registered by no fish completion"
            );
        }
    }

    /// The man page restates the exit-code table in roff, where it cannot
    /// interpolate the constants any more than docs/CLI.md can. That table
    /// has had a test since it fell behind once; this one had nothing, so
    /// changing a code updated `--help`, failed the docs/CLI.md check, and
    /// left the page advertising the old number with the gate green.
    #[test]
    fn the_man_page_documents_the_same_exit_codes() {
        let man = unescape_roff(include_str!("../assets/spectral.1"));
        let table = man_section(&man, ".SH EXIT STATUS");
        for code in [EXIT_SUCCESS, EXIT_FAILURE, EXIT_USAGE_ERROR] {
            assert!(
                table.contains(&format!("\n.TP\n.B {code}\n")),
                "exit code {code} is missing from the spectral.1 EXIT STATUS block"
            );
        }
    }

    /// The summaries in [`COMMANDS`] are restated by hand on the man page and
    /// in the fish and zsh completions, which cannot interpolate them the way
    /// `--help` does, so this holds each to the same sentence. The page may
    /// say more than the summary, as its `status` entry does, but it has to
    /// open with it. Bash shows no descriptions, so it has none to hold.
    #[test]
    fn every_command_summary_reads_the_same_on_every_surface() {
        let man = unescape_roff(include_str!("../assets/spectral.1"));
        let commands = man_section(&man, ".SH COMMANDS");
        let completions = fish_completions();
        let zsh = include_str!("../assets/spectral.zsh");

        for (word, summary) in COMMANDS {
            let (_, entry) = commands
                .split_once(&format!("\n.TP\n.B {word}\n"))
                .unwrap_or_else(|| {
                    panic!("`{word}` is missing from the spectral.1 COMMANDS block")
                });
            let described = entry.lines().next().unwrap_or_default();
            assert!(
                described.starts_with(summary),
                "spectral.1 describes `{word}` as {described:?}, which does not open with {summary:?}"
            );
            assert!(
                completions.iter().any(|completion| {
                    completion.arguments.iter().any(|value| value == word)
                        && completion.description.as_deref() == Some(summary)
                }),
                "the fish completion for `{word}` does not carry its summary {summary:?}"
            );
            // Anchored to the `_describe` entry shape, so the summary has to
            // sit beside its own word.
            assert!(
                zsh.contains(&format!("\"{word}:{summary}\"")),
                "the zsh completion for `{word}` does not carry its summary {summary:?}"
            );
        }
    }

    /// The `--threshold` range and the on/off vocabulary were bare literals
    /// six and five times over. Widening the gate, or accepting
    /// `true`/`false`, updated the parser and `--help` together and left
    /// every other rendering advertising the old contract — with fish
    /// actively completing to a value set the parser rejects, which is worse
    /// than a stale sentence.
    #[test]
    fn the_references_restate_the_current_flag_vocabularies() {
        let man = unescape_roff(include_str!("../assets/spectral.1"));
        let doc = unescape_markdown(include_str!("../docs/CLI.md"));
        let range = threshold_choice();
        let toggle = toggle_choice();

        for (source, text) in [
            ("docs/CLI.md", doc.as_str()),
            ("assets/spectral.1", man.as_str()),
        ] {
            assert!(
                text.contains(&range),
                "{source} does not carry the current --threshold range {range}"
            );
            assert!(
                text.contains(&toggle),
                "{source} does not carry the current on/off vocabulary {toggle}"
            );
        }

        let completions = fish_completions();
        let offered: Vec<&str> = completions
            .iter()
            .filter(|completion| {
                completion
                    .long_options
                    .iter()
                    .any(|option| TOGGLE_FLAGS.contains(&option.as_str()))
            })
            .flat_map(|completion| completion.arguments.iter().map(String::as_str))
            .collect();
        assert_eq!(
            offered,
            [TOGGLE_ON, TOGGLE_OFF].repeat(TOGGLE_FLAGS.len()),
            "the fish completions offer a toggle value set the parser does not accept"
        );
    }

    /// Of the paths the FILES section names, the settings file and the socket
    /// take their last component from a constant in the module that builds
    /// them, so either can move without the page noticing.
    #[test]
    fn the_man_page_names_the_files_spectral_actually_uses() {
        let man = unescape_roff(include_str!("../assets/spectral.1"));
        let files = man_section(&man, ".SH FILES");
        for name in [persistence::SETTINGS_FILE_NAME, ipc::SOCKET_FILE_NAME] {
            assert!(
                files.contains(name),
                "`{name}` is missing from the spectral.1 FILES block"
            );
        }
    }

    /// The man page and docs/CLI.md restate the `--mic-name` rule in their own
    /// wording — roff markup and a table cell — where they cannot interpolate
    /// [`mic_name_rule`] the way [`help`] does. Relaxing the rule would
    /// otherwise leave both advertising a limit the parser no longer applies,
    /// which is exactly what the constant exists to prevent.
    ///
    /// Both halves of the rule are pinned. The length has a constant behind
    /// it; the character class is prose in [`mic_name_rule`] and hand-copied
    /// into both files, so it is lifted back out of the rule rather than
    /// spelled again here — allowing `.` or dropping `-` would otherwise
    /// update `--help` alone and leave both references advertising the old
    /// class.
    #[test]
    fn the_references_restate_the_current_mic_name_rule() {
        let man = unescape_roff(include_str!("../assets/spectral.1"));
        let doc = include_str!("../docs/CLI.md");
        let rule = mic_name_rule();
        let class = rule
            .split_once('[')
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(class, _)| format!("[{class}]"))
            .expect("mic_name_rule must name the character class it enforces");

        assert!(
            man.contains(&format!("1-{MIC_NAME_MAX_LEN} characters")),
            "spectral.1 does not carry the current mic-name limit"
        );
        assert!(
            doc.contains(&format!("at most {MIC_NAME_MAX_LEN} characters")),
            "docs/CLI.md does not carry the current mic-name limit"
        );
        assert!(
            man.contains(&class),
            "spectral.1 does not carry the current mic-name character class {class}"
        );
        assert!(
            doc.contains(&class),
            "docs/CLI.md does not carry the current mic-name character class {class}"
        );
    }

    /// The man page's `.TH` line carries the version, so it is one of the
    /// spots `packaging/bump-version.sh` moves; this is the check that fails
    /// the release if it ever stops moving with the rest.
    ///
    /// Anchored to that line rather than searched for anywhere in the file.
    /// An unanchored match is satisfied by any body text quoting the version
    /// — an EXAMPLES transcript of `spectral --version` would do it — while
    /// the header itself keeps the old number and `man`'s footer lies.
    #[test]
    fn the_man_page_version_matches_the_crate() {
        let man = include_str!("../assets/spectral.1");
        let th = man
            .lines()
            .next()
            .expect("spectral.1 must open with its .TH line");
        assert!(
            th.starts_with(".TH SPECTRAL 1 "),
            "spectral.1 no longer opens with a .TH line: {th}"
        );
        let version = env!("CARGO_PKG_VERSION");
        let expected = format!("\"spectral {version}\"");
        assert!(
            th.contains(&expected),
            "the spectral.1 .TH line does not carry {expected}"
        );
    }

    /// The other direction: a flag added to any surface but not to
    /// [`ENABLE_FLAGS`] fails here, so the table cannot fall behind the prose
    /// the way docs/CLI.md fell behind the exit codes.
    #[test]
    fn no_surface_documents_a_flag_the_table_does_not_carry() {
        for (source, text) in surfaces() {
            for word in text.split_whitespace() {
                let flag = word.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
                // Split on `=` the way `parse` does: both spellings name the
                // same flag, and without this, documenting the `--flag=value`
                // form the parser advertises would fail this test.
                let flag = flag.split_once('=').map_or(flag, |(name, _)| name);
                // Markdown rules (`---`) share the prefix but carry no name.
                if !flag.starts_with("--") || !flag.contains(|c: char| c.is_ascii_alphanumeric()) {
                    continue;
                }
                assert!(
                    ENABLE_FLAGS.contains(&flag) || GLOBAL_OPTIONS.contains(&flag),
                    "{source} documents {flag}, which is in neither ENABLE_FLAGS nor GLOBAL_OPTIONS"
                );
            }
        }
    }

    #[test]
    fn bare_invocation_is_gui() {
        assert_eq!(p(&[]), Ok(CliCommand::Gui));
    }

    #[test]
    fn help_and_version_accept_long_and_short_spellings() {
        assert_eq!(p(&["--help"]), Ok(CliCommand::Help));
        assert_eq!(p(&["-h"]), Ok(CliCommand::Help));
        assert_eq!(p(&["--version"]), Ok(CliCommand::Version));
        assert_eq!(p(&["-V"]), Ok(CliCommand::Version));
    }

    #[test]
    fn plain_subcommand_words_parse_to_their_commands() {
        assert_eq!(p(&["disable"]), Ok(CliCommand::Disable));
        assert_eq!(p(&["status"]), Ok(CliCommand::Status));
        assert_eq!(p(&["devices"]), Ok(CliCommand::Devices));
        assert_eq!(p(&["shutdown"]), Ok(CliCommand::Shutdown));
    }

    #[test]
    fn enable_without_flags_keeps_current_settings() {
        assert_eq!(
            p(&["enable"]),
            Ok(CliCommand::Enable {
                device_id: None,
                threshold: None,
                mic_name: None,
                rumble_filter: None,
                auto_level: None,
                system_default: None,
            })
        );
    }

    #[test]
    fn enable_flags_parse_identically_in_space_and_equals_forms() {
        let expected = Ok(CliCommand::Enable {
            device_id: Some(5),
            threshold: Some(70),
            mic_name: Some("My-Mic_2".to_string()),
            rumble_filter: Some(false),
            auto_level: Some(true),
            system_default: Some(false),
        });
        assert_eq!(
            p(&[
                "enable",
                "--device",
                "5",
                "--threshold",
                "70",
                "--mic-name",
                "My-Mic_2",
                "--rumble-filter",
                "off",
                "--auto-level",
                "on",
                "--system-default",
                "off"
            ]),
            expected
        );
        assert_eq!(
            p(&[
                "enable",
                "--device=5",
                "--threshold=70",
                "--mic-name=My-Mic_2",
                "--rumble-filter=off",
                "--auto-level=on",
                "--system-default=off"
            ]),
            expected
        );
    }

    #[test]
    fn toggle_flags_accept_only_on_or_off() {
        let rumble = |args: &[&str]| match p(args) {
            Ok(CliCommand::Enable { rumble_filter, .. }) => rumble_filter,
            other => panic!("expected Enable, got {other:?}"),
        };
        assert_eq!(rumble(&["enable", "--rumble-filter", "on"]), Some(true));
        assert_eq!(rumble(&["enable", "--rumble-filter", "off"]), Some(false));
        assert!(p(&["enable", "--rumble-filter", "true"]).is_err());
        assert!(p(&["enable", "--rumble-filter", "ON"]).is_err());
        assert!(p(&["enable", "--rumble-filter"]).is_err());
        assert!(p(&["enable", "--rumble-filter", "1"]).is_err());
        assert!(p(&["enable", "--rumble-filter=on", "--rumble-filter=on"]).is_err());
        assert!(p(&["enable", "--auto-level", "yes"]).is_err());
        assert!(p(&["enable", "--auto-level=on", "--auto-level=off"]).is_err());
        assert!(p(&["enable", "--system-default", "yes"]).is_err());
        assert!(p(&["enable", "--system-default=on", "--system-default=on"]).is_err());
    }

    #[test]
    fn threshold_bounds_are_inclusive() {
        assert!(p(&["enable", "--threshold", "0"]).is_ok());
        assert!(p(&["enable", "--threshold", "100"]).is_ok());
        assert!(p(&["enable", "--threshold", "101"]).is_err());
        assert!(p(&["enable", "--threshold", "-1"]).is_err());
    }

    #[test]
    fn invalid_flag_values_are_rejected() {
        assert!(p(&["enable", "--device", "abc"]).is_err());
        assert!(p(&["enable", "--mic-name", "bad name!"]).is_err());
        assert!(p(&["enable", "--mic-name", &"x".repeat(MIC_NAME_MAX_LEN + 1)]).is_err());
    }

    #[test]
    fn duplicate_and_valueless_flags_are_rejected() {
        assert!(p(&["enable", "--device", "1", "--device", "2"]).is_err());
        assert!(p(&["enable", "--device"]).is_err());
    }

    #[test]
    fn status_tells_an_idle_mic_from_one_in_use() {
        let cases = [
            (Status::Active, Some(true), Some("yes")),
            (Status::Active, Some(false), Some("no (idle)")),
            (Status::Inactive, Some(false), Some("no")),
            // A daemon from before the field cannot tell.
            (Status::Active, None, None),
        ];
        for (status, in_use, label) in cases {
            let state = DaemonState {
                status,
                in_use,
                ..state(None, None)
            };
            assert_eq!(describe_use(&state), label, "{status:?}, {in_use:?}");
        }
    }

    #[test]
    fn a_near_miss_is_offered_the_spelling_it_probably_meant() {
        assert_eq!(
            p(&["enalbe"]),
            Err("unknown command 'enalbe'; did you mean 'enable'?".to_string())
        );
        assert_eq!(
            p(&["enable", "--devcie", "3"]),
            Err("unexpected argument '--devcie'; did you mean '--device'?".to_string())
        );
        // First position parses `--help` and `--version` too, so a typo of
        // either is a near miss there even though `enable` never sees them.
        assert_eq!(
            p(&["--hlep"]),
            Err("unknown command '--hlep'; did you mean '--help'?".to_string())
        );
        assert_eq!(
            p(&["--verison"]),
            Err("unknown command '--verison'; did you mean '--version'?".to_string())
        );
    }

    #[test]
    fn a_word_too_far_from_any_command_is_offered_nothing() {
        // Far enough away that a hint would be a guess, not a correction.
        assert_eq!(
            p(&["frobnicate"]),
            Err("unknown command 'frobnicate'".to_string())
        );
        // Short inputs get a budget of 1, so two edits is already too many.
        assert_eq!(p(&["stat"]), Err("unknown command 'stat'".to_string()));
        assert_eq!(
            p(&["enable", "--zzz"]),
            Err("unexpected argument '--zzz'".to_string())
        );
    }

    /// A budget read off the input alone grows with it, so a long flag
    /// nobody recognizes can reach a candidate that means something else
    /// entirely. These sit four and three edits away — far enough that the
    /// hint would send the reader to the wrong flag.
    #[test]
    fn a_long_unknown_flag_does_not_buy_itself_a_wider_guess() {
        assert_eq!(
            p(&["enable", "--device-name", "foo"]),
            Err("unexpected argument '--device-name'".to_string())
        );
        assert_eq!(
            p(&["enable", "--gate-level", "on"]),
            Err("unexpected argument '--gate-level'".to_string())
        );
    }

    #[test]
    fn every_subcommand_and_flag_suggests_itself_from_a_single_edit() {
        for word in SUBCOMMANDS {
            let typo: String = word
                .char_indices()
                .filter(|&(i, _)| i != 1)
                .map(|(_, c)| c)
                .collect();
            assert_eq!(
                suggest(&typo, &SUBCOMMANDS),
                Some(word),
                "dropping a character from `{word}` no longer resolves back to it"
            );
        }
        for flag in ENABLE_FLAGS {
            let typo: String = flag
                .char_indices()
                .filter(|&(i, _)| i != 3)
                .map(|(_, c)| c)
                .collect();
            assert_eq!(
                suggest(&typo, &ENABLE_FLAGS),
                Some(flag),
                "dropping a character from `{flag}` no longer resolves back to it"
            );
        }
    }

    #[test]
    fn edit_distance_counts_insertions_deletions_and_substitutions() {
        let cases = [
            ("", "", 0),
            ("enable", "enable", 0),
            ("enable", "", 6),
            ("", "enable", 6),
            ("enalbe", "enable", 2),
            ("kitten", "sitting", 3),
            // Non-ASCII must count characters, not bytes.
            ("café", "cafe", 1),
        ];
        for (a, b, want) in cases {
            assert_eq!(edit_distance(a, b), want, "edit_distance({a:?}, {b:?})");
            assert_eq!(edit_distance(b, a), want, "edit_distance({b:?}, {a:?})");
        }
    }

    #[test]
    fn unknown_tokens_are_rejected() {
        assert!(p(&["frobnicate"]).is_err());
        assert!(p(&["Enable"]).is_err());
        assert!(p(&["enable", "--frob"]).is_err());
        assert!(p(&["enable", "extra"]).is_err());
        assert!(p(&["status", "extra"]).is_err());
    }

    #[test]
    fn non_utf8_argument_is_an_error() {
        use std::os::unix::ffi::OsStringExt;
        assert!(parse([OsString::from_vec(vec![0xFF])]).is_err());
    }
}
