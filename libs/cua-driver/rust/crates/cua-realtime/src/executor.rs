// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

//! Module 3: Asynchronous Action Executor with Instant Cancellation & Speed Modes.
//!
//! - Decouples streaming tool calls from OS input execution via a non-blocking queue.
//! - Uses a monotonic generation epoch so user speech interruptions flush all queued
//!   clicks/keystrokes in nanoseconds without waiting for turn completion.
//! - Supports `Default` (human-safe pacing) and `Fastest` (zero/minimal pacing) modes.
//! - Routes every action through the Two-Stage Safety Gate before hitting Cua's native
//!   input backend (`cua-driver` / Wayland `ydotool` + `wtype` / `xdotool`).

use crate::safety::{HoldResolution, PendingHoldInfo, SafetyVerdict, TwoStageSafetyGate};
use crate::symbiote::{InputBackend, SymbioteProfile};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeedMode {
    Default,
    Fastest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DesktopAction {
    Move {
        x: i32,
        y: i32,
    },
    Click {
        x: i32,
        y: i32,
        #[serde(default)]
        target_label: Option<String>,
    },
    DoubleClick {
        x: i32,
        y: i32,
        #[serde(default)]
        target_label: Option<String>,
    },
    RightClick {
        x: i32,
        y: i32,
        #[serde(default)]
        target_label: Option<String>,
    },
    TypeText {
        text: String,
    },
    Hotkey {
        keys: Vec<String>,
    },
    Scroll {
        dx: i32,
        dy: i32,
    },
    Sleep {
        ms: u64,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ActionOutcome {
    Executed,
    Cancelled,
    Denied { reason: String },
    HeldPendingConfirmation { hold: PendingHoldInfo },
    Failed { error: String },
}

struct QueuedAction {
    generation: u64,
    action: DesktopAction,
    ui_context: Option<String>,
    reply: oneshot::Sender<ActionOutcome>,
}

/// Asynchronous, interruptible action executor bound to the host's optimal input driver.
#[derive(Clone)]
pub struct AsyncActionExecutor {
    tx: mpsc::Sender<QueuedAction>,
    generation: Arc<AtomicU64>,
    speed_mode: Arc<std::sync::Mutex<SpeedMode>>,
    safety: TwoStageSafetyGate,
}

impl AsyncActionExecutor {
    pub fn spawn(
        profile: SymbioteProfile,
        safety: TwoStageSafetyGate,
        initial_speed: SpeedMode,
        dry_run: bool,
    ) -> Self {
        let (tx, mut rx) = mpsc::channel::<QueuedAction>(256);
        let generation = Arc::new(AtomicU64::new(1));
        let speed_mode = Arc::new(std::sync::Mutex::new(initial_speed));

        let gen_worker = generation.clone();
        let speed_worker = speed_mode.clone();
        let safety_worker = safety.clone();
        let backend = if dry_run {
            InputBackend::DryRun
        } else {
            profile.capabilities.input_backend
        };
        let ydotool_div: f32 = profile
            .capabilities
            .monitors
            .iter()
            .find(|m| m.primary)
            .or_else(|| profile.capabilities.monitors.first())
            .map(|m| {
                let logical_w = (m.width as f32) / m.scale.max(1.0);
                if logical_w > 2000.0 { 2.0 } else { 1.0 }
            })
            .unwrap_or(1.0);

        tokio::spawn(async move {
            info!(?backend, ?initial_speed, "async action executor started");
            while let Some(item) = rx.recv().await {
                // Instant cancellation check: drop stale-generation items immediately.
                if item.generation != gen_worker.load(Ordering::SeqCst) {
                    let _ = item.reply.send(ActionOutcome::Cancelled);
                    continue;
                }

                // Stage-1 fast safety interceptor (<1ms).
                match safety_worker.stage1_check(&item.action, item.ui_context.as_deref()) {
                    SafetyVerdict::Deny { reason, .. } => {
                        warn!(%reason, "action denied by stage-1 safety gate");
                        let _ = item.reply.send(ActionOutcome::Denied { reason });
                        continue;
                    }
                    SafetyVerdict::Hold { category, reason } => {
                        warn!(?category, %reason, "action held for stage-2 confirmation");
                        let (hold_info, hold_rx) = safety_worker
                            .create_hold(item.action.clone(), category, reason)
                            .await;
                        let gen_at_hold = item.generation;
                        let gen_check = gen_worker.clone();
                        let reply = item.reply;
                        let hold_action = item.action;
                        let hold_info_ret = hold_info.clone();

                        // Spawn non-blocking confirmation waiter so hold doesn't freeze queue
                        // for cancel/overlay actions while awaiting user confirmation.
                        tokio::spawn(async move {
                            match hold_rx.await {
                                Ok(HoldResolution::Approved)
                                    if gen_check.load(Ordering::SeqCst) == gen_at_hold =>
                                {
                                    let res = dispatch_to_host(backend, &hold_action, ydotool_div).await;
                                    let outcome = match res {
                                        Ok(()) => ActionOutcome::Executed,
                                        Err(e) => ActionOutcome::Failed {
                                            error: e.to_string(),
                                        },
                                    };
                                    let _ = reply.send(outcome);
                                }
                                Ok(HoldResolution::Rejected) => {
                                    let _ = reply.send(ActionOutcome::Denied {
                                        reason: "rejected by user confirmation".into(),
                                    });
                                }
                                _ => {
                                    let _ = reply.send(ActionOutcome::Cancelled);
                                }
                            }
                        });
                        debug!(hold_id = %hold_info_ret.hold_id, "stage-2 hold active");
                        continue;
                    }
                    SafetyVerdict::Allow => {}
                }

                // Execute action on host input driver.
                let res = dispatch_to_host(backend, &item.action, ydotool_div).await;
                let outcome = match res {
                    Ok(()) => ActionOutcome::Executed,
                    Err(e) => ActionOutcome::Failed {
                        error: e.to_string(),
                    },
                };
                let _ = item.reply.send(outcome);

                // Apply configurable speed-mode pacing.
                let mode = *speed_worker.lock().unwrap();
                let pace_ms = match mode {
                    SpeedMode::Default => profile.default_action_pacing_ms,
                    SpeedMode::Fastest => profile.fastest_action_pacing_ms,
                };
                if pace_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(pace_ms)).await;
                }
            }
        });

        Self {
            tx,
            generation,
            speed_mode,
            safety,
        }
    }

    pub fn set_speed_mode(&self, mode: SpeedMode) {
        *self.speed_mode.lock().unwrap() = mode;
    }

    pub fn speed_mode(&self) -> SpeedMode {
        *self.speed_mode.lock().unwrap()
    }

    /// Instantly cancel all queued actions and pending safety holds (barge-in / voice stop).
    pub async fn cancel_all(&self) -> u64 {
        let new_gen = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let holds = self.safety.cancel_all_holds().await;
        info!(new_gen, holds_cancelled = holds, "executor queue flushed");
        new_gen
    }

    /// Enqueue an action without blocking the realtime stream.
    pub async fn enqueue(
        &self,
        action: DesktopAction,
        ui_context: Option<String>,
    ) -> Result<oneshot::Receiver<ActionOutcome>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        let gen = self.generation.load(Ordering::SeqCst);
        self.tx
            .send(QueuedAction {
                generation: gen,
                action,
                ui_context,
                reply: reply_tx,
            })
            .await
            .map_err(|_| anyhow!("action executor queue closed"))?;
        Ok(reply_rx)
    }

    pub fn safety_gate(&self) -> &TwoStageSafetyGate {
        &self.safety
    }
}

async fn dispatch_to_host(
    backend: InputBackend,
    action: &DesktopAction,
    ydotool_div: f32,
) -> Result<()> {
    match backend {
        InputBackend::DryRun => {
            debug!(?action, "dry-run action executed");
            Ok(())
        }
        InputBackend::CuaDriverNative => dispatch_via_cua_driver(action).await,
        InputBackend::WaylandYdotoolWtype => dispatch_via_wayland_tools(action, ydotool_div).await,
        InputBackend::X11Xdotool => dispatch_via_xdotool(action).await,
        other => Err(anyhow!("input backend {other:?} requires native host binary")),
    }
}

async fn dispatch_via_cua_driver(action: &DesktopAction) -> Result<()> {
    let (tool, payload) = match action {
        DesktopAction::Move { x, y } => ("move_cursor", serde_json::json!({"x": x, "y": y})),
        DesktopAction::Click { x, y, .. } => ("click", serde_json::json!({"x": x, "y": y})),
        DesktopAction::DoubleClick { x, y, .. } => {
            ("click", serde_json::json!({"x": x, "y": y, "count": 2}))
        }
        DesktopAction::RightClick { x, y, .. } => {
            ("click", serde_json::json!({"x": x, "y": y, "button": "right"}))
        }
        DesktopAction::TypeText { text } => ("type_text", serde_json::json!({"text": text})),
        DesktopAction::Hotkey { keys } => ("hotkey", serde_json::json!({"keys": keys})),
        DesktopAction::Scroll { dy, .. } => (
            "scroll",
            serde_json::json!({"direction": if *dy >= 0 { "up" } else { "down" }, "amount": dy.unsigned_abs().max(1)}),
        ),
        DesktopAction::Sleep { ms } => {
            tokio::time::sleep(Duration::from_millis(*ms)).await;
            return Ok(());
        }
    };
    let status = Command::new("cua-driver")
        .args(["call", tool, &payload.to_string()])
        .status()
        .await?;
    if !status.success() {
        return Err(anyhow!("cua-driver call {tool} exited with {status}"));
    }
    Ok(())
}

async fn dispatch_via_wayland_tools(action: &DesktopAction, ydotool_div: f32) -> Result<()> {
    let scale_xy = |x: i32, y: i32| -> (String, String) {
        let sx = ((x as f32) / ydotool_div).round() as i32;
        let sy = ((y as f32) / ydotool_div).round() as i32;
        (sx.to_string(), sy.to_string())
    };
    match action {
        DesktopAction::Move { x, y } => {
            let (sx, sy) = scale_xy(*x, *y);
            run_ok("ydotool", &["mousemove", "--absolute", "-x", &sx, "-y", &sy]).await
        }
        DesktopAction::Click { x, y, .. } => {
            let (sx, sy) = scale_xy(*x, *y);
            run_ok("ydotool", &["mousemove", "--absolute", "-x", &sx, "-y", &sy]).await?;
            run_ok("ydotool", &["click", "0xC0"]).await
        }
        DesktopAction::DoubleClick { x, y, .. } => {
            let (sx, sy) = scale_xy(*x, *y);
            run_ok("ydotool", &["mousemove", "--absolute", "-x", &sx, "-y", &sy]).await?;
            run_ok("ydotool", &["click", "--repeat", "2", "0xC0"]).await
        }
        DesktopAction::RightClick { x, y, .. } => {
            let (sx, sy) = scale_xy(*x, *y);
            run_ok("ydotool", &["mousemove", "--absolute", "-x", &sx, "-y", &sy]).await?;
            run_ok("ydotool", &["click", "0xC1"]).await
        }
        DesktopAction::TypeText { text } => run_ok("wtype", &[text]).await,
        DesktopAction::Hotkey { keys } => {
            // Best-effort wtype modifier chord for Wayland compositors.
            let mut args: Vec<String> = Vec::new();
            for (i, k) in keys.iter().enumerate() {
                if i + 1 < keys.len() {
                    args.push("-M".into());
                    args.push(k.clone());
                } else {
                    args.push("-k".into());
                    args.push(k.clone());
                }
            }
            let refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            run_ok("wtype", &refs).await
        }
        DesktopAction::Scroll { dx, dy } => {
            run_ok("ydotool", &["mousemove", "--wheel", "-x", &dx.to_string(), "-y", &dy.to_string()]).await
        }
        DesktopAction::Sleep { ms } => {
            tokio::time::sleep(Duration::from_millis(*ms)).await;
            Ok(())
        }
    }
}

async fn dispatch_via_xdotool(action: &DesktopAction) -> Result<()> {
    match action {
        DesktopAction::Move { x, y } => {
            run_ok("xdotool", &["mousemove", &x.to_string(), &y.to_string()]).await
        }
        DesktopAction::Click { x, y, .. } => {
            run_ok("xdotool", &["mousemove", &x.to_string(), &y.to_string(), "click", "1"]).await
        }
        DesktopAction::DoubleClick { x, y, .. } => {
            run_ok("xdotool", &["mousemove", &x.to_string(), &y.to_string(), "click", "--repeat", "2", "1"]).await
        }
        DesktopAction::RightClick { x, y, .. } => {
            run_ok("xdotool", &["mousemove", &x.to_string(), &y.to_string(), "click", "3"]).await
        }
        DesktopAction::TypeText { text } => run_ok("xdotool", &["type", "--delay", "0", text]).await,
        DesktopAction::Hotkey { keys } => run_ok("xdotool", &["key", &keys.join("+")]).await,
        DesktopAction::Scroll { dy, .. } => {
            let btn = if *dy >= 0 { "4" } else { "5" };
            run_ok("xdotool", &["click", btn]).await
        }
        DesktopAction::Sleep { ms } => {
            tokio::time::sleep(Duration::from_millis(*ms)).await;
            Ok(())
        }
    }
}

async fn run_ok(bin: &str, args: &[&str]) -> Result<()> {
    let status = Command::new(bin).args(args).status().await?;
    if !status.success() {
        return Err(anyhow!("{bin} exited with {status}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn instant_cancellation_flushes_queued_actions() {
        let profile = SymbioteProfile::probe_and_blend();
        let exec = AsyncActionExecutor::spawn(
            profile,
            TwoStageSafetyGate::default(),
            SpeedMode::Default,
            true,
        );

        // Enqueue a sleep followed by clicks, then cancel immediately.
        let _r0 = exec
            .enqueue(DesktopAction::Sleep { ms: 200 }, None)
            .await
            .unwrap();
        let r1 = exec
            .enqueue(
                DesktopAction::Click {
                    x: 10,
                    y: 10,
                    target_label: None,
                },
                None,
            )
            .await
            .unwrap();
        exec.cancel_all().await;
        let outcome = r1.await.unwrap();
        assert!(matches!(outcome, ActionOutcome::Cancelled));
    }

    #[tokio::test]
    async fn fastest_mode_executes_burst_cleanly() {
        let profile = SymbioteProfile::probe_and_blend();
        let exec = AsyncActionExecutor::spawn(
            profile,
            TwoStageSafetyGate::default(),
            SpeedMode::Fastest,
            true,
        );
        let mut rxs = Vec::new();
        for i in 0..10 {
            rxs.push(
                exec.enqueue(
                    DesktopAction::Click {
                        x: i * 10,
                        y: 50,
                        target_label: None,
                    },
                    None,
                )
                .await
                .unwrap(),
            );
        }
        for rx in rxs {
            assert!(matches!(rx.await.unwrap(), ActionOutcome::Executed));
        }
    }
}
