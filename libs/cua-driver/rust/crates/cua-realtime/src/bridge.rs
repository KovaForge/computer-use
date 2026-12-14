// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

//! Module 2: Realtime Multimodal Session Bridge.
//!
//! Persistent WebSocket client interleaving ephemeral desktop JPEG video frames,
//! live 16 kHz PCM microphone audio, monotonic wall-clock timestamps, and streaming
//! tool calls/responses against native multimodal realtime APIs (Gemini Live or
//! OpenAI Realtime). Native voice barge-in (`interrupted` / `speech_started`)
//! triggers instant action-queue cancellation on [`AsyncActionExecutor`].

use crate::executor::{ActionOutcome, AsyncActionExecutor, DesktopAction};
use crate::media::{AudioChunk, MonotonicClock, VideoFrame};
use crate::overlay::{OverlayCommand, OverlayHandle};
use crate::safety::HoldResolution;
use crate::symbiote::SymbioteProfile;
use anyhow::{anyhow, Context, Result};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RealtimeProvider {
    GeminiLive,
    OpenAiRealtime,
}

#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub provider: RealtimeProvider,
    pub model: String,
    pub api_key: String,
    pub system_instruction: String,
}

impl BridgeConfig {
    pub fn endpoint_url(&self) -> String {
        match self.provider {
            RealtimeProvider::GeminiLive => format!(
                "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent?key={}",
                self.api_key
            ),
            RealtimeProvider::OpenAiRealtime => format!(
                "wss://api.openai.com/v1/realtime?model={}",
                self.model
            ),
        }
    }
}

/// Build the initial session setup frame with tool declarations and host profile context.
pub fn build_setup_payload(cfg: &BridgeConfig, profile: &SymbioteProfile) -> Value {
    let tools = desktop_tool_declarations();
    let sys_prompt = format!(
        "{}\n\nHost Symbiote Profile: {} (tier={:?}, os={:?}, display={:?}, active_fps={}, speed_pacing={}ms/{}ms). \
         Use monotonic_ms timestamps in metadata to track real elapsed time. \
         Only act on direct user commands; ignore ambient background speech.",
        cfg.system_instruction,
        profile.profile_name,
        profile.tier,
        profile.capabilities.os,
        profile.capabilities.display_server,
        profile.video_active_fps,
        profile.default_action_pacing_ms,
        profile.fastest_action_pacing_ms,
    );

    match cfg.provider {
        RealtimeProvider::GeminiLive => json!({
            "setup": {
                "model": format!("models/{}", cfg.model),
                "generationConfig": {
                    "responseModalities": ["AUDIO", "TEXT"]
                },
                "systemInstruction": {
                    "parts": [{ "text": sys_prompt }]
                },
                "tools": [{ "functionDeclarations": tools }]
            }
        }),
        RealtimeProvider::OpenAiRealtime => json!({
            "type": "session.update",
            "session": {
                "instructions": sys_prompt,
                "modalities": ["audio", "text"],
                "input_audio_format": "pcm16",
                "turn_detection": {
                    "type": "server_vad",
                    "interrupt_response": true
                },
                "tools": tools.into_iter().map(|t| json!({
                    "type": "function",
                    "name": t["name"],
                    "description": t["description"],
                    "parameters": t["parameters"]
                })).collect::<Vec<_>>()
            }
        }),
    }
}

/// Encode an ephemeral desktop JPEG frame + monotonic timestamp metadata for the wire.
pub fn encode_video_message(provider: RealtimeProvider, frame: &VideoFrame) -> Value {
    let b64 = base64::engine::general_purpose::STANDARD.encode(frame.bytes.as_slice());
    match provider {
        RealtimeProvider::GeminiLive => json!({
            "realtimeInput": {
                "mediaChunks": [{
                    "mimeType": frame.mime_type,
                    "data": b64
                }],
                "text": format!(
                    "[frame seq={} monotonic_ms={} wall_clock_ms={} delta={:.3}]",
                    frame.seq, frame.monotonic_ms, frame.wall_clock_ms, frame.changed_ratio
                )
            }
        }),
        RealtimeProvider::OpenAiRealtime => json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [
                    {
                        "type": "input_text",
                        "text": format!(
                            "[frame seq={} monotonic_ms={} wall_clock_ms={} delta={:.3}]",
                            frame.seq, frame.monotonic_ms, frame.wall_clock_ms, frame.changed_ratio
                        )
                    },
                    {
                        "type": "input_image",
                        "image_url": format!("data:{};base64,{}", frame.mime_type, b64)
                    }
                ]
            }
        }),
    }
}

/// Encode an ephemeral raw 16 kHz PCM microphone chunk for the wire.
pub fn encode_audio_message(provider: RealtimeProvider, chunk: &AudioChunk) -> Value {
    let b64 = base64::engine::general_purpose::STANDARD.encode(chunk.pcm_s16le.as_slice());
    match provider {
        RealtimeProvider::GeminiLive => json!({
            "realtimeInput": {
                "mediaChunks": [{
                    "mimeType": format!("audio/pcm;rate={}", chunk.sample_rate_hz),
                    "data": b64
                }]
            }
        }),
        RealtimeProvider::OpenAiRealtime => json!({
            "type": "input_audio_buffer.append",
            "audio": b64
        }),
    }
}

pub fn desktop_tool_declarations() -> Vec<Value> {
    vec![
        json!({
            "name": "click",
            "description": "Click at screen coordinates (x, y).",
            "parameters": {
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "target_label": { "type": "string" }
                },
                "required": ["x", "y"]
            }
        }),
        json!({
            "name": "type_text",
            "description": "Type text into the focused control.",
            "parameters": {
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"]
            }
        }),
        json!({
            "name": "hotkey",
            "description": "Press a key combination such as [\"ctrl\", \"c\"].",
            "parameters": {
                "type": "object",
                "properties": {
                    "keys": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["keys"]
            }
        }),
        json!({
            "name": "overlay_draw",
            "description": "Draw live transparent click-through annotations (label, rect, circle, path, checkbox, clear).",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": { "type": "object" }
                },
                "required": ["command"]
            }
        }),
        json!({
            "name": "confirm_hold",
            "description": "Approve or reject a Stage-2 safety-held action after explicit user verbal confirmation.",
            "parameters": {
                "type": "object",
                "properties": {
                    "hold_id": { "type": "string" },
                    "approved": { "type": "boolean" }
                },
                "required": ["hold_id", "approved"]
            }
        }),
    ]
}

/// Run the live bidirectional WebSocket session, interleaving video, audio, and tool calls.
pub async fn run_realtime_session(
    cfg: BridgeConfig,
    profile: SymbioteProfile,
    clock: MonotonicClock,
    mut video_rx: broadcast::Receiver<VideoFrame>,
    mut audio_rx: broadcast::Receiver<AudioChunk>,
    executor: AsyncActionExecutor,
    overlay: OverlayHandle,
) -> Result<()> {
    let url = cfg.endpoint_url();
    let mut req = url
        .into_client_request()
        .context("invalid realtime websocket URL")?;
    if cfg.provider == RealtimeProvider::OpenAiRealtime {
        req.headers_mut().insert(
            "Authorization",
            HeaderValue::from_str(&format!("Bearer {}", cfg.api_key))?,
        );
        req.headers_mut()
            .insert("OpenAI-Beta", HeaderValue::from_static("realtime=v1"));
    }

    let (ws_stream, _) = tokio_tungstenite::connect_async(req)
        .await
        .context("failed to connect realtime websocket")?;
    info!(provider = ?cfg.provider, model = %cfg.model, "realtime multimodal session connected");

    let (mut sink, mut stream) = ws_stream.split();
    let setup = build_setup_payload(&cfg, &profile);
    sink.send(Message::Text(setup.to_string())).await?;

    loop {
        tokio::select! {
            Ok(frame) = video_rx.recv() => {
                let msg = encode_video_message(cfg.provider, &frame);
                sink.send(Message::Text(msg.to_string())).await?;
            }
            Ok(chunk) = audio_rx.recv() => {
                let msg = encode_audio_message(cfg.provider, &chunk);
                sink.send(Message::Text(msg.to_string())).await?;
            }
            incoming = stream.next() => {
                let Some(msg) = incoming else {
                    info!("realtime websocket closed by remote");
                    break;
                };
                let msg = msg?;
                if let Message::Text(txt) = msg {
                    if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                        handle_server_event(
                            cfg.provider,
                            &val,
                            clock,
                            &executor,
                            &overlay,
                            &mut sink,
                        ).await?;
                    }
                }
            }
        }
    }

    Ok(())
}

async fn handle_server_event<S>(
    provider: RealtimeProvider,
    val: &Value,
    clock: MonotonicClock,
    executor: &AsyncActionExecutor,
    overlay: &OverlayHandle,
    sink: &mut S,
) -> Result<()>
where
    S: SinkExt<Message> + Unpin,
    S::Error: std::error::Error + Send + Sync + 'static,
{
    // Native voice barge-in detection -> instant cancellation of queued clicks/keys!
    let interrupted = match provider {
        RealtimeProvider::GeminiLive => {
            val["serverContent"]["interrupted"].as_bool().unwrap_or(false)
        }
        RealtimeProvider::OpenAiRealtime => {
            val["type"].as_str() == Some("input_audio_buffer.speech_started")
        }
    };
    if interrupted {
        let gen = executor.cancel_all().await;
        info!(gen, monotonic_ms = clock.monotonic_ms(), "user voice interruption flushed action queue");
        return Ok(());
    }

    // Streaming tool calls (Gemini Live `toolCall.functionCalls` or OpenAI `response.function_call_arguments.done`).
    if provider == RealtimeProvider::GeminiLive {
        if let Some(calls) = val["toolCall"]["functionCalls"].as_array() {
            let mut responses = Vec::new();
            for call in calls {
                let id = call["id"].as_str().unwrap_or("").to_string();
                let name = call["name"].as_str().unwrap_or("");
                let args = &call["args"];
                let result = dispatch_tool_call(name, args, executor, overlay).await;
                responses.push(json!({
                    "id": id,
                    "name": name,
                    "response": {
                        "monotonic_ms": clock.monotonic_ms(),
                        "result": result
                    }
                }));
            }
            let reply = json!({ "toolResponse": { "functionResponses": responses } });
            sink.send(Message::Text(reply.to_string()))
                .await
                .map_err(|e| anyhow!("failed sending toolResponse: {e}"))?;
        }
    } else if val["type"].as_str() == Some("response.function_call_arguments.done") {
        let call_id = val["call_id"].as_str().unwrap_or("");
        let name = val["name"].as_str().unwrap_or("");
        let args: Value = val["arguments"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let result = dispatch_tool_call(name, &args, executor, overlay).await;
        let reply = json!({
            "type": "conversation.item.create",
            "item": {
                "type": "function_call_output",
                "call_id": call_id,
                "output": json!({ "monotonic_ms": clock.monotonic_ms(), "result": result }).to_string()
            }
        });
        sink.send(Message::Text(reply.to_string()))
            .await
            .map_err(|e| anyhow!("failed sending function_call_output: {e}"))?;
    } else {
        debug!(event = ?val.get("type"), "realtime server event");
    }

    Ok(())
}

async fn dispatch_tool_call(
    name: &str,
    args: &Value,
    executor: &AsyncActionExecutor,
    overlay: &OverlayHandle,
) -> Value {
    match name {
        "click" => {
            let action = DesktopAction::Click {
                x: args["x"].as_i64().unwrap_or(0) as i32,
                y: args["y"].as_i64().unwrap_or(0) as i32,
                target_label: args["target_label"].as_str().map(str::to_string),
            };
            run_action(executor, action).await
        }
        "type_text" => {
            let action = DesktopAction::TypeText {
                text: args["text"].as_str().unwrap_or("").to_string(),
            };
            run_action(executor, action).await
        }
        "hotkey" => {
            let keys = args["keys"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            run_action(executor, DesktopAction::Hotkey { keys }).await
        }
        "overlay_draw" => match serde_json::from_value::<OverlayCommand>(args["command"].clone()) {
            Ok(cmd) => {
                overlay.send(cmd);
                json!({ "status": "drawn" })
            }
            Err(err) => json!({ "status": "error", "error": err.to_string() }),
        },
        "confirm_hold" => {
            let hold_id = args["hold_id"].as_str().unwrap_or("");
            let approved = args["approved"].as_bool().unwrap_or(false);
            let res = if approved {
                HoldResolution::Approved
            } else {
                HoldResolution::Rejected
            };
            let ok = executor.safety_gate().resolve(hold_id, res).await;
            json!({ "status": if ok { "resolved" } else { "not_found" } })
        }
        other => {
            warn!(tool = other, "unknown realtime tool call");
            json!({ "status": "unknown_tool", "tool": other })
        }
    }
}

async fn run_action(executor: &AsyncActionExecutor, action: DesktopAction) -> Value {
    match executor.enqueue(action, None).await {
        Ok(rx) => match rx.await {
            Ok(outcome) => serde_json::to_value(outcome).unwrap_or(json!({ "status": "ok" })),
            Err(_) => serde_json::to_value(ActionOutcome::Cancelled).unwrap_or(Value::Null),
        },
        Err(e) => json!({ "status": "error", "error": e.to_string() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_payload_includes_host_profile_and_tools() {
        let profile = SymbioteProfile::probe_and_blend();
        let cfg = BridgeConfig {
            provider: RealtimeProvider::GeminiLive,
            model: "gemini-2.5-flash-native-audio-preview".into(),
            api_key: "test-key".into(),
            system_instruction: "Be fast and helpful.".into(),
        };
        let payload = build_setup_payload(&cfg, &profile);
        assert!(payload["setup"]["tools"][0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .len()
            >= 5);
    }
}
