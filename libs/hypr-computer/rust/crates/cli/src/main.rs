//! hypr-computer: the user's commands. The daemon owns every agent's
//! session, so each command asks it, on its control socket, and prints the
//! answer. Without a daemon, no agent is working. `allow` and `profile` are
//! the exceptions: the limits are a file the daemon reads (`allow.rs`),
//! profiles are the user's folders (`profile.rs`), `check` tests the install
//! itself (`check.rs`), and `version` is this build's.
#![forbid(unsafe_code)]

mod allow;
mod check;
mod installer;
mod profile;
mod register;
mod skill;

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;
use std::time::Duration;

use domain::control::{Command, Reply};
use domain::paths;

/// How long the daemon may take to answer. A stop answers once every call
/// in progress has given way, and launching an app can take 13 s.
const ANSWER_TIME: Duration = Duration::from_secs(30);

const COMMANDS: &str = "usage: hypr-computer <command>

  update [ARGS]    install the latest release on your channel (stable, rc, or edge);
                   if it fails its self-check, the version you have now is put back
                   (ARGS: --channel=stable|rc|edge, --pre, --ref=TAG, --restart, --dry-run)
  check            check that this install works (it clicks nothing, types nothing)
  uninstall [ARGS] remove this install and every agent's registration of it; your
                   saved browser profiles, settings and logs stay (ARGS: --yes, --dry-run)
  version          print this version (and channel when not on stable)

  watch            show the agents' screens (workspace 10)
  stop             stop every agent, and every one that starts, until resume
  resume           let every agent go on
  status           show which agents are working, stopped or taken over
  stop <agent>     stop the agents of that name, or that session number
  resume <agent>   let them go on
  take <agent>     take over that agent's screen: your pointer and keys go to it
  give             hand back the agent's screen you took over
  log <agent>      show what the agents of that name, or that session number, did

  allow APP[,APP...]... [--sites SITE[,SITE...]] [--for DURATION]
                   let every agent use only these apps (`browser` is the one
                   open_url starts), and its browser only these sites
  allow --sites SITE[,SITE...] [--for DURATION]
  allow --read-only [--for DURATION]
                   let every agent only look at its screen
  allow [--list]   show the limits in force
  allow --off      lift every limit

  Each allow replaces the limits before it. --for (30m, 2h, 1h30m) ends
  them after that long. Password managers are never allowed.";

fn main() -> ExitCode {
    let usage = format!(
        "{COMMANDS}\n{}\n{}\n{}",
        profile::USAGE,
        register::USAGE,
        skill::USAGE
    );
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [word, rest @ ..] = args.as_slice()
        && word == "allow"
    {
        return allow::run(rest, &usage);
    }
    let command = match args.as_slice() {
        [help] if ["help", "-h", "--help"].contains(&help.as_str()) => {
            println!("{usage}");
            return ExitCode::SUCCESS;
        }
        [word] if word == "check" => return check::run(),
        [word] if word == "version" => {
            println!("{}", display_version());
            return ExitCode::SUCCESS;
        }
        [word, rest @ ..] if word == "update" => {
            return installer::run(installer::Job::Update, rest);
        }
        [word, rest @ ..] if word == "uninstall" => {
            return installer::run(installer::Job::Uninstall, rest);
        }
        [word, rest @ ..] if word == "register" => {
            return register::run(rest).unwrap_or_else(|| {
                eprintln!("{usage}");
                ExitCode::from(2)
            });
        }
        [word, rest @ ..] if word == "profile" => {
            return profile::run(rest).unwrap_or_else(|| {
                eprintln!("{usage}");
                ExitCode::from(2)
            });
        }
        [word, rest @ ..] if word == "skill" => {
            return skill::run(rest).unwrap_or_else(|| {
                eprintln!("{usage}");
                ExitCode::from(2)
            });
        }
        [word] => Command::parse(word),
        // An agent's name may be several words.
        [word, agent @ ..] if !agent.join("").trim().is_empty() => {
            Command::parse(&format!("{word} {}", agent.join(" ")))
        }
        _ => None,
    };
    let Some(command) = command else {
        eprintln!("{usage}");
        return ExitCode::from(2);
    };
    match ask(command) {
        Ok(Reply::Done(text)) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Ok(Reply::Refused(text)) => fail(&text),
        Err(why) => fail(&why),
    }
}

fn ask(command: Command) -> Result<Reply, String> {
    let socket = paths::control_socket(std::env::var_os("XDG_RUNTIME_DIR").as_deref())
        .map_err(|e| e.to_string())?;
    let mut stream = match UnixStream::connect(&socket) {
        Ok(stream) => stream,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Err("No agent is working: hypr-computer's daemon isn't running.".to_owned());
        }
        Err(e) => {
            return Err(format!(
                "can't reach the daemon at {}: {e}",
                socket.display()
            ));
        }
    };
    let broke = |e: io::Error| format!("the daemon didn't answer: {e}");
    stream.set_read_timeout(Some(ANSWER_TIME)).map_err(broke)?;
    stream.write_all(command.line().as_bytes()).map_err(broke)?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(broke)?;
    Reply::parse(&line).ok_or_else(|| format!("the daemon answered {:?}", line.trim_end()))
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::FAILURE
}

fn display_version() -> String {
    let build_version = std::env::current_exe()
        .ok()
        .and_then(|exe| {
            let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
            exe.parent().map(paths::build_version_file)
        })
        .and_then(|path| std::fs::read_to_string(path).ok());
    let saved_channel = paths::channel_file(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
    .and_then(|path| std::fs::read_to_string(path).ok())
    .and_then(|text| domain::channel::Channel::parse_saved(&text));
    domain::channel::format_version(
        env!("CARGO_PKG_VERSION"),
        build_version.as_deref(),
        saved_channel,
    )
}
