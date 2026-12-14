// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

//! Module 1: Continuous Ephemeral Video and Audio Ingestion.
//!
//! - Replaces discrete screenshot polling with a persistent, variable-frame-rate
//!   in-memory JPEG delta stream (plus optional VA-API H.264 pipe on supported hosts).
//! - Streams live raw 16 kHz mono s16le PCM microphone frames via PipeWire / PulseAudio.
//! - Zero disk retention: all media frames stay strictly in bounded RAM channels.

use crate::symbiote::{AudioBackend, CaptureBackend, SymbioteProfile};
use anyhow::{anyhow, Context, Result};
use sha2::{Digest, Sha256};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

/// Monotonic + wall-clock timestamp injected into every media frame and bridge event.
#[derive(Debug, Clone, Copy)]
pub struct MonotonicClock {
    origin: Instant,
}

impl MonotonicClock {
    pub fn new() -> Self {
        Self {
            origin: Instant::now(),
        }
    }

    pub fn monotonic_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }

    pub fn wall_clock_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

impl Default for MonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub seq: u64,
    pub monotonic_ms: u64,
    pub wall_clock_ms: u64,
    pub mime_type: String,
    pub changed_ratio: f32,
    /// Ephemeral encoded frame bytes (JPEG or Annex-B H.264) held purely in RAM.
    pub bytes: Arc<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub seq: u64,
    pub monotonic_ms: u64,
    pub wall_clock_ms: u64,
    pub sample_rate_hz: u32,
    pub channels: u16,
    /// Ephemeral raw 16-bit signed little-endian PCM bytes held purely in RAM.
    pub pcm_s16le: Arc<Vec<u8>>,
}

/// Handle to stop continuous ephemeral video/audio capture cleanly.
pub struct MediaStreamHandle {
    stop: Arc<AtomicBool>,
    pub video_rx: broadcast::Receiver<VideoFrame>,
    pub audio_rx: broadcast::Receiver<AudioChunk>,
}

impl MediaStreamHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

impl Drop for MediaStreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Fast byte-level change detector for variable frame-rate delta gating.
/// Returns `0.0` for identical frames and a sampled byte-difference ratio in `(0.0, 1.0]`.
pub fn estimate_delta_ratio(prev: &[u8], curr: &[u8]) -> f32 {
    if prev.is_empty() || curr.is_empty() {
        return 1.0;
    }
    let len_diff = prev.len().abs_diff(curr.len()) as f32 / prev.len().max(curr.len()) as f32;
    if len_diff > 0.15 {
        return len_diff.min(1.0);
    }
    let min_len = prev.len().min(curr.len());
    let step = (min_len / 512).max(1);
    let mut diffs = 0usize;
    let mut samples = 0usize;
    let mut i = 0usize;
    while i < min_len {
        if prev[i].abs_diff(curr[i]) > 6 {
            diffs += 1;
        }
        samples += 1;
        i += step;
    }
    if samples == 0 {
        0.0
    } else {
        diffs as f32 / samples as f32
    }
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().into()
}

    /// Capture a single JPEG frame directly into RAM (zero disk writes) and return
    /// `(jpeg_bytes, capture_width, capture_height, logical_width, logical_height)`.
    pub fn primary_logical_dimensions(profile: &SymbioteProfile) -> (u32, u32) {
        profile
            .capabilities
            .monitors
            .iter()
            .find(|m| m.primary)
            .or_else(|| profile.capabilities.monitors.first())
            .map(|m| {
                let lw = ((m.width as f32) / m.scale.max(1.0)).round() as u32;
                let lh = ((m.height as f32) / m.scale.max(1.0)).round() as u32;
                (lw.max(1), lh.max(1))
            })
            .unwrap_or((1920, 1080))
    }

    /// Parse width and height directly from a JPEG SOF0/SOF2 header in RAM (zero deps).
    pub fn parse_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
        if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
            return None;
        }
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
            if matches!(marker, 0xC0 | 0xC1 | 0xC2 | 0xC3) && i + 7 < bytes.len() {
                let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                return Some((w, h));
            }
            if seg_len < 2 {
                break;
            }
            i += seg_len;
        }
        None
    }

/// Capture a single JPEG frame directly into RAM (zero disk writes).
pub async fn capture_ephemeral_jpeg(profile: &SymbioteProfile) -> Result<Vec<u8>> {
    match profile.capabilities.capture_backend {
        CaptureBackend::WaylandGrimDelta | CaptureBackend::WaylandWfRecorderVaapi => {
            let quality = profile.jpeg_quality.to_string();
            let scale = compute_grim_scale(profile);
            let mut cmd = Command::new("grim");
            cmd.args(["-t", "jpeg", "-q", &quality]);
            if scale < 0.99 {
                cmd.args(["-s", &format!("{:.3}", scale)]);
            }
            cmd.arg("-");
            cmd.stdout(Stdio::piped()).stderr(Stdio::null());
            let out = cmd.output().await.context("failed to execute grim")?;
            if !out.status.success() {
                return Err(anyhow!("grim exited with status {}", out.status));
            }
            Ok(out.stdout)
        }
        CaptureBackend::X11Ffmpeg => {
            let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
            let out = Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-f",
                    "x11grab",
                    "-i",
                    &display,
                    "-vframes",
                    "1",
                    "-f",
                    "image2pipe",
                    "-vcodec",
                    "mjpeg",
                    "pipe:1",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output()
                .await
                .context("failed to execute ffmpeg x11grab")?;
            if !out.status.success() {
                return Err(anyhow!("ffmpeg x11grab exited with {}", out.status));
            }
            Ok(out.stdout)
        }
        _ => Err(anyhow!(
            "capture backend {:?} not active on this host",
            profile.capabilities.capture_backend
        )),
    }
}

fn compute_grim_scale(profile: &SymbioteProfile) -> f32 {
    let primary_w = profile
        .capabilities
        .monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| profile.capabilities.monitors.first())
        .map(|m| m.width)
        .unwrap_or(1920);
    if primary_w > profile.video_max_width && primary_w > 0 {
        (profile.video_max_width as f32 / primary_w as f32).clamp(0.25, 1.0)
    } else {
        1.0
    }
}

/// Start both the ephemeral variable-FPS video pipeline and live PCM mic audio pipeline.
/// All buffers remain strictly in RAM; dropping the returned [`MediaStreamHandle`] stops both tasks.
pub fn start_ephemeral_streams(
    profile: SymbioteProfile,
    clock: MonotonicClock,
    enable_audio: bool,
) -> MediaStreamHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let (video_tx, video_rx) = broadcast::channel::<VideoFrame>(32);
    let (audio_tx, audio_rx) = broadcast::channel::<AudioChunk>(64);

    // 1. Variable-FPS Ephemeral Video Delta Stream Task
    {
        let stop = stop.clone();
        let profile = profile.clone();
        let video_tx = video_tx.clone();
        tokio::spawn(async move {
            let active_interval = Duration::from_secs_f32(1.0 / profile.video_active_fps.max(0.5));
            let idle_interval = Duration::from_secs_f32(1.0 / profile.video_idle_fps.max(0.2));
            let seq = AtomicU64::new(0);
            let mut prev_bytes: Vec<u8> = Vec::new();
            let mut prev_hash: [u8; 32] = [0; 32];
            let mut last_emit = Instant::now() - idle_interval;

            info!(
                backend = ?profile.capabilities.capture_backend,
                active_fps = profile.video_active_fps,
                idle_fps = profile.video_idle_fps,
                "ephemeral video delta stream started (zero disk retention)"
            );

            while !stop.load(Ordering::SeqCst) {
                let tick_start = Instant::now();
                match capture_ephemeral_jpeg(&profile).await {
                    Ok(bytes) if !bytes.is_empty() => {
                        let hash = sha256_bytes(&bytes);
                        let changed_ratio = if hash == prev_hash {
                            0.0
                        } else {
                            estimate_delta_ratio(&prev_bytes, &bytes)
                        };
                        let idle_due = last_emit.elapsed() >= idle_interval;
                        if changed_ratio >= profile.delta_skip_threshold || idle_due {
                            let frame_seq = seq.fetch_add(1, Ordering::Relaxed) + 1;
                            prev_hash = hash;
                            prev_bytes = bytes.clone();
                            last_emit = Instant::now();
                            let frame = VideoFrame {
                                seq: frame_seq,
                                monotonic_ms: clock.monotonic_ms(),
                                wall_clock_ms: MonotonicClock::wall_clock_ms(),
                                mime_type: "image/jpeg".to_string(),
                                changed_ratio,
                                bytes: Arc::new(bytes),
                            };
                            let _ = video_tx.send(frame);
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        debug!("video capture frame skipped: {err}");
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                }
                let elapsed = tick_start.elapsed();
                if elapsed < active_interval {
                    tokio::time::sleep(active_interval - elapsed).await;
                }
            }
            info!("ephemeral video stream stopped");
        });
    }

    // 2. Live Ephemeral Microphone PCM Audio Stream Task
    if enable_audio {
        let stop = stop.clone();
        let audio_tx = audio_tx.clone();
        let sample_rate = profile.audio_sample_rate_hz;
        let chunk_ms = profile.audio_chunk_ms;
        let backend = profile.capabilities.audio_backend;

        tokio::spawn(async move {
            let bytes_per_chunk = ((sample_rate as usize) * 2 * (chunk_ms as usize)) / 1000;
            let mut cmd = match backend {
                AudioBackend::PipeWire => {
                    let mut c = Command::new("pw-record");
                    c.args([
                        "--format",
                        "s16",
                        "--rate",
                        &sample_rate.to_string(),
                        "--channels",
                        "1",
                        "-",
                    ]);
                    c
                }
                AudioBackend::PulseAudio => {
                    let mut c = Command::new("parecord");
                    c.args([
                        "--format=s16le",
                        &format!("--rate={sample_rate}"),
                        "--channels=1",
                        "--raw",
                    ]);
                    c
                }
                _ => {
                    warn!(?backend, "live mic audio backend unavailable; audio stream disabled");
                    return;
                }
            };

            cmd.stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(err) => {
                    warn!("failed to spawn audio capture ({backend:?}): {err}");
                    return;
                }
            };

            let Some(mut stdout) = child.stdout.take() else {
                return;
            };

            info!(
                ?backend,
                sample_rate,
                chunk_ms,
                bytes_per_chunk,
                "ephemeral PCM microphone stream started (zero disk retention)"
            );

            let mut seq = 0u64;
            let mut buf = vec![0u8; bytes_per_chunk.max(640)];
            while !stop.load(Ordering::SeqCst) {
                match stdout.read_exact(&mut buf).await {
                    Ok(_) => {
                        seq += 1;
                        let chunk = AudioChunk {
                            seq,
                            monotonic_ms: clock.monotonic_ms(),
                            wall_clock_ms: MonotonicClock::wall_clock_ms(),
                            sample_rate_hz: sample_rate,
                            channels: 1,
                            pcm_s16le: Arc::new(buf.clone()),
                        };
                        let _ = audio_tx.send(chunk);
                    }
                    Err(err) => {
                        if !stop.load(Ordering::SeqCst) {
                            warn!("audio stream ended: {err}");
                        }
                        break;
                    }
                }
            }
            let _ = child.kill().await;
            info!("ephemeral PCM microphone stream stopped");
        });
    }

    MediaStreamHandle {
        stop,
        video_rx,
        audio_rx,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_ratio_detects_identical_vs_changed_frames() {
        let a = vec![100u8; 4096];
        let b = vec![100u8; 4096];
        assert_eq!(estimate_delta_ratio(&a, &b), 0.0);

        let mut c = a.clone();
        for byte in c.iter_mut().step_by(2) {
            *byte = 200;
        }
        assert!(estimate_delta_ratio(&a, &c) > 0.4);
    }

    #[test]
    fn monotonic_clock_advances() {
        let clock = MonotonicClock::new();
        let t0 = clock.monotonic_ms();
        std::thread::sleep(Duration::from_millis(5));
        assert!(clock.monotonic_ms() >= t0);
        assert!(MonotonicClock::wall_clock_ms() > 1_700_000_000_000);
    }
}
