//! Unit & registry-level tests for `request_takeover` (schema, argument
//! sanitization/validation, outcomes, default screenshot behavior, read-only
//! refusal). Runs on all platforms without needing Wayland/Hyprland.
#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use domain::limits::{Action as LimitAction, Refusal as LimitRefusal};
use ports::{Action, AppCommand, BoxFuture, Launched, Png, Screen, ScreenError, TakeOverOutcome};
use serde_json::{Map, Value, json};
use tools::{Admit, CallError, Content, Registry};

struct FakeScreen;

impl Screen for FakeScreen {
    fn screenshot(&self) -> BoxFuture<'_, Result<Png, ScreenError>> {
        Box::pin(async { Ok(Png(vec![1, 2, 3, 4])) })
    }

    fn act(&self, _action: Action) -> BoxFuture<'_, Result<(), ScreenError>> {
        Box::pin(async { Ok(()) })
    }

    fn launch(&self, _app: AppCommand) -> BoxFuture<'_, Result<Launched, ScreenError>> {
        Box::pin(async { Err(ScreenError("unused".to_owned())) })
    }
}

struct FakeSession {
    outcome: Result<TakeOverOutcome, String>,
    read_only: bool,
    seen: Mutex<Vec<(String, Duration)>>,
}

impl FakeSession {
    fn new(outcome: Result<TakeOverOutcome, String>) -> Self {
        Self {
            outcome,
            read_only: false,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn read_only() -> Self {
        Self {
            outcome: Ok(TakeOverOutcome::HandedBack),
            read_only: true,
            seen: Mutex::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<(String, Duration)> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Admit for FakeSession {
    fn admit(&self) -> BoxFuture<'_, Result<Arc<dyn Screen>, String>> {
        Box::pin(async { Ok(Arc::new(FakeScreen) as Arc<dyn Screen>) })
    }

    fn allows(&self, action: LimitAction<'_>) -> Result<(), LimitRefusal> {
        if self.read_only && !matches!(action, LimitAction::Look) {
            return Err(LimitRefusal::ReadOnly);
        }
        Ok(())
    }

    fn request_takeover(
        &self,
        reason: String,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<TakeOverOutcome, String>> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((reason, timeout));
        let outcome = self.outcome.clone();
        Box::pin(async move { outcome })
    }
}

fn map(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

#[test]
fn schema_defaults_screenshot_to_true_and_lists_before_batch() {
    let reg = Registry::builtin();
    let specs = reg.list();
    let names: Vec<&str> = specs.iter().map(|s| s.name).collect();
    assert_eq!(names.last(), Some(&"batch"), "batch must stay last");
    let pos = names
        .iter()
        .position(|&n| n == "request_takeover")
        .expect("request_takeover must be registered");
    assert!(pos < names.len() - 1);
    assert!(
        !reg.only_reads("request_takeover"),
        "request_takeover must not be readOnlyHint"
    );

    let spec = &specs[pos];
    let desc = spec.description.to_lowercase();
    assert!(
        desc.contains("screenshot"),
        "description must mention screenshot: {desc}"
    );
    let props = &spec.input_schema["properties"];
    assert_eq!(props["reason"]["type"], json!("string"));
    assert_eq!(props["timeout_s"]["type"], json!("integer"));
    assert_eq!(props["timeout_s"]["default"], json!(300));
    assert_eq!(props["timeout_s"]["minimum"], json!(30));
    assert_eq!(props["timeout_s"]["maximum"], json!(600));
    assert_eq!(props["screenshot"]["type"], json!("boolean"));
    assert_eq!(props["screenshot"]["default"], json!(true));
    assert_eq!(spec.input_schema["required"], json!(["reason"]));
}

#[tokio::test]
async fn reason_sanitization_and_validation() {
    let reg = Registry::builtin();
    let session = FakeSession::new(Ok(TakeOverOutcome::HandedBack));

    // Multiline + control characters are sanitized to a clean single line.
    let out = reg
        .call(
            &session,
            "request_takeover",
            map(json!({
                "reason": "  Enter 2FA\ncode\r\t\x1b\x07now  ",
                "screenshot": false
            })),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{out:?}");
    assert_eq!(
        session.seen(),
        vec![("Enter 2FA code now".to_owned(), Duration::from_secs(300))]
    );

    // Invalid reasons are rejected as InvalidArguments.
    for bad in [
        json!({}),
        json!({"reason": ""}),
        json!({"reason": "   \n\t\x00\x1b  "}),
        json!({"reason": 42}),
        json!({"reason": "a".repeat(201)}),
    ] {
        let err = reg
            .call(&session, "request_takeover", map(bad.clone()))
            .await;
        assert!(
            matches!(err, Err(CallError::InvalidArguments(_))),
            "expected InvalidArguments for {bad}, got {err:?}"
        );
    }

    // Invalid timeout_s bounds are rejected.
    for bad in [
        json!({"reason": "help", "timeout_s": 29}),
        json!({"reason": "help", "timeout_s": 601}),
        json!({"reason": "help", "timeout_s": "60"}),
    ] {
        let err = reg
            .call(&session, "request_takeover", map(bad.clone()))
            .await;
        assert!(
            matches!(err, Err(CallError::InvalidArguments(_))),
            "expected InvalidArguments for {bad}, got {err:?}"
        );
    }

    // Boundary values 30 and 600 are accepted.
    for secs in [30u64, 600] {
        let s = FakeSession::new(Ok(TakeOverOutcome::HandedBack));
        let out = reg
            .call(
                &s,
                "request_takeover",
                map(json!({"reason": "x".repeat(200), "timeout_s": secs, "screenshot": false})),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{out:?}");
        assert_eq!(s.seen()[0].1, Duration::from_secs(secs));
    }
}

#[tokio::test]
async fn handed_back_returns_screenshot_by_default_and_omits_when_false() {
    let reg = Registry::builtin();
    let session = FakeSession::new(Ok(TakeOverOutcome::HandedBack));

    let with_default = reg
        .call(
            &session,
            "request_takeover",
            map(json!({"reason": "Solve CAPTCHA"})),
        )
        .await
        .unwrap();
    assert!(!with_default.is_error, "{with_default:?}");
    assert!(
        with_default
            .content
            .iter()
            .any(|c| matches!(c, Content::Image(_))),
        "default screenshot must be included: {with_default:?}"
    );
    assert!(
        with_default
            .content
            .iter()
            .any(|c| matches!(c, Content::Text(t) if t.to_lowercase().contains("took over"))),
        "handback text expected: {with_default:?}"
    );

    let without = reg
        .call(
            &session,
            "request_takeover",
            map(json!({"reason": "Solve CAPTCHA", "screenshot": false})),
        )
        .await
        .unwrap();
    assert!(!without.is_error, "{without:?}");
    assert!(
        !without
            .content
            .iter()
            .any(|c| matches!(c, Content::Image(_))),
        "screenshot: false must omit image: {without:?}"
    );
}

#[tokio::test]
async fn declined_and_timed_out_return_error_without_screenshot() {
    let reg = Registry::builtin();

    let declined_session = FakeSession::new(Ok(TakeOverOutcome::Declined));
    let declined = reg
        .call(
            &declined_session,
            "request_takeover",
            map(json!({"reason": "Sign in"})),
        )
        .await
        .unwrap();
    assert!(declined.is_error, "{declined:?}");
    assert_eq!(
        declined.content,
        vec![Content::Text("User declined takeover.".to_owned())]
    );

    let timed_out_session = FakeSession::new(Ok(TakeOverOutcome::TimedOut));
    let timed_out = reg
        .call(
            &timed_out_session,
            "request_takeover",
            map(json!({"reason": "Sign in", "timeout_s": 45})),
        )
        .await
        .unwrap();
    assert!(timed_out.is_error, "{timed_out:?}");
    assert!(
        !timed_out
            .content
            .iter()
            .any(|c| matches!(c, Content::Image(_))),
        "timed out must not include screenshot: {timed_out:?}"
    );
    assert!(
        timed_out
            .content
            .iter()
            .any(|c| matches!(c, Content::Text(t) if t.contains("45") && t.to_lowercase().contains("timed out"))),
        "{timed_out:?}"
    );
}

#[tokio::test]
async fn read_only_refuses_request_takeover_without_invoking_it() {
    let reg = Registry::builtin();
    let session = FakeSession::read_only();
    let out = reg
        .call(
            &session,
            "request_takeover",
            map(json!({"reason": "Sign in"})),
        )
        .await
        .unwrap();
    assert!(out.is_error, "{out:?}");
    assert!(session.seen().is_empty());
}
