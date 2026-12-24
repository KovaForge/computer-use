//! `hypr-computer update [ARGS...]` and `hypr-computer uninstall [ARGS...]`:
//! run the installer of this install, the `install.sh` next to the CLI, as
//! `bash install.sh --update ARGS...` or `--uninstall ARGS...`. The update
//! downloads the release, checks it, and puts back what was here if the check
//! fails; the uninstall removes this install and keeps the user's data.

use std::path::Path;
use std::process::{Command, ExitCode};

const WEB: &str = "curl -fsSL malik-na.github.io/hypr-computer | bash";

#[derive(Clone, Copy)]
pub enum Job {
    Update,
    Uninstall,
}

pub fn run(job: Job, args: &[String]) -> ExitCode {
    let installer = match std::env::current_exe() {
        Ok(cli) => cli.parent().unwrap_or(Path::new("/")).join("install.sh"),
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
        .args(args)
        .status()
    {
        Ok(status) => status
            .code()
            .and_then(|code| u8::try_from(code).ok())
            .map_or(ExitCode::FAILURE, ExitCode::from),
        Err(e) => fail(&format!("can't run bash {}: {e}", installer.display())),
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("hypr-computer: {message}");
    ExitCode::FAILURE
}
