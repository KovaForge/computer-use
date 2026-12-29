//! `hypr-computer update [ARGS...]` and `hypr-computer uninstall [ARGS...]`:
//! run the installer of this install, the `install.sh` next to the CLI, as
//! `bash install.sh --update ARGS...` or `--uninstall ARGS...`. The update
//! downloads the release, checks it, and puts back what was here if the check
//! fails; the uninstall removes this install and keeps the user's data.

use std::path::Path;
use std::process::{Command, ExitCode};

use domain::channel::Channel;

const WEB: &str = "curl -fsSL malik-na.github.io/hypr-computer | bash";

#[derive(Clone, Copy)]
pub enum Job {
    Update,
    Uninstall,
}

pub fn run(job: Job, args: &[String]) -> ExitCode {
    let forwarded = match job {
        Job::Update => match normalize_update_args(args) {
            Ok(forwarded) => forwarded,
            Err(why) => {
                eprintln!("hypr-computer: {why}");
                return ExitCode::from(2);
            }
        },
        Job::Uninstall => args.to_vec(),
    };
    let installer = match std::env::current_exe() {
        Ok(cli) => {
            let cli = std::fs::canonicalize(&cli).unwrap_or(cli);
            cli.parent().unwrap_or(Path::new("/")).join("install.sh")
        }
        Err(e) => return fail(&format!("can't find my own program: {e}")),
    };
    let (flag, instead) = match job {
        Job::Update => (
            "--update",
            format!("this install can't update itself; install the latest release with: {WEB}"),
        ),
        Job::Uninstall => (
            "--uninstall",
            format!("uninstall without it with: {WEB} -s -- --uninstall"),
        ),
    };
    if !installer.is_file() {
        return fail(&format!(
            "there is no installer at {}, so {instead}",
            installer.display()
        ));
    }
    match Command::new("bash")
        .arg(&installer)
        .arg(flag)
        .args(&forwarded)
        .status()
    {
        Ok(status) => status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from),
        Err(e) => fail(&format!("can't run bash {}: {e}", installer.display())),
    }
}

fn normalize_update_args(args: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::with_capacity(args.len());
    let mut chosen: Option<Channel> = None;
    let mut has_ref = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if let Some(raw) = arg.strip_prefix("--channel=") {
            let ch = parse_channel(raw)?;
            record_channel(&mut chosen, &mut out, ch)?;
        } else if arg == "--channel" {
            i += 1;
            let Some(raw) = args.get(i).map(String::as_str) else {
                return Err("--channel requires a value: stable, rc, or edge".to_owned());
            };
            let ch = parse_channel(raw)?;
            record_channel(&mut chosen, &mut out, ch)?;
        } else if arg == "--pre" {
            record_channel(&mut chosen, &mut out, Channel::Rc)?;
        } else {
            if arg.starts_with("--ref=") || arg == "--ref" {
                has_ref = true;
            }
            out.push(arg.to_owned());
        }
        i += 1;
    }
    if chosen.is_some() && has_ref {
        return Err("cannot combine --channel/--pre with --ref".to_owned());
    }
    Ok(out)
}

fn parse_channel(raw: &str) -> Result<Channel, String> {
    Channel::parse(raw)
        .map_err(|_| format!("invalid release channel '{raw}': expected stable, rc, or edge"))
}

fn record_channel(
    chosen: &mut Option<Channel>,
    out: &mut Vec<String>,
    ch: Channel,
) -> Result<(), String> {
    if let Some(prev) = *chosen
        && prev != ch
    {
        return Err(format!("conflicting release channels: '{prev}' and '{ch}'"));
    }
    if chosen.is_none() {
        out.push(format!("--channel={ch}"));
    }
    *chosen = Some(ch);
    Ok(())
}

fn fail(message: &str) -> ExitCode {
    eprintln!("hypr-computer: {message}");
    ExitCode::FAILURE
}
