// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand, ValueEnum};
use cua_realtime::bridge::{run_realtime_session, BridgeConfig, RealtimeProvider};
use cua_realtime::executor::{AsyncActionExecutor, SpeedMode};
use cua_realtime::mcp::run_stdio_mcp_server;
use cua_realtime::media::{start_ephemeral_streams, MonotonicClock};
use cua_realtime::overlay::{OverlayCommand, OverlayHandle, Rgba};
use cua_realtime::safety::TwoStageSafetyGate;
use cua_realtime::symbiote::SymbioteProfile;
use std::time::Duration;
use tracing::info;

#[derive(Parser)]
#[command(
    name = "cua-realtime",
    about = "Continuous, voice-steered, real-time desktop agent with Symbiote host auto-configuration"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum ProviderArg {
    GeminiLive,
    OpenaiRealtime,
}

#[derive(Clone, Copy, ValueEnum)]
enum SpeedArg {
    Default,
    Fastest,
}

#[derive(Subcommand)]
enum Commands {
    /// Probe the host machine and print the auto-tuned SymbioteProfile JSON.
    Probe,
    /// Run a local stdio MCP server (zero hosting, zero open ports) for Claude, Codex, and OpenBot.
    Mcp {
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },
    /// Open the native transparent click-through overlay and draw live test annotations.
    OverlayDemo {
        #[arg(long, default_value_t = 3)]
        seconds: u64,
    },
    /// Run the ephemeral zero-disk video + mic PCM pipelines locally and print live metrics.
    StreamTest {
        #[arg(long, default_value_t = 3)]
        seconds: u64,
        #[arg(long, default_value_t = true)]
        audio: bool,
    },
    /// Start the full continuous voice-steered realtime multimodal desktop session.
    Run {
        #[arg(long, value_enum, default_value_t = ProviderArg::GeminiLive)]
        provider: ProviderArg,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, value_enum, default_value_t = SpeedArg::Default)]
        speed: SpeedArg,
        #[arg(long, default_value_t = false)]
        dry_run: bool,
        #[arg(long, default_value_t = true)]
        audio: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // Send tracing logs to stderr so `cua-realtime mcp` keeps stdout strictly JSON-RPC 2.0.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let profile = SymbioteProfile::probe_and_blend();

    match cli.command {
        Commands::Probe => {
            println!("{}", serde_json::to_string_pretty(&profile)?);
        }
        Commands::Mcp { dry_run } => {
            run_stdio_mcp_server(profile, dry_run).await?;
        }
        Commands::OverlayDemo { seconds } => {
            let overlay = OverlayHandle::spawn(&profile);
            tokio::time::sleep(Duration::from_millis(250)).await;
            overlay.send(OverlayCommand::Rect {
                x: 80.0,
                y: 80.0,
                w: 440.0,
                h: 170.0,
                color: Rgba::CYAN,
                stroke_width: 3.0,
                fill_color: None,
            });
            overlay.send(OverlayCommand::Label {
                x: 100.0,
                y: 100.0,
                text: format!("KovaForge Symbiote: {}", profile.profile_name),
                color: Rgba::WHITE,
                bg_color: Some(Rgba::DARK_BG),
                font_size: 20.0,
            });
            overlay.send(OverlayCommand::Checkbox {
                x: 100.0,
                y: 155.0,
                size: 22.0,
                checked: true,
                label: "Click-through transparent overlay live".into(),
                color: Rgba::GREEN,
            });
            overlay.send(OverlayCommand::Circle {
                cx: 560.0,
                cy: 165.0,
                radius: 32.0,
                color: Rgba::AMBER,
                stroke_width: 3.0,
            });
            overlay.send(OverlayCommand::Path {
                points: vec![(100.0, 220.0), (220.0, 200.0), (350.0, 225.0), (490.0, 195.0)],
                color: Rgba::CYAN,
                stroke_width: 3.0,
            });
            tokio::time::sleep(Duration::from_secs(seconds)).await;
            overlay.clear();
            tokio::time::sleep(Duration::from_millis(120)).await;
            overlay.shutdown();
        }
        Commands::StreamTest { seconds, audio } => {
            let clock = MonotonicClock::new();
            let mut handle = start_ephemeral_streams(profile.clone(), clock, audio);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
            let mut video_frames = 0u64;
            let mut video_bytes = 0usize;
            let mut audio_chunks = 0u64;
            let mut audio_bytes = 0usize;

            while tokio::time::Instant::now() < deadline {
                tokio::select! {
                    Ok(vf) = handle.video_rx.recv() => {
                        video_frames += 1;
                        video_bytes += vf.bytes.len();
                    }
                    Ok(ac) = handle.audio_rx.recv() => {
                        audio_chunks += 1;
                        audio_bytes += ac.pcm_s16le.len();
                    }
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
            handle.stop();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "profile": profile.profile_name,
                    "tier": profile.tier,
                    "duration_s": seconds,
                    "video_frames": video_frames,
                    "video_total_kib": video_bytes / 1024,
                    "audio_chunks": audio_chunks,
                    "audio_total_kib": audio_bytes / 1024,
                    "disk_bytes_written": 0
                }))?
            );
        }
        Commands::Run {
            provider,
            model,
            speed,
            dry_run,
            audio,
        } => {
            let (rt_provider, default_model, api_key) = match provider {
                ProviderArg::GeminiLive => (
                    RealtimeProvider::GeminiLive,
                    "gemini-2.5-flash-native-audio-preview",
                    std::env::var("GEMINI_API_KEY")
                        .or_else(|_| std::env::var("GOOGLE_API_KEY"))
                        .map_err(|_| anyhow!("set GEMINI_API_KEY or GOOGLE_API_KEY"))?,
                ),
                ProviderArg::OpenaiRealtime => (
                    RealtimeProvider::OpenAiRealtime,
                    "gpt-4o-realtime-preview",
                    std::env::var("OPENAI_API_KEY")
                        .map_err(|_| anyhow!("set OPENAI_API_KEY"))?,
                ),
            };
            let speed_mode = match speed {
                SpeedArg::Default => SpeedMode::Default,
                SpeedArg::Fastest => SpeedMode::Fastest,
            };
            let clock = MonotonicClock::new();
            let safety = TwoStageSafetyGate::default();
            let executor = AsyncActionExecutor::spawn(profile.clone(), safety, speed_mode, dry_run);
            let overlay = OverlayHandle::spawn(&profile);
            let media = start_ephemeral_streams(profile.clone(), clock, audio);
            let cfg = BridgeConfig {
                provider: rt_provider,
                model: model.unwrap_or_else(|| default_model.to_string()),
                api_key,
                system_instruction: "You are KovaForge Cua Realtime, a continuous voice-steered desktop agent.".into(),
            };
            info!(profile = %profile.profile_name, "starting realtime session");
            run_realtime_session(
                cfg,
                profile,
                clock,
                media.video_rx.resubscribe(),
                media.audio_rx.resubscribe(),
                executor,
                overlay,
            )
            .await?;
        }
    }

    Ok(())
}
