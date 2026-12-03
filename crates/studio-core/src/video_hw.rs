use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Single hardware encoder probe timeout. High-load cold GPU/driver init on Windows
/// Optimus laptops can take a few seconds on the very first call, while healthy warm
/// probes return immediately without waiting for the timeout.
const PROBE_TIMEOUT_MS: u64 = 8_000;

/// Priority order for hardware H.264 encoders.
const HW_ENCODER_CANDIDATES: &[&str] = &["h264_nvenc", "h264_qsv", "h264_amf"];

static PROBE_CACHE: OnceLock<Mutex<HashMap<PathBuf, VideoHardwareInfo>>> = OnceLock::new();

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VideoHardwareInfo {
    pub active_encoder: String,
    pub display_name: String,
    pub hardware_accelerated: bool,
    pub available_encoders: Vec<String>,
    pub probe_ms: u64,
}

/// Suppresses the console window flash when spawning FFmpeg / ffprobe from Windows GUI apps.
pub(crate) fn apply_no_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// Human-readable encoder label for UI badges and diagnostics.
pub fn encoder_display_name(encoder: &str) -> &'static str {
    match encoder {
        "h264_nvenc" => "NVIDIA NVENC (GPU 硬件加速)",
        "h264_qsv" => "Intel Quick Sync (GPU 硬件加速)",
        "h264_amf" => "AMD AMF (GPU 硬件加速)",
        _ => "CPU x264 多线程软编",
    }
}

/// Builds FFmpeg H.264 video codec arguments for the selected hardware or CPU encoder.
pub fn h264_encode_args(encoder: &str) -> Vec<OsString> {
    let args: &[&str] = match encoder {
        "h264_nvenc" => &[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p4",
            "-tune",
            "hq",
            "-rc",
            "vbr",
            "-cq",
            "22",
            "-b:v",
            "0",
            "-pix_fmt",
            "yuv420p",
        ],
        "h264_qsv" => &[
            "-c:v",
            "h264_qsv",
            "-preset",
            "veryfast",
            "-global_quality",
            "22",
            "-pix_fmt",
            "yuv420p",
        ],
        "h264_amf" => &[
            "-c:v",
            "h264_amf",
            "-quality",
            "balanced",
            "-pix_fmt",
            "yuv420p",
        ],
        _ => &[
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "21",
            "-threads",
            "0",
            "-pix_fmt",
            "yuv420p",
        ],
    };
    args.iter().map(OsString::from).collect()
}

/// Probes available H.264 hardware encoders using a tiny 1-frame real FFmpeg encode test,
/// caching the result per `ffmpeg_program` path so repeated lookups return in ~0 ms.
///
/// Falls back cleanly to `libx264` when FFmpeg is absent, mocked, or no GPU encoder succeeds.
pub fn probe_hardware_encoders(ffmpeg_program: &Path) -> VideoHardwareInfo {
    let cache_key = ffmpeg_program.to_path_buf();
    let cache = PROBE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&cache_key) {
            return hit.clone();
        }
    }

    let info = probe_hardware_encoders_uncached(ffmpeg_program);

    if let Ok(mut guard) = cache.lock() {
        // Re-check in case another thread populated the same entry concurrently.
        if let Some(hit) = guard.get(&cache_key) {
            return hit.clone();
        }
        guard.insert(cache_key, info.clone());
    }
    info
}

pub(crate) fn probe_hardware_encoders_uncached(ffmpeg_program: &Path) -> VideoHardwareInfo {
    let started = Instant::now();
    let mut available_encoders: Vec<String> = Vec::new();
    let mut active_encoder = "libx264".to_owned();
    let mut hardware_accelerated = false;

    for &candidate in HW_ENCODER_CANDIDATES {
        match probe_single_encoder(ffmpeg_program, candidate, PROBE_TIMEOUT_MS) {
            ProbeOutcome::Supported => {
                available_encoders.push(candidate.to_owned());
                active_encoder = candidate.to_owned();
                hardware_accelerated = true;
                // Short-circuit once the highest-priority hardware encoder passes live
                // verification; probing lower-priority drivers (e.g. QSV on dual-GPU laptops)
                // can otherwise stall for tens of seconds without improving the selected encoder.
                break;
            }
            ProbeOutcome::BinaryMissing => {
                break;
            }
            ProbeOutcome::Unsupported => {}
        }
    }

    available_encoders.push("libx264".to_owned());
    let probe_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let display_name = encoder_display_name(&active_encoder).to_owned();

    VideoHardwareInfo {
        active_encoder,
        display_name,
        hardware_accelerated,
        available_encoders,
        probe_ms,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeOutcome {
    Supported,
    Unsupported,
    BinaryMissing,
}

fn probe_single_encoder(ffmpeg_program: &Path, encoder: &str, timeout_ms: u64) -> ProbeOutcome {
    // Use 256x144 (16:9, 16px-aligned) instead of 128x128: NVIDIA NVENC enforces a minimum
    // frame dimension of 145x49 and rejects 128x128 with "invalid param (8)".
    let mut args: Vec<OsString> = vec![
        OsString::from("-hide_banner"),
        OsString::from("-nostdin"),
        OsString::from("-v"),
        OsString::from("error"),
        OsString::from("-f"),
        OsString::from("lavfi"),
        OsString::from("-i"),
        OsString::from("color=c=black:s=256x144:d=0.05"),
        OsString::from("-frames:v"),
        OsString::from("1"),
    ];
    args.extend(h264_encode_args(encoder));
    args.push(OsString::from("-f"));
    args.push(OsString::from("null"));
    args.push(OsString::from("-"));

    let mut command = Command::new(ffmpeg_program);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    apply_no_window(&mut command);

    let mut child: Child = match command.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return ProbeOutcome::BinaryMissing,
        Err(_) => return ProbeOutcome::Unsupported,
    };

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    ProbeOutcome::Supported
                } else {
                    ProbeOutcome::Unsupported
                };
            }
            Ok(None) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return ProbeOutcome::Unsupported;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn h264_encode_args_covers_nvenc_qsv_amf_and_cpu_fallback() {
        assert_eq!(
            to_strings(h264_encode_args("h264_nvenc")),
            vec![
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p4",
                "-tune",
                "hq",
                "-rc",
                "vbr",
                "-cq",
                "22",
                "-b:v",
                "0",
                "-pix_fmt",
                "yuv420p"
            ]
        );
        assert_eq!(
            to_strings(h264_encode_args("h264_qsv")),
            vec![
                "-c:v",
                "h264_qsv",
                "-preset",
                "veryfast",
                "-global_quality",
                "22",
                "-pix_fmt",
                "yuv420p"
            ]
        );
        assert_eq!(
            to_strings(h264_encode_args("h264_amf")),
            vec![
                "-c:v",
                "h264_amf",
                "-quality",
                "balanced",
                "-pix_fmt",
                "yuv420p"
            ]
        );
        assert_eq!(
            to_strings(h264_encode_args("libx264")),
            vec![
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "21",
                "-threads",
                "0",
                "-pix_fmt",
                "yuv420p"
            ]
        );
        assert_eq!(
            h264_encode_args("unknown_encoder"),
            h264_encode_args("libx264")
        );
    }

    #[test]
    fn probe_gracefully_falls_back_to_libx264_when_ffmpeg_missing() {
        let missing = PathBuf::from(format!(
            "__nonexistent_ffmpeg_probe_{}__",
            uuid::Uuid::new_v4()
        ));
        let info = probe_hardware_encoders(&missing);
        assert_eq!(info.active_encoder, "libx264");
        assert!(!info.hardware_accelerated);
        assert_eq!(info.available_encoders, vec!["libx264".to_owned()]);
        assert_eq!(info.display_name, "CPU x264 多线程软编");

        // Second lookup hits the cache immediately with identical payload.
        let cached = probe_hardware_encoders(&missing);
        assert_eq!(cached, info);
    }

    #[test]
    fn hardware_info_serializes_with_camel_case_contract() {
        let info = VideoHardwareInfo {
            active_encoder: "h264_nvenc".to_owned(),
            display_name: encoder_display_name("h264_nvenc").to_owned(),
            hardware_accelerated: true,
            available_encoders: vec!["h264_nvenc".to_owned(), "libx264".to_owned()],
            probe_ms: 142,
        };
        let value = serde_json::to_value(&info).unwrap();
        assert_eq!(value["activeEncoder"], "h264_nvenc");
        assert_eq!(value["displayName"], "NVIDIA NVENC (GPU 硬件加速)");
        assert_eq!(value["hardwareAccelerated"], true);
        assert_eq!(value["availableEncoders"][0], "h264_nvenc");
        assert_eq!(value["probeMs"], 142);
    }
}
