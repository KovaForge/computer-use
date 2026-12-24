//! `hypr-computer profile new|list|delete <name>`: the user's saved browser
//! profiles. They are folders in the user's data, so these work whether or
//! not the daemon runs.

use std::process::ExitCode;

use adapters::profiles::ProfileStore;
use domain::paths;
use domain::profiles::ProfileName;

pub const USAGE: &str =
    "  profile new <name>     make a browser profile; sign in to sites in it by taking over
  profile list           list the profiles
  profile delete <name>  delete a profile, with its logins";

enum Asked {
    New(ProfileName),
    List,
    Delete(ProfileName),
}

/// Runs `profile <args>`; `None` if they aren't one of its forms.
pub fn run(args: &[String]) -> Option<ExitCode> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (command, name) = match words.as_slice() {
        ["list"] => return Some(answer(Asked::List)),
        [command @ ("new" | "delete"), name] => (*command, *name),
        _ => return None,
    };
    let name = match ProfileName::parse(name) {
        Ok(name) => name,
        Err(why) => {
            eprintln!("{why}");
            return Some(ExitCode::from(2));
        }
    };
    Some(answer(if command == "new" {
        Asked::New(name)
    } else {
        Asked::Delete(name)
    }))
}

fn answer(asked: Asked) -> ExitCode {
    let Some(dir) = paths::profiles_dir(
        std::env::var_os("XDG_DATA_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    ) else {
        eprintln!("HOME is not set to an absolute path, so there is nowhere to keep profiles");
        return ExitCode::FAILURE;
    };
    let store = ProfileStore::new(dir);
    let done = match asked {
        Asked::New(name) => store
            .create(&name)
            .map(|_| format!("Made profile {name}. An agent uses it when told its name.")),
        Asked::Delete(name) => store
            .delete(&name)
            .map(|()| format!("Deleted profile {name}.")),
        Asked::List => store.list().map(|names| {
            names
                .iter()
                .map(ProfileName::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        }),
    };
    match done {
        Ok(text) if text.is_empty() => ExitCode::SUCCESS,
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
