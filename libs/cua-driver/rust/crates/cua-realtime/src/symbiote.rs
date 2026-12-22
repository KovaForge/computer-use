// SPDX-License-Identifier: MIT
// Copyright (c) 2026 KovaForge

//! Host-Adaptive Symbiote Auto-Configurer ("Goa'uld" blending layer).
//!
//! Probes the host machine's real OS, compositor, monitors, GPU/hardware encoders,
//! audio pipelines, input drivers, overlay capabilities, and compute headroom, then
//! synthesizes a [`SymbioteProfile`] tuned to push the host to its optimal ceiling
//! while degrading cleanly on smaller machines.

use serde::{Deserialize, Serialize};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostOs {
    Linux,
    MacOs,
    Windows,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayServer {
    Hyprland,
    WaylandWlroots,
    WaylandGeneric,
    X11,
    Quartz,
    Win32,
    Headless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareEncoder {
    VaapiH264,
    VaapiHevc,
    NvencH264,
    VideoToolboxH264,
    MediaFoundationH264,
    SoftwareJpegDelta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureBackend {
    WaylandWfRecorderVaapi,
    WaylandGrimDelta,
    X11Ffmpeg,
    MacOsScreenCapture,
    WindowsDxgi,
    Synthetic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioBackend {
    PipeWire,
    PulseAudio,
    CoreAudio,
    Wasapi,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputBackend {
    CuaDriverNative,
    WaylandYdotoolWtype,
    X11Xdotool,
    Quartz,
    Win32,
    DryRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayBackend {
    WaylandLayerShell,
    X11RgbaOverlay,
    MacOsNsWindow,
    WindowsLayered,
    HeadlessNoop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostTier {
    /// Workstation / desktop with HW video encode + >=8 cores + >=16 GiB RAM (e.g. Omarchy iMac).
    Ultra,
    /// Modern laptop/desktop with >=4 cores + >=8 GiB RAM.
    High,
    /// Mid-range host or VM.
    Balanced,
    /// Low-power / headless / constrained environment.
    Constrained,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f32,
    pub scale: f32,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub os: HostOs,
    pub arch: String,
    pub display_server: DisplayServer,
    pub is_omarchy: bool,
    pub cpu_cores: usize,
    pub total_ram_mib: u64,
    pub available_ram_mib: u64,
    pub monitors: Vec<MonitorInfo>,
    pub hardware_encoders: Vec<HardwareEncoder>,
    pub capture_backend: CaptureBackend,
    pub audio_backend: AudioBackend,
    pub input_backend: InputBackend,
    pub overlay_backend: OverlayBackend,
    pub vaapi_render_node: Option<String>,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SymbioteProfile {
    pub tier: HostTier,
    pub profile_name: String,
    pub capabilities: HostCapabilities,
    /// Variable frame rate during active motion/interaction.
    pub video_active_fps: f32,
    /// Variable frame rate when screen is idle (delta-gated).
    pub video_idle_fps: f32,
    /// Maximum encoded frame width sent to realtime multimodal API.
    pub video_max_width: u32,
    /// JPEG quality (1-100) for ephemeral delta frames.
    pub jpeg_quality: u8,
    /// Pixel delta ratio threshold (0.0-1.0) below which idle frames are skipped.
    pub delta_skip_threshold: f32,
    /// Preferred hardware encoder when H.264/WebRTC streaming is enabled.
    pub preferred_encoder: HardwareEncoder,
    /// Live mic PCM sample rate (Hz) — 16000 Hz mono s16le matches Gemini Live & OpenAI Realtime.
    pub audio_sample_rate_hz: u32,
    /// Audio chunk duration (ms) for low-latency streaming.
    pub audio_chunk_ms: u32,
    /// Default safe pacing between actions (ms).
    pub default_action_pacing_ms: u64,
    /// Fastest burst pacing between actions (ms).
    pub fastest_action_pacing_ms: u64,
    /// Stage-1 fast safety interceptor target budget (ms).
    pub safety_stage1_budget_ms: u64,
    /// Transparent overlay redraw ceiling (Hz).
    pub overlay_max_hz: u32,
    /// Ephemeral RAM ring buffer limit (MiB) — zero disk retention.
    pub ephemeral_ram_budget_mib: usize,
}

impl SymbioteProfile {
    /// Probe the current host machine live and auto-configure the optimal profile.
    pub fn probe_and_blend() -> Self {
        let caps = probe_host_capabilities();
        Self::from_capabilities(caps)
    }

    /// Synthesize a tuned [`SymbioteProfile`] purely from probed [`HostCapabilities`].
    pub fn from_capabilities(caps: HostCapabilities) -> Self {
        let has_hw_encode = caps
            .hardware_encoders
            .iter()
            .any(|e| *e != HardwareEncoder::SoftwareJpegDelta);

        let tier = if caps.cpu_cores >= 8 && caps.total_ram_mib >= 16_384 && has_hw_encode {
            HostTier::Ultra
        } else if caps.cpu_cores >= 4 && caps.total_ram_mib >= 8_192 {
            HostTier::High
        } else if caps.cpu_cores >= 2 && caps.total_ram_mib >= 4_096 {
            HostTier::Balanced
        } else {
            HostTier::Constrained
        };

        let preferred_encoder = caps
            .hardware_encoders
            .first()
            .copied()
            .unwrap_or(HardwareEncoder::SoftwareJpegDelta);

        let (
            video_active_fps,
            video_idle_fps,
            video_max_width,
            jpeg_quality,
            default_action_pacing_ms,
            fastest_action_pacing_ms,
            overlay_max_hz,
            ephemeral_ram_budget_mib,
        ) = match tier {
            HostTier::Ultra => (10.0, 1.0, 1920, 82, 35, 2, 60, 256),
            HostTier::High => (6.0, 1.0, 1600, 78, 45, 5, 60, 128),
            HostTier::Balanced => (3.0, 0.5, 1280, 72, 60, 10, 30, 64),
            HostTier::Constrained => (1.5, 0.25, 1024, 65, 80, 20, 15, 32),
        };

        let profile_name = format!(
            "{:?}-{:?}-{:?}",
            tier,
            if caps.is_omarchy {
                DisplayServer::Hyprland
            } else {
                caps.display_server
            },
            preferred_encoder
        )
        .to_lowercase();

        Self {
            tier,
            profile_name,
            capabilities: caps,
            video_active_fps,
            video_idle_fps,
            video_max_width,
            jpeg_quality,
            delta_skip_threshold: 0.004,
            preferred_encoder,
            audio_sample_rate_hz: 16_000,
            audio_chunk_ms: 40,
            default_action_pacing_ms,
            fastest_action_pacing_ms,
            safety_stage1_budget_ms: 5,
            overlay_max_hz,
            ephemeral_ram_budget_mib,
        }
    }
}

pub fn probe_host_capabilities() -> HostCapabilities {
    let os = if cfg!(target_os = "linux") {
        HostOs::Linux
    } else if cfg!(target_os = "macos") {
        HostOs::MacOs
    } else if cfg!(target_os = "windows") {
        HostOs::Windows
    } else {
        HostOs::Unknown
    };

    let arch = std::env::consts::ARCH.to_string();
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let (total_ram_mib, available_ram_mib) = probe_memory_mib();
    let is_omarchy = std::path::Path::new("/usr/share/omarchy").exists();

    let display_server = probe_display_server(os);
    let monitors = probe_monitors(display_server);
    let (hardware_encoders, vaapi_render_node) = probe_hardware_encoders(os);

    let capture_backend = select_capture_backend(os, display_server, &hardware_encoders);
    let audio_backend = select_audio_backend(os);
    let input_backend = select_input_backend(os, display_server);
    let overlay_backend = select_overlay_backend(os, display_server);

    let mut extensions = Vec::new();
    if is_omarchy {
        extensions.push("omarchy-hyprland-ipc".to_string());
    }
    if has_bin("cua-driver") {
        extensions.push("cua-driver-cli".to_string());
    }
    if has_bin("wf-recorder") {
        extensions.push("wf-recorder-hw".to_string());
    }
    if has_bin("grim") {
        extensions.push("wayland-grim".to_string());
    }
    if has_bin("pw-record") {
        extensions.push("pipewire-pcm".to_string());
    }
    if has_bin("ydotool") {
        extensions.push("uinput-ydotool".to_string());
    }
    if has_bin("wtype") {
        extensions.push("wayland-wtype".to_string());
    }
    if vaapi_render_node.is_some() {
        extensions.push("vaapi-drm".to_string());
    }

    HostCapabilities {
        os,
        arch,
        display_server,
        is_omarchy,
        cpu_cores,
        total_ram_mib,
        available_ram_mib,
        monitors,
        hardware_encoders,
        capture_backend,
        audio_backend,
        input_backend,
        overlay_backend,
        vaapi_render_node,
        extensions,
    }
}

fn has_bin(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// FORK PATCH: #2 - shared live Hyprland signature discovery (prefers matching hyprland.lock + alive PID, skips symlinks).
fn is_valid_hyprland_signature(signature: &str) -> bool {
    !signature.is_empty()
        && signature
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_hyprland_lock(content: &str) -> Option<(u32, String)> {
    let mut lines = content.lines();
    let pid = lines.next()?.trim().parse::<u32>().ok()?;
    if pid == 0 {
        return None;
    }
    let display = lines.next()?.trim();
    if display.is_empty() {
        return None;
    }
    Some((pid, display.to_string()))
}

fn hyprland_lock_matches(instance_dir: &std::path::Path, wayland_display: Option<&str>) -> bool {
    let lock_path = instance_dir.join("hyprland.lock");
    let Ok(meta) = std::fs::symlink_metadata(&lock_path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let Ok(content) = std::fs::read_to_string(&lock_path) else {
        return false;
    };
    let Some((pid, lock_display)) = parse_hyprland_lock(&content) else {
        return false;
    };
    if !std::path::Path::new(&format!("/proc/{pid}")).exists() {
        return false;
    }
    match wayland_display {
        Some(expected) if !expected.is_empty() => lock_display == expected,
        _ => true,
    }
}

pub fn discover_hyprland_signature_in(
    runtime: &std::path::Path,
    wayland_display: Option<&str>,
) -> Option<String> {
    if !runtime.is_absolute() {
        return None;
    }
    let hypr_dir = runtime.join("hypr");
    let hypr_meta = std::fs::symlink_metadata(&hypr_dir).ok()?;
    if !hypr_meta.file_type().is_dir() {
        return None;
    }
    let mut best: Option<(bool, std::time::SystemTime, String)> = None;
    for entry in std::fs::read_dir(&hypr_dir).ok()?.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !is_valid_hyprland_signature(name) {
            continue;
        }
        let instance_dir = entry.path();
        let sock = instance_dir.join(".socket.sock");
        let Ok(sock_meta) = std::fs::symlink_metadata(&sock) else {
            continue;
        };
        #[cfg(unix)]
        if !std::os::unix::fs::FileTypeExt::is_socket(&sock_meta.file_type()) {
            continue;
        }
        let mtime = sock_meta
            .modified()
            .or_else(|_| entry.metadata().and_then(|m| m.modified()))
            .unwrap_or(std::time::UNIX_EPOCH);
        let lock_match = hyprland_lock_matches(&instance_dir, wayland_display);
        let replace = match &best {
            None => true,
            Some((best_match, best_time, _)) => {
                (lock_match, mtime) > (*best_match, *best_time)
            }
        };
        if replace {
            best = Some((lock_match, mtime, name.to_string()));
        }
    }
    best.map(|(_, _, sig)| sig)
}

pub fn discover_hyprland_signature() -> Option<String> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from)?;
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    discover_hyprland_signature_in(&runtime, wayland_display.as_deref())
}

fn probe_display_server(os: HostOs) -> DisplayServer {
    match os {
        HostOs::MacOs => DisplayServer::Quartz,
        HostOs::Windows => DisplayServer::Win32,
        HostOs::Linux => {
            if discover_hyprland_signature().is_some()
                || std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|s| !s.is_empty())
            {
                DisplayServer::Hyprland
            } else if std::env::var_os("WAYLAND_DISPLAY").is_some()
                || std::env::var("XDG_SESSION_TYPE")
                    .map(|v| v.eq_ignore_ascii_case("wayland"))
                    .unwrap_or(false)
            {
                if has_bin("grim") || has_bin("wf-recorder") {
                    DisplayServer::WaylandWlroots
                } else {
                    DisplayServer::WaylandGeneric
                }
            } else if std::env::var_os("DISPLAY").is_some() {
                DisplayServer::X11
            } else {
                DisplayServer::Headless
            }
        }
        HostOs::Unknown => DisplayServer::Headless,
    }
}

fn probe_memory_mib() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = std::fs::read_to_string("/proc/meminfo") {
            let mut total_kib = 0u64;
            let mut avail_kib = 0u64;
            for line in content.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    total_kib = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                    avail_kib = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                }
            }
            if total_kib > 0 {
                return (total_kib / 1024, avail_kib / 1024);
            }
        }
    }
    (8192, 4096)
}

fn probe_monitors(display_server: DisplayServer) -> Vec<MonitorInfo> {
    if display_server == DisplayServer::Hyprland {
        let mut cmd = Command::new("hyprctl");
        cmd.args(["monitors", "-j"]);
        if let Some(sig) = discover_hyprland_signature() {
            cmd.env("HYPRLAND_INSTANCE_SIGNATURE", sig);
        }
        if let Ok(out) = cmd.output() {
            if out.status.success() {
                if let Ok(vals) = serde_json::from_slice::<Vec<serde_json::Value>>(&out.stdout) {
                    let parsed: Vec<MonitorInfo> = vals
                        .iter()
                        .enumerate()
                        .map(|(i, m)| MonitorInfo {
                            name: m["name"].as_str().unwrap_or("unknown").to_string(),
                            width: m["width"].as_u64().unwrap_or(1920) as u32,
                            height: m["height"].as_u64().unwrap_or(1080) as u32,
                            refresh_hz: m["refreshRate"].as_f64().unwrap_or(60.0) as f32,
                            scale: m["scale"].as_f64().unwrap_or(1.0) as f32,
                            primary: m["focused"].as_bool().unwrap_or(i == 0),
                        })
                        .collect();
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }
        }
    }
    vec![MonitorInfo {
        name: "default".to_string(),
        width: 1920,
        height: 1080,
        refresh_hz: 60.0,
        scale: 1.0,
        primary: true,
    }]
}

fn probe_hardware_encoders(os: HostOs) -> (Vec<HardwareEncoder>, Option<String>) {
    let mut encoders = Vec::new();
    let mut render_node = None;

    match os {
        HostOs::Linux => {
            if std::path::Path::new("/dev/dri/renderD128").exists() {
                render_node = Some("/dev/dri/renderD128".to_string());
            }
            if let Ok(out) = Command::new("vainfo").output() {
                let text = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if text.contains("VAProfileH264") && text.contains("VAEntrypointEncSlice") {
                    encoders.push(HardwareEncoder::VaapiH264);
                }
                if text.contains("VAProfileHEVC") && text.contains("VAEntrypointEncSlice") {
                    encoders.push(HardwareEncoder::VaapiHevc);
                }
            }
            if has_bin("nvidia-smi") {
                encoders.push(HardwareEncoder::NvencH264);
            }
        }
        HostOs::MacOs => encoders.push(HardwareEncoder::VideoToolboxH264),
        HostOs::Windows => encoders.push(HardwareEncoder::MediaFoundationH264),
        HostOs::Unknown => {}
    }

    encoders.push(HardwareEncoder::SoftwareJpegDelta);
    (encoders, render_node)
}

fn select_capture_backend(
    os: HostOs,
    display: DisplayServer,
    encoders: &[HardwareEncoder],
) -> CaptureBackend {
    match os {
        HostOs::Linux => match display {
            DisplayServer::Hyprland | DisplayServer::WaylandWlroots => {
                if has_bin("grim") {
                    CaptureBackend::WaylandGrimDelta
                } else if has_bin("wf-recorder")
                    && encoders.contains(&HardwareEncoder::VaapiH264)
                {
                    CaptureBackend::WaylandWfRecorderVaapi
                } else {
                    CaptureBackend::Synthetic
                }
            }
            DisplayServer::X11 => CaptureBackend::X11Ffmpeg,
            _ => CaptureBackend::Synthetic,
        },
        HostOs::MacOs => CaptureBackend::MacOsScreenCapture,
        HostOs::Windows => CaptureBackend::WindowsDxgi,
        HostOs::Unknown => CaptureBackend::Synthetic,
    }
}

fn select_audio_backend(os: HostOs) -> AudioBackend {
    match os {
        HostOs::Linux => {
            if has_bin("pw-record") {
                AudioBackend::PipeWire
            } else if has_bin("parecord") {
                AudioBackend::PulseAudio
            } else {
                AudioBackend::Unavailable
            }
        }
        HostOs::MacOs => AudioBackend::CoreAudio,
        HostOs::Windows => AudioBackend::Wasapi,
        HostOs::Unknown => AudioBackend::Unavailable,
    }
}

fn select_input_backend(os: HostOs, display: DisplayServer) -> InputBackend {
    match os {
        HostOs::Linux => {
            if matches!(
                display,
                DisplayServer::Hyprland | DisplayServer::WaylandWlroots | DisplayServer::WaylandGeneric
            ) && (has_bin("ydotool") || has_bin("wtype"))
            {
                InputBackend::WaylandYdotoolWtype
            } else if has_bin("cua-driver") {
                InputBackend::CuaDriverNative
            } else if display == DisplayServer::X11 && has_bin("xdotool") {
                InputBackend::X11Xdotool
            } else {
                InputBackend::DryRun
            }
        }
        HostOs::MacOs => InputBackend::Quartz,
        HostOs::Windows => InputBackend::Win32,
        HostOs::Unknown => InputBackend::DryRun,
    }
}

fn select_overlay_backend(os: HostOs, display: DisplayServer) -> OverlayBackend {
    match os {
        HostOs::Linux => match display {
            DisplayServer::Hyprland | DisplayServer::WaylandWlroots => {
                OverlayBackend::WaylandLayerShell
            }
            DisplayServer::X11 => OverlayBackend::X11RgbaOverlay,
            _ => OverlayBackend::HeadlessNoop,
        },
        HostOs::MacOs => OverlayBackend::MacOsNsWindow,
        HostOs::Windows => OverlayBackend::WindowsLayered,
        HostOs::Unknown => OverlayBackend::HeadlessNoop,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omarchy_imac_blends_to_ultra_tier() {
        let caps = HostCapabilities {
            os: HostOs::Linux,
            arch: "x86_64".into(),
            display_server: DisplayServer::Hyprland,
            is_omarchy: true,
            cpu_cores: 12,
            total_ram_mib: 63_488,
            available_ram_mib: 25_000,
            monitors: vec![MonitorInfo {
                name: "DP-1".into(),
                width: 5120,
                height: 2880,
                refresh_hz: 60.0,
                scale: 2.0,
                primary: true,
            }],
            hardware_encoders: vec![
                HardwareEncoder::VaapiH264,
                HardwareEncoder::VaapiHevc,
                HardwareEncoder::SoftwareJpegDelta,
            ],
            capture_backend: CaptureBackend::WaylandGrimDelta,
            audio_backend: AudioBackend::PipeWire,
            input_backend: InputBackend::WaylandYdotoolWtype,
            overlay_backend: OverlayBackend::WaylandLayerShell,
            vaapi_render_node: Some("/dev/dri/renderD128".into()),
            extensions: vec!["omarchy-hyprland-ipc".into(), "vaapi-drm".into()],
        };
        let profile = SymbioteProfile::from_capabilities(caps);
        assert_eq!(profile.tier, HostTier::Ultra);
        assert_eq!(profile.preferred_encoder, HardwareEncoder::VaapiH264);
        assert_eq!(profile.video_active_fps, 10.0);
        assert_eq!(profile.fastest_action_pacing_ms, 2);
        assert_eq!(profile.overlay_max_hz, 60);
    }

    #[test]
    fn constrained_vps_degrades_gracefully() {
        let caps = HostCapabilities {
            os: HostOs::Linux,
            arch: "x86_64".into(),
            display_server: DisplayServer::Headless,
            is_omarchy: false,
            cpu_cores: 2,
            total_ram_mib: 2048,
            available_ram_mib: 1024,
            monitors: vec![],
            hardware_encoders: vec![HardwareEncoder::SoftwareJpegDelta],
            capture_backend: CaptureBackend::Synthetic,
            audio_backend: AudioBackend::Unavailable,
            input_backend: InputBackend::DryRun,
            overlay_backend: OverlayBackend::HeadlessNoop,
            vaapi_render_node: None,
            extensions: vec![],
        };
        let profile = SymbioteProfile::from_capabilities(caps);
        assert_eq!(profile.tier, HostTier::Constrained);
        assert_eq!(profile.video_max_width, 1024);
        assert_eq!(profile.ephemeral_ram_budget_mib, 32);
    }

    // FORK PATCH: #2 - unit test for shared Hyprland signature discovery.
    #[cfg(unix)]
    #[test]
    fn discover_hyprland_signature_prefers_live_lock_match_and_skips_invalid() {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().unwrap();
        let runtime = dir.path();
        let hypr = runtime.join("hypr");
        std::fs::create_dir_all(&hypr).unwrap();
        let my_pid = std::process::id();

        let other = hypr.join("other_sig");
        std::fs::create_dir_all(&other).unwrap();
        let _other_sock = UnixListener::bind(other.join(".socket.sock")).unwrap();
        std::fs::write(other.join("hyprland.lock"), format!("{my_pid}\nwayland-2\n")).unwrap();

        let live = hypr.join("live_sig");
        std::fs::create_dir_all(&live).unwrap();
        let _live_sock = UnixListener::bind(live.join(".socket.sock")).unwrap();
        std::fs::write(live.join("hyprland.lock"), format!("{my_pid}\nwayland-1\n")).unwrap();

        let dead = hypr.join("dead_lock");
        std::fs::create_dir_all(&dead).unwrap();
        let _dead_sock = UnixListener::bind(dead.join(".socket.sock")).unwrap();
        std::fs::write(dead.join("hyprland.lock"), "4294967294\nwayland-1\n").unwrap();

        let bad = hypr.join("bad-sig");
        std::fs::create_dir_all(&bad).unwrap();
        let _bad_sock = UnixListener::bind(bad.join(".socket.sock")).unwrap();

        let sym = hypr.join("sym_sig");
        std::os::unix::fs::symlink(&live, &sym).unwrap();

        assert_eq!(
            discover_hyprland_signature_in(runtime, Some("wayland-1")),
            Some("live_sig".to_string())
        );
        assert_eq!(
            discover_hyprland_signature_in(std::path::Path::new("relative"), Some("wayland-1")),
            None
        );
    }
}
