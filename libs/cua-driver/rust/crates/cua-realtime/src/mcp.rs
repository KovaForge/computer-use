// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

//! Local stdio MCP (Model Context Protocol) server for `cua-realtime`.
//!
//! Runs over stdin/stdout JSON-RPC 2.0 with **zero hosting or open ports**:
//! Claude Code, Codex, OpenBot, or Antigravity spawn `cua-realtime mcp` directly
//! as a local subprocess to perform instant zero-disk visual checks, transparent
//! screen annotations, safety-gated clicks/typing, and continuous voice sessions.

use crate::bridge::{run_realtime_session, BridgeConfig, RealtimeProvider};
use crate::executor::{ActionOutcome, AsyncActionExecutor, DesktopAction, SpeedMode};
use crate::media::{capture_ephemeral_jpeg, start_ephemeral_streams, MediaStreamHandle, MonotonicClock};
use crate::overlay::{OverlayCommand, OverlayHandle};
use crate::safety::{HoldResolution, TwoStageSafetyGate};
use crate::symbiote::SymbioteProfile;
use anyhow::Result;
use base64::Engine;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, info};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

struct ActiveRealtime {
    media: MediaStreamHandle,
    task: JoinHandle<()>,
    provider: RealtimeProvider,
    model: String,
}

pub struct McpState {
    profile: SymbioteProfile,
    clock: MonotonicClock,
    executor: AsyncActionExecutor,
    overlay: OverlayHandle,
    realtime: Mutex<Option<ActiveRealtime>>,
}

impl McpState {
    pub fn new(profile: SymbioteProfile, dry_run: bool) -> Self {
        let clock = MonotonicClock::new();
        let safety = TwoStageSafetyGate::default();
        let executor = AsyncActionExecutor::spawn(
            profile.clone(),
            safety,
            SpeedMode::Default,
            dry_run,
        );
        let overlay = OverlayHandle::spawn(&profile);
        Self {
            profile,
            clock,
            executor,
            overlay,
            realtime: Mutex::new(None),
        }
    }

    pub async fn handle_jsonrpc(&self, req: &Value) -> Option<Value> {
        let method = req["method"].as_str()?;
        let id = req.get("id").cloned();

        // Notifications have no `id` and expect no response.
        if id.is_none() && method.starts_with("notifications/") {
            debug!(method, "received MCP notification");
            return None;
        }

        let response = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "cua-realtime",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            }),
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": mcp_tool_definitions() }
            }),
            "tools/call" => {
                let name = req["params"]["name"].as_str().unwrap_or("");
                let args = &req["params"]["arguments"];
                let call_result = self.call_tool(name, args).await;
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": call_result
                })
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {other}")
                }
            }),
        };

        Some(response)
    }

    async fn call_tool(&self, name: &str, args: &Value) -> Value {
        match name {
            "symbiote_probe" => text_result(&self.profile),
            "capture_frame" => match capture_ephemeral_jpeg(&self.profile).await {
                Ok(bytes) => {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    json!({
                        "content": [
                            {
                                "type": "image",
                                "data": b64,
                                "mimeType": "image/jpeg"
                            },
                            {
                                "type": "text",
                                "text": json!({
                                    "monotonic_ms": self.clock.monotonic_ms(),
                                    "wall_clock_ms": MonotonicClock::wall_clock_ms(),
                                    "bytes": bytes.len(),
                                    "disk_bytes_written": 0
                                }).to_string()
                            }
                        ]
                    })
                }
                Err(err) => error_result(&format!("capture_frame failed: {err}")),
            },
            "execute_action" => {
                let action: DesktopAction = match serde_json::from_value(args["action"].clone()) {
                    Ok(a) => a,
                    Err(err) => return error_result(&format!("invalid action payload: {err}")),
                };
                let ui_context = args["ui_context"].as_str().map(str::to_string);
                // If Stage-1 flags Hold, return the pending hold immediately so the calling
                // agent can ask the user for confirmation and call `confirm_hold`.
                let verdict = self
                    .executor
                    .safety_gate()
                    .stage1_check(&action, ui_context.as_deref());
                match verdict {
                    crate::safety::SafetyVerdict::Deny { reason, .. } => {
                        return text_result(&ActionOutcome::Denied { reason });
                    }
                    crate::safety::SafetyVerdict::Hold { category, reason } => {
                        let (hold, _rx) = self
                            .executor
                            .safety_gate()
                            .create_hold(action, category, reason)
                            .await;
                        return text_result(&ActionOutcome::HeldPendingConfirmation { hold });
                    }
                    crate::safety::SafetyVerdict::Allow => {}
                }
                match self.executor.enqueue(action, ui_context).await {
                    Ok(rx) => match rx.await {
                        Ok(outcome) => text_result(&outcome),
                        Err(_) => text_result(&ActionOutcome::Cancelled),
                    },
                    Err(err) => error_result(&err.to_string()),
                }
            }
            "set_speed_mode" => {
                let mode = match args["mode"].as_str().unwrap_or("default") {
                    "fastest" => SpeedMode::Fastest,
                    _ => SpeedMode::Default,
                };
                self.executor.set_speed_mode(mode);
                text_result(&json!({ "speed_mode": mode }))
            }
            "cancel_actions" => {
                let gen = self.executor.cancel_all().await;
                text_result(&json!({ "cancelled": true, "generation": gen }))
            }
            "list_holds" => {
                let holds = self.executor.safety_gate().list_pending().await;
                text_result(&json!({ "pending_holds": holds }))
            }
            "confirm_hold" => {
                let hold_id = args["hold_id"].as_str().unwrap_or("");
                let approved = args["approved"].as_bool().unwrap_or(false);
                let res = if approved {
                    HoldResolution::Approved
                } else {
                    HoldResolution::Rejected
                };
                let resolved = self.executor.safety_gate().resolve(hold_id, res).await;
                text_result(&json!({ "hold_id": hold_id, "resolved": resolved, "approved": approved }))
            }
            "overlay_draw" => match serde_json::from_value::<OverlayCommand>(args["command"].clone()) {
                Ok(cmd) => {
                    self.overlay.send(cmd);
                    text_result(&json!({ "status": "drawn" }))
                }
                Err(err) => error_result(&format!("invalid overlay command: {err}")),
            },
            "start_realtime_session" => {
                let mut guard = self.realtime.lock().await;
                if guard.is_some() {
                    return error_result("realtime session is already running; call stop_realtime_session first");
                }
                let provider_str = args["provider"].as_str().unwrap_or("gemini_live");
                let (provider, default_model, key_res) = match provider_str {
                    "openai_realtime" => (
                        RealtimeProvider::OpenAiRealtime,
                        "gpt-4o-realtime-preview",
                        std::env::var("OPENAI_API_KEY"),
                    ),
                    _ => (
                        RealtimeProvider::GeminiLive,
                        "gemini-2.5-flash-native-audio-preview",
                        std::env::var("GEMINI_API_KEY").or_else(|_| std::env::var("GOOGLE_API_KEY")),
                    ),
                };
                let api_key = match key_res {
                    Ok(k) => k,
                    Err(_) => return error_result("missing API key env var (GEMINI_API_KEY / GOOGLE_API_KEY / OPENAI_API_KEY)"),
                };
                let model = args["model"].as_str().unwrap_or(default_model).to_string();
                let enable_audio = args["audio"].as_bool().unwrap_or(true);
                let media = start_ephemeral_streams(self.profile.clone(), self.clock, enable_audio);
                let video_rx = media.video_rx.resubscribe();
                let audio_rx = media.audio_rx.resubscribe();
                let cfg = BridgeConfig {
                    provider,
                    model: model.clone(),
                    api_key,
                    system_instruction: args["system_instruction"]
                        .as_str()
                        .unwrap_or("You are KovaForge Cua Realtime, a continuous voice-steered desktop agent.")
                        .to_string(),
                };
                let profile = self.profile.clone();
                let clock = self.clock;
                let executor = self.executor.clone();
                let overlay = self.overlay.clone();
                let task = tokio::spawn(async move {
                    if let Err(err) = run_realtime_session(
                        cfg, profile, clock, video_rx, audio_rx, executor, overlay,
                    )
                    .await
                    {
                        tracing::warn!("realtime session ended: {err}");
                    }
                });
                *guard = Some(ActiveRealtime {
                    media,
                    task,
                    provider,
                    model: model.clone(),
                });
                text_result(&json!({ "status": "started", "provider": provider, "model": model }))
            }
            "stop_realtime_session" => {
                let mut guard = self.realtime.lock().await;
                if let Some(active) = guard.take() {
                    active.media.stop();
                    active.task.abort();
                    text_result(&json!({
                        "status": "stopped",
                        "provider": active.provider,
                        "model": active.model
                    }))
                } else {
                    text_result(&json!({ "status": "not_running" }))
                }
            }
            other => error_result(&format!("unknown tool: {other}")),
        }
    }
}

fn text_result<T: serde::Serialize>(val: &T) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": serde_json::to_string_pretty(val).unwrap_or_else(|_| "{}".into())
        }]
    })
}

fn error_result(msg: &str) -> Value {
    json!({
        "isError": true,
        "content": [{
            "type": "text",
            "text": msg
        }]
    })
}

pub fn mcp_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "symbiote_probe",
            "description": "Probe the host computer and return its auto-tuned SymbioteProfile (OS, compositor, GPU encoders, audio/video/input/overlay backends, speed limits).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "capture_frame",
            "description": "Capture an ephemeral zero-disk desktop JPEG frame directly in RAM for visual inspection of apps or websites.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "execute_action",
            "description": "Execute a desktop action (move, click, double_click, right_click, type_text, hotkey, scroll, sleep) through the Two-Stage Safety Gate and async interruptible executor.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "object", "description": "Tagged DesktopAction JSON, e.g. {\"type\":\"click\",\"x\":500,\"y\":300,\"target_label\":\"Submit\"}" },
                    "ui_context": { "type": "string", "description": "Optional active window/UI context for Stage-1 safety classification" }
                },
                "required": ["action"]
            }
        }),
        json!({
            "name": "set_speed_mode",
            "description": "Switch action executor pacing between 'default' (safe) and 'fastest' (burst).",
            "inputSchema": {
                "type": "object",
                "properties": { "mode": { "type": "string", "enum": ["default", "fastest"] } },
                "required": ["mode"]
            }
        }),
        json!({
            "name": "cancel_actions",
            "description": "Immediately flush all queued clicks/keystrokes and pending safety holds.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "list_holds",
            "description": "List actions currently paused at Stage-2 confirmation hold.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "confirm_hold",
            "description": "Approve or reject a Stage-2 held action after user confirmation.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "hold_id": { "type": "string" },
                    "approved": { "type": "boolean" }
                },
                "required": ["hold_id", "approved"]
            }
        }),
        json!({
            "name": "overlay_draw",
            "description": "Draw live transparent click-through annotations on screen (kind: label, rect, circle, path, checkbox, clear).",
            "inputSchema": {
                "type": "object",
                "properties": { "command": { "type": "object" } },
                "required": ["command"]
            }
        }),
        json!({
            "name": "start_realtime_session",
            "description": "Start a continuous voice-steered multimodal WebSocket session (gemini_live or openai_realtime).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "provider": { "type": "string", "enum": ["gemini_live", "openai_realtime"] },
                    "model": { "type": "string" },
                    "audio": { "type": "boolean" },
                    "system_instruction": { "type": "string" }
                }
            }
        }),
        json!({
            "name": "stop_realtime_session",
            "description": "Stop the active continuous voice-steered realtime session.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ]
}

/// Run the newline-delimited JSON-RPC 2.0 MCP server on stdin/stdout.
pub async fn run_stdio_mcp_server(profile: SymbioteProfile, dry_run: bool) -> Result<()> {
    let state = Arc::new(McpState::new(profile, dry_run));
    let stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut lines = stdin.lines();

    info!(dry_run, "cua-realtime stdio MCP server listening");

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let err_resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                });
                stdout.write_all(err_resp.to_string().as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
                continue;
            }
        };

        if let Some(resp) = state.handle_jsonrpc(&req).await {
            stdout.write_all(resp.to_string().as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }

    state.overlay.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn mcp_initialize_list_probe_and_safety_hold() {
        let profile = SymbioteProfile::probe_and_blend();
        let state = McpState::new(profile, true);

        let init = state
            .handle_jsonrpc(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .await
            .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "cua-realtime");

        let list = state
            .handle_jsonrpc(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
            .await
            .unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 10);

        let hold = state
            .handle_jsonrpc(&json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params": {
                    "name": "execute_action",
                    "arguments": {
                        "action": { "type": "click", "x": 100, "y": 200, "target_label": "Confirm Payment" }
                    }
                }
            }))
            .await
            .unwrap();
        let txt = hold["result"]["content"][0]["text"].as_str().unwrap();
        assert!(txt.contains("held_pending_confirmation"));
        state.overlay.shutdown();
    }
}
