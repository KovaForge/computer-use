//! Live (#36), #34: the action log keeps what a real Claude Code did, for
//! the user only, but never what it typed nor a page's query; and nothing
//! else the daemon keeps or prints has them either.
//! See rust/tests/live/mod.rs for the world it runs in.
#![forbid(unsafe_code)]

#[path = "../live/mod.rs"]
mod live;
#[path = "../support/mod.rs"]
mod support;
#[path = "../view_support/mod.rs"]
mod view_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use live::claude::steps;
use live::{Live, bin, token};

/// The files under `dir` (recursively) that contain `needle`.
fn files_with(dir: &Path, needle: &str) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            found.extend(files_with(&path, needle));
        } else if meta.is_file()
            && fs::read(&path)
                .is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes()))
        {
            found.push(path.display().to_string());
        }
    }
    found
}

#[test]
#[ignore = "live: run with tests/live/run.sh"]
fn the_action_log_keeps_what_an_agent_did_but_never_what_it_typed() {
    let live = Live::start();
    let typed = token("hcTyped");
    let query = token("hcQuery");
    let log = live.app_log();
    let page = format!("log-page?q={query}");
    let claude = live.run_claude(&steps(&[
        "screenshot".to_owned(),
        format!(
            "launch_app with app \"{}\" and args [\"--log\", \"{}\"]",
            bin("hc-test-app").display(),
            log.path().display()
        ),
        format!("type with text \"{typed}\""),
        format!("open_url with url \"{}\"", live.web.url(&page)),
        "screenshot".to_owned(),
    ]));
    for tool in ["type", "open_url"] {
        let call = claude.only(tool);
        assert!(
            call.ok(),
            "{tool} failed: {}\n{}",
            call.text,
            claude.describe()
        );
    }
    assert!(
        live.web.requests().iter().any(|r| r.path.contains(&query)),
        "the page with the query was never asked for: {:?}",
        live.web.requests()
    );

    let shown = live.user_runs(&["log", "claude-code"]);
    for tool in ["screenshot", "launch_app", "type", "open_url"] {
        assert!(
            shown.contains(tool),
            "`hypr-computer log claude-code` must show the {tool} call:\n{shown}"
        );
    }
    assert!(
        shown.contains(&format!("{} characters", typed.chars().count())),
        "the log must give typed text by its length:\n{shown}"
    );

    // The session ended with Claude Code, so its screen and browser are gone.
    let root = live.root();
    let state = live.state_dir().join("hypr-computer");
    for dir in [&state, &state.join("log")] {
        let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "{} must be the user's only", dir.display());
    }
    let logs: Vec<_> = fs::read_dir(state.join("log"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert!(!logs.is_empty(), "there is no action log");
    for file in &logs {
        let mode = fs::metadata(file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{} must be the user's only", file.display());
    }

    // Everything of the scenario's is searched (the daemon's state, config,
    // runtime dir, home and output, the bus's dir) but what the test itself
    // keeps: Claude Code's transcript and config, and the test app's log.
    let ours = |f: &String| {
        let name = Path::new(f)
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        name.starts_with("claude-") || name.starts_with("mcp-") || name.starts_with("app-")
    };
    let leaks: Vec<String> = [typed.as_str(), query.as_str()]
        .iter()
        .flat_map(|needle| files_with(&root, needle))
        .filter(|f| !ours(f))
        .collect();
    assert!(
        leaks.is_empty(),
        "what the agent typed, or the page's query, was kept in: {leaks:?}"
    );
    live.end();
}
