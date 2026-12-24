//! #38: running the suites on either renderer. Every harness's commands get
//! `HC_TEST_RENDERER` (`auto`, `gles` or `pixman`) as `HYPR_COMPUTER_RENDERER`,
//! which the daemon passes to its screens. Unset: the screen's default,
//! `auto`. With `gles` or `pixman`, each test whose daemon ran the real
//! screen checks, once the daemon is gone, that the screen said it rendered
//! with that renderer (`hypr-computer-screen: renderer <name>`, see
//! `spec38/mod.rs`), so a run on one path can't quietly be a run on the
//! other. A test that sets `HYPR_COMPUTER_RENDERER` itself is checked
//! against its own value; one whose daemon runs another screen program
//! (`HYPR_COMPUTER_SCREEN`) isn't checked.
//!
//! To run the suites on both paths, on the GPU test machine:
//!
//! ```text
//! HC_TEST_RENDERER=pixman cargo test --workspace
//! HC_TEST_RENDERER=gles HC_REQUIRE_GPU=1 cargo test --workspace
//! ```
//!
//! The click, move, drag, scroll, type and key suites (spec25), the
//! screenshot and screen suites (`support`), the live-view suites
//! (`view_support`) and the take-over suites must pass on both. Same
//! results means the same behaviour (clicks land, screenshots and the view
//! show the app), not the same pixels: Chromium, say, rasterises differently
//! on each.

use std::process::Command;

const VAR: &str = "HYPR_COMPUTER_RENDERER";

/// `HC_TEST_RENDERER`, checked.
pub fn wanted() -> Option<String> {
    let value = std::env::var("HC_TEST_RENDERER").ok()?;
    assert!(
        ["auto", "gles", "pixman"].contains(&value.as_str()),
        "HC_TEST_RENDERER={value}: use auto, gles or pixman"
    );
    Some(value)
}

/// Passes the run's renderer to `cmd`.
pub fn apply(cmd: &mut Command) {
    if let Some(renderer) = wanted() {
        cmd.env(VAR, renderer);
    }
}

/// What a daemon's real screens must say they render with.
pub struct Check(Option<String>);

impl Check {
    /// For a daemon started with `cmd`.
    pub fn of(cmd: &Command) -> Check {
        let var = |name: &str| {
            cmd.get_envs()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        Check(
            var(VAR)
                .filter(|r| r == "gles" || r == "pixman")
                .filter(|_| var("HYPR_COMPUTER_SCREEN").is_none()),
        )
    }

    /// Fails the test if a screen started and didn't say it used the
    /// renderer; `log` is the daemon's whole log, read once it's gone.
    pub fn verify(&self, log: &str) {
        let Some(want) = &self.0 else { return };
        if std::thread::panicking() || !log.contains("screen ready") {
            return;
        }
        let said = format!("hypr-computer-screen: renderer {want}");
        assert!(
            log.lines().any(|l| l.contains(&said)),
            "{VAR}={want}, but the agent's screen never said {said:?}; the daemon's log:\n{log}"
        );
    }
}
