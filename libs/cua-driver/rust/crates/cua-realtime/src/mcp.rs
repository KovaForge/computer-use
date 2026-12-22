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
use crate::media::{
    capture_ephemeral_jpeg, parse_jpeg_dimensions, primary_logical_dimensions,
    start_ephemeral_streams, MediaStreamHandle, MonotonicClock,
};
use crate::overlay::{OverlayCommand, OverlayHandle};
use crate::safety::{HoldResolution, TwoStageSafetyGate};
use crate::symbiote::{discover_hyprland_signature, SymbioteProfile};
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
                    let (logical_w, logical_h) = primary_logical_dimensions(&self.profile);
                    let (cap_w, cap_h) =
                        parse_jpeg_dimensions(&bytes).unwrap_or((logical_w, logical_h));
                    let coord_scale = if cap_w > 0 {
                        (logical_w as f64) / (cap_w as f64)
                    } else {
                        1.0
                    };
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
                                    "capture_width": cap_w,
                                    "capture_height": cap_h,
                                    "logical_width": logical_w,
                                    "logical_height": logical_h,
                                    "coord_scale_to_logical": (coord_scale * 1000.0).round() / 1000.0,
                                    "disk_bytes_written": 0
                                }).to_string()
                            }
                        ]
                    })
                }
                Err(err) => error_result(&format!("capture_frame failed: {err}")),
            },
            "list_windows" => list_live_windows().await,
            // FORK PATCH: #2 - expose accessibility tree snapshot via cua-driver CLI with live Hyprland env.
            "a11y_snapshot" => a11y_snapshot(args).await,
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
                let t0 = std::time::Instant::now();
                let echoed_action = action.clone();
                match self.executor.enqueue(action, ui_context).await {
                    Ok(rx) => match rx.await {
                        Ok(ActionOutcome::Executed) => text_result(&json!({
                            "status": "executed",
                            "action": echoed_action,
                            "elapsed_ms": t0.elapsed().as_millis() as u64,
                            "monotonic_ms": self.clock.monotonic_ms()
                        })),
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
                    let status = if matches!(cmd, OverlayCommand::Clear) {
                        "cleared"
                    } else {
                        "drawn"
                    };
                    self.overlay.send(cmd);
                    text_result(&json!({ "status": status }))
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
            "description": "Capture an ephemeral zero-disk desktop JPEG frame in RAM. Returns capture_width/capture_height, logical_width/logical_height, and coord_scale_to_logical (multiply image pixel coords by coord_scale_to_logical to get logical coords for overlay_draw and execute_action).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "list_windows",
            "description": "List live desktop windows with class, title, pid, workspace, and logical bounds [x, y, width, height] (auto-discovers live Hyprland session signature).",
            "inputSchema": { "type": "object", "properties": {} }
        }),
        json!({
            "name": "a11y_snapshot",
            "description": "Capture the accessibility tree JSON for a desktop window via cua-driver (requires a running cua-driver serve daemon with CUA_DRIVER_RS_ENABLE_WAYLAND=1). Target by pid, app substring, or cua-driver window_id; when window_id (or pid) is omitted, it is resolved via cua-driver call list_windows. Optionally filter with query and max_depth.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "window_id": { "type": "integer", "minimum": 1, "description": "Optional exact cua-driver window_id (resolved via cua-driver call list_windows when omitted; note that cua-realtime's list_windows does not emit window_id)" },
                    "pid": { "type": "integer", "minimum": 1, "description": "Optional process ID of the target window" },
                    "app": { "type": "string", "description": "Optional case-insensitive app name or window title substring" },
                    "query": { "type": "string", "description": "Optional accessibility query filter passed to get_window_state" },
                    "max_depth": { "type": "integer", "minimum": 1, "description": "Optional maximum accessibility tree walk depth" }
                }
            }
        }),
        json!({
            "name": "execute_action",
            "description": "Execute a desktop action in logical screen pixels (move, click, double_click, right_click, type_text, hotkey, scroll, sleep) through the Two-Stage Safety Gate and async interruptible executor. Echoes the executed action and timing.",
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
            "description": "Draw live transparent click-through annotations in logical pixels (kind: label, rect, circle, path, checkbox, clear). Colors accept CSS hex strings (#RGB, #RRGGBB, #RRGGBBAA) or {r,g,b,a} objects.",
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

// FORK PATCH: #2 - reuse shared discover_hyprland_signature from symbiote.rs and add a11y_snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
struct A11ySnapshotRequest {
    window_id: Option<u64>,
    pid: Option<u32>,
    app: Option<String>,
    query: Option<String>,
    max_depth: Option<u32>,
}

fn parse_a11y_snapshot_request(args: &Value) -> std::result::Result<A11ySnapshotRequest, String> {
    if !args.is_null() && !args.is_object() {
        return Err("arguments must be a JSON object".into());
    }
    let window_id = match args.get("window_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let id = v
                .as_u64()
                .ok_or_else(|| "window_id must be a positive integer".to_string())?;
            if id == 0 {
                return Err("window_id must be a positive integer".into());
            }
            Some(id)
        }
    };
    let pid = match args.get("pid") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v
                .as_u64()
                .ok_or_else(|| "pid must be a positive integer".to_string())?;
            let id = u32::try_from(raw)
                .ok()
                .filter(|id| *id > 0)
                .ok_or_else(|| "pid must be a positive 32-bit integer".to_string())?;
            Some(id)
        }
    };
    let app = match args.get("app") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| "app must be a string".to_string())?
                .trim();
            (!s.is_empty()).then(|| s.to_string())
        }
    };
    let query = match args.get("query") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v
                .as_str()
                .ok_or_else(|| "query must be a string".to_string())?
                .trim();
            (!s.is_empty()).then(|| s.to_string())
        }
    };
    let max_depth = match args.get("max_depth") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v
                .as_u64()
                .ok_or_else(|| "max_depth must be a positive integer".to_string())?;
            let d = u32::try_from(raw)
                .ok()
                .filter(|d| *d > 0)
                .ok_or_else(|| "max_depth must be a positive 32-bit integer".to_string())?;
            Some(d)
        }
    };
    Ok(A11ySnapshotRequest {
        window_id,
        pid,
        app,
        query,
        max_depth,
    })
}

fn select_window_target(
    windows_payload: &Value,
    req: &A11ySnapshotRequest,
) -> std::result::Result<(u32, u64), String> {
    let windows = windows_payload
        .get("structuredContent")
        .and_then(|sc| sc.get("windows"))
        .or_else(|| windows_payload.get("windows"))
        .and_then(Value::as_array)
        .ok_or_else(|| "cua-driver list_windows output missing windows array".to_string())?;
    let app_needle = req.app.as_deref().map(str::to_ascii_lowercase);
    let mut fallback: Option<(u32, u64)> = None;
    for w in windows {
        let Some(wid) = w.get("window_id").and_then(Value::as_u64).filter(|v| *v > 0) else {
            continue;
        };
        let Some(wpid) = w
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| *v > 0)
        else {
            continue;
        };
        if let Some(want_wid) = req.window_id {
            if wid != want_wid {
                continue;
            }
        }
        if let Some(want_pid) = req.pid {
            if wpid != want_pid {
                continue;
            }
        }
        if let Some(ref needle) = app_needle {
            let app_name = w
                .get("app_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let title = w
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if !app_name.contains(needle) && !title.contains(needle) {
                continue;
            }
        }
        if w.get("is_on_screen").and_then(Value::as_bool).unwrap_or(true) {
            return Ok((wpid, wid));
        }
        fallback.get_or_insert((wpid, wid));
    }
    fallback.ok_or_else(|| "no matching desktop window found for a11y_snapshot".to_string())
}

fn build_get_window_state_args(pid: u32, window_id: u64, req: &A11ySnapshotRequest) -> Value {
    let mut payload = json!({
        "pid": pid,
        "window_id": window_id,
        "include_accessibility_tree": true,
        "include_screenshot": false,
        "tree_format": "both"
    });
    if let Some(ref query) = req.query {
        payload["query"] = json!(query);
    }
    if let Some(max_depth) = req.max_depth {
        payload["max_depth"] = json!(max_depth);
    }
    payload
}

fn resolve_cua_driver_bin() -> std::path::PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("cua-driver");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    std::path::PathBuf::from("cua-driver")
}

const CUA_DRIVER_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

async fn run_command_output_with_timeout(
    mut cmd: tokio::process::Command,
    label: &str,
    timeout: std::time::Duration,
) -> std::result::Result<std::process::Output, String> {
    // Ensure a hung child is killed when the timeout drops the output future.
    cmd.kill_on_drop(true);
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(err)) => Err(format!("failed to run {label}: {err}")),
        Err(_) => Err(format!(
            "{label} timed out after {:.1}s",
            timeout.as_secs_f64()
        )),
    }
}

async fn run_cua_driver_call(tool: &str, args: &Value) -> std::result::Result<Value, String> {
    let mut cmd = tokio::process::Command::new(resolve_cua_driver_bin());
    cmd.args(["call", tool, &args.to_string()]);
    cmd.env("CUA_DRIVER_RS_ENABLE_WAYLAND", "1");
    if let Some(sig) = discover_hyprland_signature() {
        cmd.env("HYPRLAND_INSTANCE_SIGNATURE", sig);
    }
    let out = run_command_output_with_timeout(
        cmd,
        &format!("cua-driver {tool}"),
        CUA_DRIVER_CALL_TIMEOUT,
    )
    .await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(format!(
            "cua-driver {tool} exited {}: {}{}",
            out.status,
            stderr.trim(),
            if stderr.trim().is_empty() && !stdout.trim().is_empty() {
                format!(" ({})", stdout.trim())
            } else {
                String::new()
            }
        ));
    }
    serde_json::from_slice::<Value>(&out.stdout)
        .map_err(|err| format!("failed to parse cua-driver {tool} JSON: {err}"))
}

async fn a11y_snapshot(args: &Value) -> Value {
    let req = match parse_a11y_snapshot_request(args) {
        Ok(r) => r,
        Err(msg) => return error_result(&format!("a11y_snapshot invalid arguments: {msg}")),
    };
    let (pid, window_id) = match (req.pid, req.window_id) {
        (Some(pid), Some(wid)) => (pid, wid),
        _ => {
            let mut list_args = json!({});
            if let Some(pid) = req.pid {
                list_args["pid"] = json!(pid);
            }
            let listed = match run_cua_driver_call("list_windows", &list_args).await {
                Ok(v) => v,
                Err(msg) => return error_result(&format!("a11y_snapshot failed: {msg}")),
            };
            match select_window_target(&listed, &req) {
                Ok(pair) => pair,
                Err(msg) => return error_result(&format!("a11y_snapshot failed: {msg}")),
            }
        }
    };
    let payload = build_get_window_state_args(pid, window_id, &req);
    match run_cua_driver_call("get_window_state", &payload).await {
        Ok(val) => {
            if let Some(structured) = val.get("structuredContent") {
                text_result(structured)
            } else {
                text_result(&val)
            }
        }
        Err(msg) => error_result(&format!("a11y_snapshot failed: {msg}")),
    }
}

async fn list_live_windows() -> Value {
    let mut cmd = tokio::process::Command::new("hyprctl");
    cmd.args(["clients", "-j"]);
    if let Some(sig) = discover_hyprland_signature() {
        cmd.env("HYPRLAND_INSTANCE_SIGNATURE", sig);
    }
    match cmd.output().await {
        Ok(out) if out.status.success() => match serde_json::from_slice::<Vec<Value>>(&out.stdout) {
            Ok(clients) => {
                let windows: Vec<Value> = clients
                    .into_iter()
                    .map(|c| {
                        let at = c["at"].as_array();
                        let sz = c["size"].as_array();
                        json!({
                            "class": c["class"].as_str().unwrap_or(""),
                            "title": c["title"].as_str().unwrap_or(""),
                            "pid": c["pid"].as_i64().unwrap_or(0),
                            "workspace": c["workspace"]["id"].as_i64().unwrap_or(0),
                            "x": at.and_then(|a| a.first()).and_then(|v| v.as_i64()).unwrap_or(0),
                            "y": at.and_then(|a| a.get(1)).and_then(|v| v.as_i64()).unwrap_or(0),
                            "width": sz.and_then(|a| a.first()).and_then(|v| v.as_i64()).unwrap_or(0),
                            "height": sz.and_then(|a| a.get(1)).and_then(|v| v.as_i64()).unwrap_or(0),
                        })
                    })
                    .collect();
                text_result(&json!({ "coordinate_space": "logical", "windows": windows }))
            }
            Err(err) => error_result(&format!("failed to parse hyprctl clients: {err}")),
        },
        Ok(out) => error_result(&format!(
            "hyprctl clients exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )),
        Err(err) => error_result(&format!("list_windows failed: {err}")),
    }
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
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 12);
        assert!(tools.iter().any(|t| t["name"] == "a11y_snapshot"));

        let clear = state
            .handle_jsonrpc(&json!({
                "jsonrpc":"2.0","id":20,"method":"tools/call",
                "params": { "name": "overlay_draw", "arguments": { "command": { "kind": "clear" } } }
            }))
            .await
            .unwrap();
        assert!(clear["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"cleared\""));

        let hex_rect = state
            .handle_jsonrpc(&json!({
                "jsonrpc":"2.0","id":21,"method":"tools/call",
                "params": {
                    "name": "overlay_draw",
                    "arguments": { "command": { "kind": "rect", "x": 10, "y": 10, "w": 50, "h": 50, "color": "#ff3b30" } }
                }
            }))
            .await
            .unwrap();
        assert!(hex_rect["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"drawn\""));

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

    // FORK PATCH: #2 - unit tests for a11y_snapshot argument validation and window selection.
    #[test]
    fn a11y_snapshot_request_validation_and_payload_builder() {
        let req = parse_a11y_snapshot_request(&json!({
            "window_id": 42,
            "pid": 1234,
            "app": " ShareX ",
            "query": " Save ",
            "max_depth": 4
        }))
        .unwrap();
        assert_eq!(req.window_id, Some(42));
        assert_eq!(req.pid, Some(1234));
        assert_eq!(req.app.as_deref(), Some("ShareX"));
        assert_eq!(req.query.as_deref(), Some("Save"));
        assert_eq!(req.max_depth, Some(4));

        let payload = build_get_window_state_args(1234, 42, &req);
        assert_eq!(payload["pid"], 1234);
        assert_eq!(payload["window_id"], 42);
        assert_eq!(payload["include_accessibility_tree"], true);
        assert_eq!(payload["include_screenshot"], false);
        assert_eq!(payload["query"], "Save");
        assert_eq!(payload["max_depth"], 4);

        assert!(parse_a11y_snapshot_request(&json!({"pid": 0})).is_err());
        assert!(parse_a11y_snapshot_request(&json!({"window_id": 0})).is_err());
        assert!(parse_a11y_snapshot_request(&json!({"max_depth": 0})).is_err());
        assert!(parse_a11y_snapshot_request(&json!({"app": 123})).is_err());
        assert!(parse_a11y_snapshot_request(&json!([])).is_err());
    }

    #[test]
    fn a11y_snapshot_selects_matching_window() {
        let sample = json!({
            "structuredContent": {
                "windows": [
                    { "window_id": 10, "pid": 100, "app_name": "foot", "title": "terminal", "is_on_screen": false },
                    { "window_id": 20, "pid": 200, "app_name": "ShareX", "title": "Main", "is_on_screen": true },
                    { "window_id": 30, "pid": 300, "app_name": "firefox", "title": "Docs", "is_on_screen": true }
                ]
            }
        });
        let by_app = parse_a11y_snapshot_request(&json!({ "app": "sharex" })).unwrap();
        assert_eq!(select_window_target(&sample, &by_app), Ok((200, 20)));

        let by_pid = parse_a11y_snapshot_request(&json!({ "pid": 300 })).unwrap();
        assert_eq!(select_window_target(&sample, &by_pid), Ok((300, 30)));

        let default_req = parse_a11y_snapshot_request(&json!({})).unwrap();
        assert_eq!(select_window_target(&sample, &default_req), Ok((200, 20)));

        let missing = parse_a11y_snapshot_request(&json!({ "app": "nonexistent" })).unwrap();
        assert!(select_window_target(&sample, &missing).is_err());
    }

    #[tokio::test]
    async fn cua_driver_command_helper_times_out() {
        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg("5");
        let start = std::time::Instant::now();
        let err = run_command_output_with_timeout(
            cmd,
            "cua-driver test_hang",
            std::time::Duration::from_millis(80),
        )
        .await
        .unwrap_err();
        assert!(
            err.contains("cua-driver test_hang") && err.contains("timed out"),
            "unexpected error: {err}"
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }
}
