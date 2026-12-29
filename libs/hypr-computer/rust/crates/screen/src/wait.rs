//! Bounded, stop-aware polling for [`ports::Screen::wait_for`].
//!
//! Checks the requested condition(s) immediately, then polls every
//! [`POLL_INTERVAL`] up to `timeout_ms` while sleeping in [`STOP_POLL`] slices
//! so `hypr-computer stop` cancels promptly. Expensive CDP/AT-SPI walks are
//! skipped on ticks where the compositor's commit count and front window have
//! not changed (with a slow [`A11Y_FALLBACK_POLL`] safety re-check for
//! non-visual accessibility updates).

use std::borrow::Cow;
use std::time::{Duration, Instant};

use ports::{Control, InputGate, ScreenError, WaitCondition, WaitOutcome};

use crate::a11y::normalize_ws;
use crate::process::ScreenChild;

/// How often `wait_for` polls the screen between ticks.
const POLL_INTERVAL: Duration = Duration::from_millis(120);
/// Short sleep slice while waiting between ticks so `gate.stopped()` aborts promptly.
const STOP_POLL: Duration = Duration::from_millis(10);
/// Fallback interval to re-check accessibility even when `status.commits` has
/// not advanced (covers non-visual ARIA updates or delayed AT-SPI events).
const A11Y_FALLBACK_POLL: Duration = Duration::from_millis(1000);
/// Bounds on `timeout_ms` enforced defensively at the screen layer too.
const MIN_TIMEOUT_MS: u32 = 500;
const MAX_TIMEOUT_MS: u32 = 30_000;

fn stopped_err() -> ScreenError {
    ScreenError("the wait was stopped".to_owned())
}

fn norm_lc(s: &str) -> String {
    normalize_ws(s).to_lowercase()
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Strips any embedded `userinfo@` from `url`'s authority so credentials are
/// never echoed in `WaitOutcome::detail` or matched by `url_contains`.
fn redact_userinfo(url: &str) -> Cow<'_, str> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Cow::Borrowed(url);
    };
    let auth_end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(auth_end);
    match authority.rsplit_once('@') {
        Some((_, host_port)) => Cow::Owned(format!("{scheme}://{host_port}{suffix}")),
        None => Cow::Borrowed(url),
    }
}

/// Matches a control by name or non-secret value, mirroring `controls(find=...)`
/// while never inspecting secret/password field values.
fn control_matches(control: &Control, query_lc: &str) -> bool {
    norm_lc(&control.name).contains(query_lc)
        || (!control.secret
            && control
                .value
                .as_deref()
                .is_some_and(|v| norm_lc(v).contains(query_lc)))
}

fn describe(condition: &WaitCondition, matched_url: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(text) = &condition.text {
        parts.push(format!("text {text:?}"));
    }
    if let Some(text_gone) = &condition.text_gone {
        parts.push(format!("text_gone {text_gone:?}"));
    }
    if let Some(control) = &condition.control {
        parts.push(format!("control {control:?}"));
    }
    if let Some(control_gone) = &condition.control_gone {
        parts.push(format!("control_gone {control_gone:?}"));
    }
    if let Some(url_contains) = &condition.url_contains {
        match matched_url {
            Some(url) => parts.push(format!("url_contains {url_contains:?} ({url})")),
            None => parts.push(format!("url_contains {url_contains:?}")),
        }
    }
    if condition.screen_change {
        parts.push("screen_change".to_owned());
    }
    parts.join(" and ")
}

/// Sleeps until `until`, waking early and returning `true` if `gate` stops.
async fn sleep_until_or_stopped(until: Instant, gate: &dyn InputGate) -> bool {
    while !gate.stopped() {
        let now = Instant::now();
        if now >= until {
            return false;
        }
        tokio::time::sleep((until - now).min(STOP_POLL)).await;
    }
    true
}

impl ScreenChild {
    /// Waits until all requested conditions in `condition` hold simultaneously,
    /// or until `condition.timeout_ms` elapses, aborting promptly when `gate`
    /// reports a user stop.
    pub(crate) async fn wait_for_condition(
        &self,
        condition: WaitCondition,
        gate: &dyn InputGate,
    ) -> Result<WaitOutcome, ScreenError> {
        if gate.stopped() {
            return Err(stopped_err());
        }
        if !condition.has_condition() {
            return Err(ScreenError(
                "at least one wait condition is required".to_owned(),
            ));
        }

        let timeout_ms = condition.timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
        let start = Instant::now();
        let deadline = start + Duration::from_millis(u64::from(timeout_ms));

        let text_q = condition.text.as_deref().map(norm_lc);
        let text_gone_q = condition.text_gone.as_deref().map(norm_lc);
        let control_q = condition.control.as_deref().map(norm_lc);
        let control_gone_q = condition.control_gone.as_deref().map(norm_lc);
        let url_q = condition.url_contains.as_deref().map(str::to_lowercase);

        let needs_text = text_q.is_some() || text_gone_q.is_some();
        let needs_controls = control_q.is_some() || control_gone_q.is_some();

        let initial = self.status().await?;
        let (initial_commits, initial_front) = (initial.commits, initial.front);
        let (mut last_commits, mut last_front) = (initial_commits, initial_front);

        let mut first_tick = true;
        let mut last_a11y_at = start;
        let mut text_ok = !needs_text;
        let mut controls_ok = !needs_controls;
        let mut screen_changed = !condition.screen_change;

        loop {
            if gate.stopped() {
                return Err(stopped_err());
            }

            let (commits, front) = if first_tick {
                (initial_commits, initial_front)
            } else {
                let status = self.status().await?;
                (status.commits, status.front)
            };

            let frame_changed = !first_tick && (commits != last_commits || front != last_front);
            if condition.screen_change
                && !first_tick
                && (commits > initial_commits || front != initial_front)
            {
                screen_changed = true;
            }

            let walk_a11y = (needs_text || needs_controls)
                && (first_tick || frame_changed || last_a11y_at.elapsed() >= A11Y_FALLBACK_POLL);

            if walk_a11y {
                if needs_text {
                    let raw = self.read_screen_full_text().await?;
                    if gate.stopped() {
                        return Err(stopped_err());
                    }
                    let haystack = raw.as_deref().map(norm_lc);
                    let has = text_q
                        .as_deref()
                        .is_none_or(|q| haystack.as_deref().is_some_and(|h| h.contains(q)));
                    let gone = text_gone_q
                        .as_deref()
                        .is_none_or(|q| !haystack.as_deref().is_some_and(|h| h.contains(q)));
                    text_ok = has && gone;
                }
                if needs_controls {
                    let list = self.controls_snapshot().await?;
                    if gate.stopped() {
                        return Err(stopped_err());
                    }
                    let has = control_q.as_deref().is_none_or(|q| {
                        list.as_deref()
                            .is_some_and(|cs| cs.iter().any(|c| control_matches(c, q)))
                    });
                    let gone = control_gone_q.as_deref().is_none_or(|q| {
                        !list
                            .as_deref()
                            .is_some_and(|cs| cs.iter().any(|c| control_matches(c, q)))
                    });
                    controls_ok = has && gone;
                }
                last_a11y_at = Instant::now();
            }

            if frame_changed {
                last_commits = commits;
                last_front = front;
            }
            first_tick = false;

            let (url_ok, matched_url) = if let Some(q) = url_q.as_deref() {
                let current_url = self.active_browser_url().await;
                if gate.stopped() {
                    return Err(stopped_err());
                }
                let safe_url = current_url
                    .as_deref()
                    .map(|u| redact_userinfo(u).into_owned());
                let ok = safe_url
                    .as_deref()
                    .is_some_and(|u| u.to_lowercase().contains(q));
                (ok, if ok { safe_url } else { None })
            } else {
                (true, None)
            };

            if text_ok && controls_ok && url_ok && screen_changed {
                return Ok(WaitOutcome {
                    matched: true,
                    elapsed_ms: elapsed_ms(start),
                    detail: describe(&condition, matched_url.as_deref()),
                });
            }

            let now = Instant::now();
            if now >= deadline {
                return Ok(WaitOutcome {
                    matched: false,
                    elapsed_ms: elapsed_ms(start),
                    detail: describe(&condition, None),
                });
            }

            let wake = (now + POLL_INTERVAL).min(deadline);
            if sleep_until_or_stopped(wake, gate).await {
                return Err(stopped_err());
            }
        }
    }
}
