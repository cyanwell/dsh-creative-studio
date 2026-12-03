use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use studio_api::{HtmlAnimationRenderRequest, HtmlAnimationTemplate};
use uuid::Uuid;

/// Embedded zero-dependency Node 22 + CDP frame renderer script.
pub const RENDER_SCRIPT_SOURCE: &str = include_str!("scripts/render_html_anim.mjs");

const DEFAULT_RENDER_TIMEOUT_MS: u64 = 5 * 60 * 1000;
const PROBE_TIMEOUT_MS: u64 = 5_000;
const STDERR_CAPTURE_LIMIT: usize = 64 * 1024;
const STDERR_TAIL_BYTES: usize = 512;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn apply_no_window(command: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct HtmlAnimConfig {
    pub node_program: Option<PathBuf>,
    pub browser_program: Option<PathBuf>,
    pub ffmpeg_program: Option<PathBuf>,
    pub timeout_ms: u64,
}

impl Default for HtmlAnimConfig {
    fn default() -> Self {
        Self {
            node_program: None,
            browser_program: None,
            ffmpeg_program: None,
            timeout_ms: DEFAULT_RENDER_TIMEOUT_MS,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HtmlAnimCapability {
    pub available: bool,
    pub node_path: Option<String>,
    pub browser_path: Option<String>,
    pub ffmpeg_path: Option<String>,
    pub reason: Option<String>,
    pub observed_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HtmlRenderOutput {
    pub out_path: PathBuf,
    pub format: String,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u64,
    pub frames: u64,
    pub bytes: u64,
}

pub struct HtmlAnimService {
    data_dir: PathBuf,
    config: HtmlAnimConfig,
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl HtmlAnimService {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_config(data_dir, HtmlAnimConfig::default())
    }

    pub fn with_config(data_dir: impl Into<PathBuf>, config: HtmlAnimConfig) -> Self {
        Self {
            data_dir: data_dir.into(),
            config,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn templates(&self) -> Vec<HtmlAnimationTemplate> {
        builtin_templates()
    }

    /// Materializes the embedded `render_html_anim.mjs` into `data_dir/runtime/render_html_anim.mjs`.
    pub fn ensure_runtime_script(&self) -> Result<PathBuf, String> {
        let runtime_dir = self.data_dir.join("runtime");
        fs::create_dir_all(&runtime_dir)
            .map_err(|err| format!("failed to create runtime directory: {err}"))?;
        let target = runtime_dir.join("render_html_anim.mjs");
        if let Ok(existing) = fs::read_to_string(&target) {
            if existing == RENDER_SCRIPT_SOURCE {
                return Ok(target);
            }
        }
        let temp = runtime_dir.join(format!("render_html_anim.{}.tmp", Uuid::new_v4()));
        let write_res = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(RENDER_SCRIPT_SOURCE.as_bytes())?;
            file.sync_all()?;
            drop(file);
            if target.exists() {
                let _ = fs::remove_file(&target);
            }
            fs::rename(&temp, &target)
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&temp);
            if let Ok(existing) = fs::read_to_string(&target) {
                if existing == RENDER_SCRIPT_SOURCE {
                    return Ok(target);
                }
            }
            return Err(format!("failed to materialize render_html_anim.mjs: {err}"));
        }
        Ok(target)
    }

    pub fn capability_status(&self) -> HtmlAnimCapability {
        let observed_at = Utc::now().to_rfc3339();
        let node = self.resolve_node();
        let browser = self.resolve_browser();
        let ffmpeg = self.resolve_ffmpeg();

        let mut missing = Vec::new();
        let node_ok = match &node {
            Some(path) => match check_node_version(path) {
                Ok(()) => true,
                Err(reason) => {
                    missing.push(reason);
                    false
                }
            },
            None => {
                missing.push("Node.js (v22+) not found".to_owned());
                false
            }
        };
        let browser_ok = if browser.is_some() {
            true
        } else {
            missing.push("Chromium/Edge browser not found".to_owned());
            false
        };
        let ffmpeg_ok = match &ffmpeg {
            Some(path) => match check_executable_version(path, "-version") {
                Ok(()) => true,
                Err(reason) => {
                    missing.push(format!("FFmpeg check failed: {reason}"));
                    false
                }
            },
            None => {
                missing.push("FFmpeg not found".to_owned());
                false
            }
        };

        let available = node_ok && browser_ok && ffmpeg_ok;
        HtmlAnimCapability {
            available,
            node_path: node.map(|p| p.to_string_lossy().into_owned()),
            browser_path: browser.map(|p| p.to_string_lossy().into_owned()),
            ffmpeg_path: ffmpeg.map(|p| p.to_string_lossy().into_owned()),
            reason: if available {
                None
            } else {
                Some(missing.join("; "))
            },
            observed_at,
        }
    }

    pub fn render_to_file(
        &self,
        req: &HtmlAnimationRenderRequest,
        out_path: &Path,
        on_progress: impl Fn(u8),
    ) -> Result<HtmlRenderOutput, String> {
        req.validate().map_err(|err| err.message)?;

        let node = self
            .resolve_node()
            .ok_or_else(|| "Node.js (v22+) is required to render HTML animations".to_owned())?;
        let browser = self.resolve_browser().ok_or_else(|| {
            "Microsoft Edge or Chrome executable was not found for HTML animation rendering"
                .to_owned()
        })?;
        let ffmpeg = self
            .resolve_ffmpeg()
            .ok_or_else(|| "FFmpeg executable was not found for HTML animation encoding".to_owned())?;

        let script_path = self.ensure_runtime_script()?;
        let jobs_dir = self.data_dir.join("runtime").join("jobs");
        fs::create_dir_all(&jobs_dir)
            .map_err(|err| format!("failed to create html_anim job directory: {err}"))?;

        let html_file = jobs_dir.join(format!("anim-{}.html", Uuid::new_v4()));
        fs::write(&html_file, req.html.as_bytes())
            .map_err(|err| format!("failed to write temporary HTML source: {err}"))?;
        let _html_guard = TempFileGuard(html_file.clone());

        let width = req.resolved_width();
        let height = req.resolved_height();
        let fps = req.resolved_fps();
        let duration_ms = req.resolved_duration_ms();
        let format = req.resolved_format().to_ascii_lowercase();
        let expected_frames = ((duration_ms as f64 / 1000.0) * fps as f64).ceil() as u64;
        let media_type = match format.as_str() {
            "mp4" => "video/mp4",
            "webm" => "video/webm",
            _ => return Err("format must be 'mp4' or 'webm'".to_owned()),
        };

        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|err| format!("failed to create output parent directory: {err}"))?;
            }
        }
        let part_out = out_path.with_file_name(format!(
            ".{}.{}.part.{}",
            out_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("html-anim"),
            Uuid::new_v4(),
            format
        ));
        let mut part_guard = Some(TempFileGuard(part_out.clone()));

        let mut args: Vec<OsString> = vec![
            script_path.as_os_str().to_owned(),
            OsString::from("--html"),
            html_file.as_os_str().to_owned(),
            OsString::from("--out"),
            part_out.as_os_str().to_owned(),
            OsString::from("--width"),
            OsString::from(width.to_string()),
            OsString::from("--height"),
            OsString::from(height.to_string()),
            OsString::from("--fps"),
            OsString::from(fps.to_string()),
            OsString::from("--duration-ms"),
            OsString::from(duration_ms.to_string()),
            OsString::from("--format"),
            OsString::from(&format),
            OsString::from("--browser"),
            browser.as_os_str().to_owned(),
            OsString::from("--ffmpeg"),
            ffmpeg.as_os_str().to_owned(),
        ];
        if req.transparent {
            args.push(OsString::from("--transparent"));
        }

        let mut command = Command::new(&node);
        apply_no_window(&mut command)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child: Child = command
            .spawn()
            .map_err(|err| format!("failed to launch Node.js renderer ({}): {err}", node.display()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "failed to capture renderer stdout".to_owned())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "failed to capture renderer stderr".to_owned())?;

        let (tx, rx) = mpsc::channel::<String>();
        let stdout_thread = thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr_thread = thread::spawn(move || read_limited_bytes(stderr, STDERR_CAPTURE_LIMIT));

        let timeout_ms = self.config.timeout_ms.clamp(5_000, 30 * 60 * 1000);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut reported_frames: Option<u64> = None;
        let mut reported_ok = false;

        let exit_status = loop {
            while let Ok(line) = rx.try_recv() {
                handle_stdout_line(&line, &on_progress, &mut reported_ok, &mut reported_frames);
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = stdout_thread.join();
                        let stderr_bytes = stderr_thread.join().unwrap_or_default();
                        let tail = stderr_tail(&stderr_bytes);
                        return Err(if tail.is_empty() {
                            format!("HTML animation render timed out after {timeout_ms}ms")
                        } else {
                            format!("HTML animation render timed out after {timeout_ms}ms: {tail}")
                        });
                    }
                    match rx.recv_timeout(Duration::from_millis(80)) {
                        Ok(line) => handle_stdout_line(
                            &line,
                            &on_progress,
                            &mut reported_ok,
                            &mut reported_frames,
                        ),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            thread::sleep(Duration::from_millis(30));
                        }
                    }
                }
                Err(err) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_thread.join();
                    let _ = stderr_thread.join();
                    return Err(format!("failed waiting on HTML animation renderer: {err}"));
                }
            }
        };

        let _ = stdout_thread.join();
        while let Ok(line) = rx.try_recv() {
            handle_stdout_line(&line, &on_progress, &mut reported_ok, &mut reported_frames);
        }
        let stderr_bytes = stderr_thread.join().unwrap_or_default();

        if !exit_status.success() {
            let code = exit_status.code().unwrap_or(-1);
            let tail = stderr_tail(&stderr_bytes);
            return Err(if tail.is_empty() {
                format!("HTML animation renderer exited with code {code}")
            } else {
                format!("HTML animation renderer exited with code {code}: {tail}")
            });
        }

        let meta = fs::metadata(&part_out)
            .map_err(|_| "HTML animation renderer did not produce an output file".to_owned())?;
        if !meta.is_file() || meta.len() == 0 {
            return Err("HTML animation renderer produced an empty file".to_owned());
        }
        let bytes = meta.len();

        if out_path.exists() {
            let _ = fs::remove_file(out_path);
        }
        fs::rename(&part_out, out_path)
            .map_err(|err| format!("failed to finalize rendered video output: {err}"))?;
        // Disarm cleanup guard now that output is moved to its final destination.
        if let Some(guard) = part_guard.take() {
            std::mem::forget(guard);
        }

        if !reported_ok {
            on_progress(100);
        }

        Ok(HtmlRenderOutput {
            out_path: out_path.to_path_buf(),
            format,
            media_type: media_type.to_owned(),
            width,
            height,
            fps,
            duration_ms,
            frames: reported_frames.unwrap_or(expected_frames),
            bytes,
        })
    }

    fn resolve_node(&self) -> Option<PathBuf> {
        if let Some(explicit) = &self.config.node_program {
            return explicit.is_file().then(|| explicit.clone());
        }
        for key in ["STUDIO_NODE", "NODE_BINARY"] {
            if let Some(val) = env::var_os(key) {
                let path = PathBuf::from(val);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        let names: &[&str] = if cfg!(windows) {
            &["node.exe", "node"]
        } else {
            &["node"]
        };
        if let Some(found) = find_in_path(names) {
            return Some(found);
        }
        if cfg!(windows) {
            let fallbacks = [
                PathBuf::from(r"C:\Program Files\nodejs\node.exe"),
                PathBuf::from(r"C:\Program Files (x86)\nodejs\node.exe"),
            ];
            for path in fallbacks {
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        None
    }

    fn resolve_browser(&self) -> Option<PathBuf> {
        if let Some(explicit) = &self.config.browser_program {
            return explicit.is_file().then(|| explicit.clone());
        }
        for key in ["STUDIO_BROWSER", "CHROME_PATH"] {
            if let Some(val) = env::var_os(key) {
                let path = PathBuf::from(val);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        let mut candidates = Vec::new();
        if cfg!(windows) {
            candidates.push(PathBuf::from(
                r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            ));
            candidates.push(PathBuf::from(
                r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            ));
            candidates.push(PathBuf::from(
                r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            ));
            candidates.push(PathBuf::from(
                r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            ));
            if let Some(local) = env::var_os("LOCALAPPDATA") {
                let base = PathBuf::from(local);
                candidates.push(base.join(r"Microsoft\Edge\Application\msedge.exe"));
                candidates.push(base.join(r"Google\Chrome\Application\chrome.exe"));
            }
        } else if cfg!(target_os = "macos") {
            candidates.push(PathBuf::from(
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            ));
            candidates.push(PathBuf::from(
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            ));
            candidates.push(PathBuf::from(
                "/Applications/Chromium.app/Contents/MacOS/Chromium",
            ));
        } else {
            candidates.push(PathBuf::from("/usr/bin/microsoft-edge"));
            candidates.push(PathBuf::from("/usr/bin/google-chrome"));
            candidates.push(PathBuf::from("/usr/bin/chromium"));
            candidates.push(PathBuf::from("/usr/bin/chromium-browser"));
        }
        for path in candidates {
            if path.is_file() {
                return Some(path);
            }
        }
        let names: &[&str] = if cfg!(windows) {
            &["msedge.exe", "chrome.exe", "chromium.exe"]
        } else {
            &["microsoft-edge", "google-chrome", "chromium", "chromium-browser"]
        };
        find_in_path(names)
    }

    fn resolve_ffmpeg(&self) -> Option<PathBuf> {
        if let Some(explicit) = &self.config.ffmpeg_program {
            return explicit.is_file().then(|| explicit.clone());
        }
        for key in ["STUDIO_FFMPEG", "FFMPEG_PATH"] {
            if let Some(val) = env::var_os(key) {
                let path = PathBuf::from(val);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        let names: &[&str] = if cfg!(windows) {
            &["ffmpeg.exe", "ffmpeg"]
        } else {
            &["ffmpeg"]
        };
        find_in_path(names)
    }
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn check_node_version(node_path: &Path) -> Result<(), String> {
    let output = run_probe_command(node_path, "--version")?;
    let text = String::from_utf8_lossy(&output).trim().to_owned();
    let major = text
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| format!("unable to parse Node.js version: {text}"))?;
    if major < 22 {
        return Err(format!("Node.js v22+ is required (found {text})"));
    }
    Ok(())
}

fn check_executable_version(path: &Path, arg: &str) -> Result<(), String> {
    let _ = run_probe_command(path, arg)?;
    Ok(())
}

fn run_probe_command(program: &Path, arg: &str) -> Result<Vec<u8>, String> {
    let mut command = Command::new(program);
    let mut child = apply_no_window(&mut command)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|err| format!("failed to start {}: {err}", program.display()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "probe stdout unavailable".to_owned())?;
    let reader = thread::spawn(move || read_limited_bytes(stdout, 4096));
    let deadline = Instant::now() + Duration::from_millis(PROBE_TIMEOUT_MS);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(format!("{} probe timed out", program.display()));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return Err(format!("{} probe failed: {err}", program.display()));
            }
        }
    };
    let bytes = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "{} exited with code {}",
            program.display(),
            status.code().unwrap_or(-1)
        ));
    }
    Ok(bytes)
}

fn read_limited_bytes<R: Read>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0_u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remaining = limit.saturating_sub(out.len());
                if remaining > 0 {
                    out.extend_from_slice(&buf[..n.min(remaining)]);
                }
            }
        }
    }
    out
}

fn stderr_tail(bytes: &[u8]) -> String {
    let slice = if bytes.len() > STDERR_TAIL_BYTES {
        &bytes[bytes.len() - STDERR_TAIL_BYTES..]
    } else {
        bytes
    };
    String::from_utf8_lossy(slice)
        .trim()
        .replace(['\r', '\n'], " ")
}

fn parse_progress_line(line: &str) -> Option<u8> {
    let val: Value = serde_json::from_str(line.trim()).ok()?;
    let pct = val.get("progress")?.as_u64()?;
    Some(pct.min(100) as u8)
}

fn parse_result_line(line: &str) -> Option<(bool, Option<u64>)> {
    let val: Value = serde_json::from_str(line.trim()).ok()?;
    let ok = val.get("ok")?.as_bool()?;
    let frames = val.get("frames").and_then(Value::as_u64);
    Some((ok, frames))
}

fn handle_stdout_line(
    line: &str,
    on_progress: &impl Fn(u8),
    reported_ok: &mut bool,
    reported_frames: &mut Option<u64>,
) {
    if let Some(pct) = parse_progress_line(line) {
        on_progress(pct);
    } else if let Some((ok, frames)) = parse_result_line(line) {
        *reported_ok = ok;
        if let Some(count) = frames {
            *reported_frames = Some(count);
        }
    }
}

pub fn find_template(id: &str) -> Option<HtmlAnimationTemplate> {
    builtin_templates().into_iter().find(|item| item.id == id)
}

/// 10 套内置高颜值中文可视化动画模板（全部实现确定性 `window.__STUDIO_SEEK__(tMs, frame, total)`，零外网依赖）。
pub fn builtin_templates() -> Vec<HtmlAnimationTemplate> {
    vec![
        HtmlAnimationTemplate {
            id: "moonlight-intro".into(),
            name: "月光星芒片头".into(),
            category: "片头".into(),
            description: "深邃星空粒子、旋转银紫星环与发光中文标题渐显，月影清辉美学风格。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4000,
            html: TEMPLATE_MOONLIGHT_INTRO.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "cyber-glitch-title".into(),
            name: "赛博故障标题".into(),
            category: "标题".into(),
            description: "RGB 色差脉冲、CRT 扫描线与机械打字机故障解码片头。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 3500,
            html: TEMPLATE_CYBER_GLITCH_TITLE.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "glass-product-card".into(),
            name: "液态玻璃展示卡".into(),
            category: "展示".into(),
            description: "倾斜 3D 磨砂玻璃卡片、锥形边缘流光与核心参数交错弹入。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4000,
            html: TEMPLATE_GLASS_PRODUCT_CARD.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "kinetic-lyrics".into(),
            name: "动感文字排版".into(),
            category: "字幕".into(),
            description: "大字逐句弹性推镜切换，搭配深空氛围光斑与节拍律动条。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4500,
            html: TEMPLATE_KINETIC_LYRICS.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "data-stream-chart".into(),
            name: "星轨数据仪表盘".into(),
            category: "数据".into(),
            description: "动态生长柱状折线复合图表与实时滚动数字计数指标面板。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4000,
            html: TEMPLATE_DATA_STREAM_CHART.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "starlight-transition".into(),
            name: "蝶翼星光转场".into(),
            category: "转场".into(),
            description: "发光粒子涟漪与双翼星弧扫过画面的过渡转场，原生支持透明通道。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 2000,
            html: TEMPLATE_STARLIGHT_TRANSITION.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "butterfly-lower-third".into(),
            name: "月蝶名牌叠层".into(),
            category: "叠层".into(),
            description: "左下角月光液态玻璃人物/章节名牌，磨砂光带展开伴发光银蓝折纸蝶振翅停落，双行中文标题渐显，原生支持透明背景 WebM 叠层。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 3500,
            html: TEMPLATE_BUTTERFLY_LOWER_THIRD.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "moonlight-credits".into(),
            name: "星轨月相片尾".into(),
            category: "片尾".into(),
            description: "深空星轨电影片尾滚动演职员表，顶部月相盈亏渐显与细腻星尘缓慢上升，居中柔光中英双语致谢清单匀速上滚。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 5000,
            html: TEMPLATE_MOONLIGHT_CREDITS.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "neon-audio-spectrum".into(),
            name: "星蓝频谱律动".into(),
            category: "音乐".into(),
            description: "星蓝紫光环形频谱与底部对称 48 柱音频律动可视化，按时间确定性多谐波合成节奏脉冲，配发光轨道与曲目标题卡。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 4000,
            html: TEMPLATE_NEON_AUDIO_SPECTRUM.to_owned(),
        },
        HtmlAnimationTemplate {
            id: "split-chapter-card".into(),
            name: "斜切分屏章节卡".into(),
            category: "分镜".into(),
            description: "电影杂志风斜切几何分屏章节卡，对角月银高光刀锋划开双色画幅，配章节编号、弹性中文大标题与胶片时间码微动。".into(),
            width: 1280,
            height: 720,
            fps: 30,
            duration_ms: 3000,
            html: TEMPLATE_SPLIT_CHAPTER_CARD.to_owned(),
        },
    ]
}

const TEMPLATE_MOONLIGHT_INTRO: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>月光星芒片头</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #050816;
    font-family: 'Microsoft YaHei', 'PingFang SC', 'Segoe UI', system-ui, sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="stage"></canvas>
<script>
(() => {
  const canvas = document.getElementById('stage');
  const ctx = canvas.getContext('2d');
  const DURATION = 4000;

  function hash(n) {
    const x = Math.sin(n * 127.1 + 311.7) * 43758.5453123;
    return x - Math.floor(x);
  }
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutExpo = (t) => (t >= 1 ? 1 : 1 - Math.pow(2, -10 * t));
  const easeInOutCubic = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

  const stars = Array.from({ length: 220 }, (_, i) => ({
    x: hash(i * 3 + 1),
    y: hash(i * 3 + 2),
    r: 0.7 + hash(i * 3 + 3) * 2.1,
    twinkle: hash(i * 7 + 5) * Math.PI * 2,
    speed: 1.5 + hash(i * 11 + 2) * 3.5,
    hue: hash(i * 13 + 4) > 0.65 ? '#C4B5FD' : '#E0F2FE',
    sparkle: hash(i * 17 + 9) > 0.88,
  }));

  function drawStarburst(x, y, radius, alpha, color) {
    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.4;
    ctx.beginPath();
    ctx.moveTo(x - radius, y);
    ctx.lineTo(x + radius, y);
    ctx.moveTo(x, y - radius);
    ctx.lineTo(x, y + radius);
    ctx.stroke();
    const g = ctx.createRadialGradient(x, y, 0, x, y, radius * 0.85);
    g.addColorStop(0, '#FFFFFF');
    g.addColorStop(0.35, color);
    g.addColorStop(1, 'rgba(196,181,253,0)');
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.arc(x, y, radius * 0.85, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const sec = tMs / 1000;
    const p = clamp01(tMs / DURATION);
    const cx = W * 0.5;
    const cy = H * 0.48;
    const scale = Math.min(W / 1280, H / 720);

    // 1. 深邃夜空渐变底色
    const bg = ctx.createRadialGradient(cx, cy * 0.85, 20 * scale, cx, cy, Math.max(W, H) * 0.78);
    bg.addColorStop(0, '#1B1945');
    bg.addColorStop(0.42, '#0B1029');
    bg.addColorStop(1, '#040612');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, W, H);

    // 2. 月晕氛围光雾
    const aura = ctx.createRadialGradient(cx, cy, 10 * scale, cx, cy, 380 * scale);
    const auraPulse = 0.28 + 0.08 * Math.sin(sec * 2.4);
    aura.addColorStop(0, `rgba(167, 139, 250, ${auraPulse})`);
    aura.addColorStop(0.45, 'rgba(99, 102, 241, 0.12)');
    aura.addColorStop(1, 'rgba(15, 23, 42, 0)');
    ctx.fillStyle = aura;
    ctx.fillRect(0, 0, W, H);

    // 3. 确定性星空粒子
    for (const s of stars) {
      const sx = ((s.x + sec * 0.008 * (s.r * 0.4)) % 1) * W;
      const sy = s.y * H;
      const alpha = 0.25 + 0.75 * (0.5 + 0.5 * Math.sin(sec * s.speed + s.twinkle));
      if (s.sparkle) {
        drawStarburst(sx, sy, (7 + 4 * Math.sin(sec * 3 + s.twinkle)) * scale, alpha * 0.9, s.hue);
      } else {
        ctx.fillStyle = s.hue;
        ctx.globalAlpha = alpha * 0.85;
        ctx.beginPath();
        ctx.arc(sx, sy, s.r * scale, 0, Math.PI * 2);
        ctx.fill();
      }
    }
    ctx.globalAlpha = 1;

    // 4. 三层旋转银紫星环
    const ringIntro = easeOutExpo(clamp01(tMs / 1500));
    const rings = [
      { rx: 240, ry: 88, rot: -0.28 + sec * 0.22, color: 'rgba(196,181,253,0.48)', width: 1.8, dotSpeed: 1.3 },
      { rx: 310, ry: 112, rot: 0.34 - sec * 0.16, color: 'rgba(125,211,252,0.36)', width: 1.4, dotSpeed: -0.95 },
      { rx: 185, ry: 185, rot: sec * 0.12, color: 'rgba(224,231,255,0.22)', width: 1.1, dotSpeed: 1.75 },
    ];
    for (const ring of rings) {
      ctx.save();
      ctx.translate(cx, cy);
      ctx.rotate(ring.rot);
      ctx.scale(ringIntro, ringIntro);
      ctx.strokeStyle = ring.color;
      ctx.lineWidth = ring.width * scale;
      ctx.beginPath();
      ctx.ellipse(0, 0, ring.rx * scale, ring.ry * scale, 0, 0, Math.PI * 2);
      ctx.stroke();

      // 轨道彗星亮点
      const angle = sec * ring.dotSpeed;
      const px = Math.cos(angle) * ring.rx * scale;
      const py = Math.sin(angle) * ring.ry * scale;
      drawStarburst(px, py, 14 * scale, 0.95 * ringIntro, '#E0E7FF');
      ctx.restore();
    }

    // 5. 顶部长明新月徽标
    const moonIntro = easeOutExpo(clamp01((tMs - 250) / 1100));
    if (moonIntro > 0.01) {
      const mx = cx;
      const my = cy - 128 * scale + (1 - moonIntro) * 18 * scale;
      ctx.save();
      ctx.globalAlpha = moonIntro;
      ctx.shadowColor = 'rgba(196, 181, 253, 0.9)';
      ctx.shadowBlur = 22 * scale;
      ctx.fillStyle = '#EEF2FF';
      ctx.beginPath();
      ctx.arc(mx, my, 22 * scale, 0, Math.PI * 2);
      ctx.fill();
      ctx.globalCompositeOperation = 'destination-out';
      ctx.beginPath();
      ctx.arc(mx + 9 * scale, my - 6 * scale, 19 * scale, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
      // 补回背景遮罩像素防止透明洞
      ctx.save();
      ctx.globalAlpha = moonIntro;
      ctx.fillStyle = '#121536';
      ctx.beginPath();
      ctx.arc(mx + 9 * scale, my - 6 * scale, 18.5 * scale, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
      drawStarburst(mx + 22 * scale, my - 10 * scale, 12 * scale, moonIntro, '#C4B5FD');
    }

    // 6. 发光主标题与副标题
    const titleP = easeOutExpo(clamp01((tMs - 550) / 1200));
    const subP = easeInOutCubic(clamp01((tMs - 1100) / 1000));
    const fadeOut = 1 - clamp01((tMs - 3400) / 600);

    ctx.save();
    ctx.globalAlpha = titleP * fadeOut;
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    const titleY = cy - 10 * scale + (1 - titleP) * 26 * scale;
    ctx.font = `700 ${Math.round(68 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.shadowColor = 'rgba(167, 139, 250, 0.85)';
    ctx.shadowBlur = 28 * scale;
    const textGrad = ctx.createLinearGradient(cx - 260 * scale, titleY, cx + 260 * scale, titleY);
    textGrad.addColorStop(0, '#E0F2FE');
    textGrad.addColorStop(0.5, '#FFFFFF');
    textGrad.addColorStop(1, '#DDD6FE');
    ctx.fillStyle = textGrad;
    ctx.fillText('月影清辉 · 创意工坊', cx, titleY);
    ctx.restore();

    // 7. 银紫星光分割线
    const lineW = 360 * scale * subP;
    if (lineW > 2) {
      ctx.save();
      ctx.globalAlpha = subP * fadeOut;
      const lg = ctx.createLinearGradient(cx - lineW, cy + 48 * scale, cx + lineW, cy + 48 * scale);
      lg.addColorStop(0, 'rgba(196,181,253,0)');
      lg.addColorStop(0.5, 'rgba(224,231,255,0.95)');
      lg.addColorStop(1, 'rgba(125,211,252,0)');
      ctx.strokeStyle = lg;
      ctx.lineWidth = 2 * scale;
      ctx.beginPath();
      ctx.moveTo(cx - lineW, cy + 48 * scale);
      ctx.lineTo(cx + lineW, cy + 48 * scale);
      ctx.stroke();
      drawStarburst(cx, cy + 48 * scale, 11 * scale, subP * fadeOut, '#FFFFFF');
      ctx.restore();
    }

    // 8. 英文/中文副标题
    ctx.save();
    ctx.globalAlpha = subP * fadeOut * 0.88;
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `500 ${Math.round(22 * scale)}px "Microsoft YaHei", "Segoe UI", sans-serif`;
    ctx.fillStyle = '#C7D2FE';
    ctx.fillText('MOONLIGHT STUDIO  ·  星芒影像引擎', cx, cy + 92 * scale + (1 - subP) * 12 * scale);
    ctx.restore();

    // 9. 细微电影暗角
    const vig = ctx.createRadialGradient(cx, cy, Math.min(W, H) * 0.35, cx, cy, Math.max(W, H) * 0.72);
    vig.addColorStop(0, 'rgba(0,0,0,0)');
    vig.addColorStop(1, `rgba(2,4,12,${0.55 - 0.1 * p})`);
    ctx.fillStyle = vig;
    ctx.fillRect(0, 0, W, H);
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs) => {
    driven = true;
    render(tMs);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_CYBER_GLITCH_TITLE: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>赛博故障标题</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #05050B;
    font-family: "Microsoft YaHei", "PingFang SC", "Consolas", sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="c"></canvas>
<script>
(() => {
  const canvas = document.getElementById('c');
  const ctx = canvas.getContext('2d');
  const DURATION = 3500;
  const TITLE = '赛博纪元 // 2077';
  const SUB = 'NEURAL FX ENGINE · SIGNAL LOCKED';
  const GLYPHS = '01#@$%&*+=<>/?[]{}▓▒░';

  function hash(n) {
    const x = Math.sin(n * 91.7 + 17.3) * 43758.5453;
    return x - Math.floor(x);
  }
  const clamp01 = (v) => Math.max(0, Math.min(1, v));

  function decodeText(target, progress, seed) {
    let out = '';
    for (let i = 0; i < target.length; i += 1) {
      const threshold = i / target.length;
      if (progress >= threshold + 0.12) {
        out += target[i];
      } else if (progress >= threshold - 0.18) {
        const idx = Math.floor(hash(seed * 31 + i * 7) * GLYPHS.length);
        out += GLYPHS[idx];
      } else {
        out += ' ';
      }
    }
    return out;
  }

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const sec = tMs / 1000;
    const scale = Math.min(W / 1280, H / 720);
    const frameIdx = Math.floor(tMs / 33);

    // 深黑赛博背景
    const bg = ctx.createLinearGradient(0, 0, 0, H);
    bg.addColorStop(0, '#070614');
    bg.addColorStop(0.55, '#0D0824');
    bg.addColorStop(1, '#18082A');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, W, H);

    // 透视霓虹网格地平线
    const horizon = H * 0.66;
    ctx.save();
    ctx.strokeStyle = 'rgba(0, 245, 255, 0.22)';
    ctx.lineWidth = 1.2 * scale;
    for (let i = -10; i <= 10; i += 1) {
      ctx.beginPath();
      ctx.moveTo(W * 0.5 + i * 38 * scale, horizon);
      ctx.lineTo(W * 0.5 + i * 195 * scale, H);
      ctx.stroke();
    }
    for (let r = 0; r < 10; r += 1) {
      const z = ((r + (sec * 1.6) % 1) / 10);
      const y = horizon + Math.pow(z, 1.8) * (H - horizon);
      ctx.strokeStyle = `rgba(255, 42, 133, ${0.12 + z * 0.35})`;
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(W, y);
      ctx.stroke();
    }
    ctx.restore();

    // 脉冲故障强度
    const glitchWindow =
      (tMs > 420 && tMs < 640) ||
      (tMs > 1320 && tMs < 1520) ||
      (tMs > 2350 && tMs < 2520);
    const rgbShift = glitchWindow ? (10 + hash(frameIdx * 5) * 14) * scale : 3.2 * scale;

    const decodeP = clamp01(tMs / 1500);
    const displayTitle = decodeText(TITLE, decodeP, frameIdx);
    const cx = W * 0.5;
    const cy = H * 0.44;
    const fontSize = Math.round(78 * scale);

    ctx.save();
    ctx.font = `900 ${fontSize}px "Microsoft YaHei", "Consolas", sans-serif`;
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';

    // 青色通道偏移
    ctx.fillStyle = 'rgba(0, 245, 255, 0.85)';
    ctx.fillText(displayTitle, cx - rgbShift, cy - (glitchWindow ? 2 * scale : 0));

    // 洋红通道偏移
    ctx.fillStyle = 'rgba(255, 42, 133, 0.85)';
    ctx.fillText(displayTitle, cx + rgbShift, cy + (glitchWindow ? 2 * scale : 0));

    // 主体纯白发光字
    ctx.shadowColor = '#00F5FF';
    ctx.shadowBlur = 18 * scale;
    ctx.fillStyle = '#F8FAFC';
    ctx.fillText(displayTitle, cx, cy);
    ctx.restore();

    // 水平切片故障带
    if (glitchWindow) {
      for (let k = 0; k < 6; k += 1) {
        const sy = H * (0.24 + hash(frameIdx * 13 + k) * 0.42);
        const sh = (6 + hash(frameIdx * 19 + k) * 18) * scale;
        const offset = (hash(frameIdx * 23 + k) - 0.5) * 54 * scale;
        ctx.fillStyle = k % 2 === 0 ? 'rgba(0,245,255,0.28)' : 'rgba(255,42,133,0.26)';
        ctx.fillRect(cx - 380 * scale + offset, sy, 760 * scale, sh);
      }
    }

    // 副标题与进度扫描条
    const subP = clamp01((tMs - 900) / 1000);
    ctx.save();
    ctx.globalAlpha = subP;
    ctx.font = `600 ${Math.round(22 * scale)}px "Consolas", "Microsoft YaHei", monospace`;
    ctx.textAlign = 'center';
    ctx.fillStyle = '#67E8F9';
    ctx.fillText(decodeText(SUB, subP, frameIdx + 17), cx, cy + 78 * scale);

    const barW = 540 * scale;
    ctx.strokeStyle = 'rgba(0, 245, 255, 0.45)';
    ctx.lineWidth = 1.5 * scale;
    ctx.strokeRect(cx - barW / 2, cy + 114 * scale, barW, 8 * scale);
    ctx.fillStyle = '#FF2A85';
    ctx.fillRect(cx - barW / 2 + 2, cy + 116 * scale, (barW - 4) * clamp01(tMs / DURATION), 4 * scale);
    ctx.restore();

    // 四角 HUD 边框与时间码
    const pad = 42 * scale;
    const arm = 32 * scale;
    ctx.strokeStyle = 'rgba(0, 245, 255, 0.65)';
    ctx.lineWidth = 2 * scale;
    const corners = [
      [pad, pad, 1, 1],
      [W - pad, pad, -1, 1],
      [pad, H - pad, 1, -1],
      [W - pad, H - pad, -1, -1],
    ];
    for (const [x, y, dx, dy] of corners) {
      ctx.beginPath();
      ctx.moveTo(x + dx * arm, y);
      ctx.lineTo(x, y);
      ctx.lineTo(x, y + dy * arm);
      ctx.stroke();
    }

    ctx.font = `600 ${Math.round(16 * scale)}px "Consolas", monospace`;
    ctx.fillStyle = 'rgba(148, 163, 184, 0.85)';
    ctx.textAlign = 'left';
    ctx.fillText(`REC // TC 00:00:${String(Math.floor(sec)).padStart(2, '0')}:${String(Math.floor((tMs % 1000) / 33)).padStart(2, '0')}`, pad + 12 * scale, pad + 24 * scale);
    ctx.textAlign = 'right';
    ctx.fillStyle = '#FF2A85';
    ctx.fillText('CH-01 [LOCKED]', W - pad - 12 * scale, pad + 24 * scale);

    // CRT 细扫描线
    ctx.fillStyle = 'rgba(0, 0, 0, 0.22)';
    for (let y = 0; y < H; y += 4) {
      ctx.fillRect(0, y, W, 1.5);
    }
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs) => {
    driven = true;
    render(tMs);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_GLASS_PRODUCT_CARD: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>液态玻璃展示卡</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #080B1A;
    font-family: 'Microsoft YaHei', 'PingFang SC', 'Segoe UI', sans-serif;
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .scene {
    position: relative;
    width: 100vw;
    height: 100vh;
    overflow: hidden;
    display: flex;
    align-items: center;
    justify-content: center;
    perspective: 1200px;
    background: radial-gradient(circle at 25% 20%, #191B4A 0%, #090C1E 55%, #050712 100%);
  }
  .orb {
    position: absolute;
    border-radius: 50%;
    filter: blur(65px);
    opacity: 0.72;
  }
  .orb-1 { width: 420px; height: 420px; background: radial-gradient(circle, #818CF8, #4F46E5 60%, transparent); }
  .orb-2 { width: 380px; height: 380px; background: radial-gradient(circle, #38BDF8, #0284C7 60%, transparent); }
  .orb-3 { width: 320px; height: 320px; background: radial-gradient(circle, #F472B6, #9333EA 60%, transparent); }
  .card-shell {
    position: relative;
    width: 780px;
    max-width: 82vw;
    padding: 2.5px;
    border-radius: 30px;
    transform-style: preserve-3d;
    box-shadow: 0 36px 90px rgba(3, 6, 20, 0.72);
  }
  .card {
    position: relative;
    border-radius: 28px;
    padding: 46px 52px;
    background: linear-gradient(135deg, rgba(255,255,255,0.16), rgba(255,255,255,0.05));
    backdrop-filter: blur(26px);
    color: #F8FAFC;
    overflow: hidden;
  }
  .sheen {
    position: absolute;
    inset: -40% -20%;
    background: linear-gradient(115deg, transparent 42%, rgba(255,255,255,0.18) 50%, transparent 58%);
    pointer-events: none;
  }
  .badge {
    display: inline-block;
    padding: 7px 18px;
    border-radius: 999px;
    font-size: 15px;
    font-weight: 600;
    letter-spacing: 2px;
    color: #E0E7FF;
    background: rgba(129, 140, 248, 0.24);
    border: 1px solid rgba(196, 181, 253, 0.45);
    margin-bottom: 20px;
  }
  .title {
    font-size: 48px;
    font-weight: 800;
    line-height: 1.2;
    letter-spacing: 1px;
    margin-bottom: 14px;
    background: linear-gradient(90deg, #FFFFFF, #E0F2FE, #DDD6FE);
    -webkit-background-clip: text;
    color: transparent;
  }
  .desc {
    font-size: 20px;
    color: rgba(226, 232, 240, 0.82);
    margin-bottom: 34px;
    line-height: 1.55;
  }
  .metrics {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 18px;
  }
  .metric {
    padding: 20px 22px;
    border-radius: 18px;
    background: rgba(15, 23, 42, 0.44);
    border: 1px solid rgba(255, 255, 255, 0.14);
  }
  .metric-val {
    font-size: 30px;
    font-weight: 800;
    color: #FFFFFF;
    margin-bottom: 6px;
  }
  .metric-lbl {
    font-size: 14px;
    color: #CBD5E1;
    letter-spacing: 0.5px;
  }
</style>
</head>
<body>
<div class="scene">
  <div class="orb orb-1" id="orb1"></div>
  <div class="orb orb-2" id="orb2"></div>
  <div class="orb orb-3" id="orb3"></div>
  <div class="card-shell" id="shell">
    <div class="card">
      <div class="sheen" id="sheen"></div>
      <div class="badge" id="badge">旗舰视觉引擎 · STUDIO NATIVE</div>
      <div class="title" id="title">液态玻璃视觉工坊</div>
      <div class="desc" id="desc">工业级多轨非线性剪辑 · 代码动画逐帧渲染 · 实时画幅特效管线</div>
      <div class="metrics">
        <div class="metric" id="m0">
          <div class="metric-val">4K HDR</div>
          <div class="metric-lbl">无损画幅自适应</div>
        </div>
        <div class="metric" id="m1">
          <div class="metric-val">60 FPS</div>
          <div class="metric-lbl">确定性逐帧导出</div>
        </div>
        <div class="metric" id="m2">
          <div class="metric-val">多轨混音</div>
          <div class="metric-lbl">转场 · 花字 · BGM</div>
        </div>
      </div>
    </div>
  </div>
</div>
<script>
(() => {
  const DURATION = 4000;
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutExpo = (t) => (t >= 1 ? 1 : 1 - Math.pow(2, -10 * t));
  const easeOutBack = (t) => {
    const c1 = 1.70158;
    const c3 = c1 + 1;
    return 1 + c3 * Math.pow(t - 1, 3) + c1 * Math.pow(t - 1, 2);
  };

  const orb1 = document.getElementById('orb1');
  const orb2 = document.getElementById('orb2');
  const orb3 = document.getElementById('orb3');
  const shell = document.getElementById('shell');
  const sheen = document.getElementById('sheen');
  const metrics = [
    document.getElementById('m0'),
    document.getElementById('m1'),
    document.getElementById('m2'),
  ];

  function render(tMs) {
    const sec = tMs / 1000;
    const intro = easeOutExpo(clamp01(tMs / 1100));

    orb1.style.transform = `translate(${-260 + Math.sin(sec * 1.1) * 55}px, ${-140 + Math.cos(sec * 0.9) * 38}px)`;
    orb2.style.transform = `translate(${290 + Math.cos(sec * 0.85) * 60}px, ${130 + Math.sin(sec * 1.0) * 42}px)`;
    orb3.style.transform = `translate(${-40 + Math.sin(sec * 1.3) * 90}px, ${190 + Math.cos(sec * 1.2) * 35}px)`;

    const angle = (sec * 95) % 360;
    shell.style.background = `conic-gradient(from ${angle}deg, rgba(196,181,253,0.95), rgba(56,189,248,0.85), rgba(244,114,182,0.85), rgba(255,255,255,0.2), rgba(196,181,253,0.95))`;

    const rotY = Math.sin(sec * 1.25) * 9 - (1 - intro) * 20;
    const rotX = Math.cos(sec * 1.0) * 5 + (1 - intro) * 14;
    const sc = 0.86 + 0.14 * intro;
    shell.style.opacity = String(intro);
    shell.style.transform = `scale(${sc.toFixed(4)}) rotateY(${rotY.toFixed(2)}deg) rotateX(${rotX.toFixed(2)}deg)`;

    const sheenPos = -45 + ((tMs / DURATION) * 140);
    sheen.style.transform = `translateX(${sheenPos.toFixed(1)}%)`;

    metrics.forEach((el, idx) => {
      const mp = clamp01((tMs - (750 + idx * 240)) / 700);
      const bounce = mp > 0 ? easeOutBack(mp) : 0;
      el.style.opacity = String(clamp01(mp * 1.5));
      el.style.transform = `translateY(${((1 - bounce) * 28).toFixed(2)}px) scale(${(0.9 + 0.1 * bounce).toFixed(4)})`;
    });
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs) => {
    driven = true;
    render(tMs);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_KINETIC_LYRICS: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>动感文字排版</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #0A0818;
    font-family: 'Microsoft YaHei', 'PingFang SC', sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="stage"></canvas>
<script>
(() => {
  const canvas = document.getElementById('stage');
  const ctx = canvas.getContext('2d');
  const DURATION = 4500;
  const PHRASES = [
    { main: '星河入墨', sub: 'STARLIGHT INTO INK', accent: '#A78BFA', start: 0, end: 1125 },
    { main: '光影成诗', sub: 'LIGHT BECOMES VERSE', accent: '#38BDF8', start: 1125, end: 2250 },
    { main: '每一帧画面', sub: 'EVERY SINGLE FRAME', accent: '#F472B6', start: 2250, end: 3375 },
    { main: '皆是心意', sub: 'CRAFTED WITH SOUL', accent: '#FBBF24', start: 3375, end: 4500 },
  ];

  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutBack = (t) => {
    const c1 = 1.65;
    const c3 = c1 + 1;
    return 1 + c3 * Math.pow(t - 1, 3) + c1 * Math.pow(t - 1, 2);
  };
  const easeInCubic = (t) => t * t * t;

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const sec = tMs / 1000;
    const scale = Math.min(W / 1280, H / 720);
    const active = PHRASES.find((p) => tMs >= p.start && tMs < p.end) || PHRASES[PHRASES.length - 1];
    const localMs = tMs - active.start;
    const segDur = active.end - active.start;
    const segP = clamp01(localMs / segDur);

    // 氛围光斑背景
    ctx.fillStyle = '#090716';
    ctx.fillRect(0, 0, W, H);

    const spots = [
      { x: W * (0.28 + 0.08 * Math.sin(sec * 1.4)), y: H * (0.32 + 0.06 * Math.cos(sec * 1.1)), r: 340 * scale, color: active.accent },
      { x: W * (0.74 + 0.07 * Math.cos(sec * 1.2)), y: H * (0.68 + 0.05 * Math.sin(sec * 1.5)), r: 300 * scale, color: '#6366F1' },
    ];
    for (const sp of spots) {
      const g = ctx.createRadialGradient(sp.x, sp.y, 10, sp.x, sp.y, sp.r);
      g.addColorStop(0, `${sp.color}44`);
      g.addColorStop(1, 'rgba(9,7,22,0)');
      ctx.fillStyle = g;
      ctx.fillRect(0, 0, W, H);
    }

    // 推镜缓动：入场弹性放大 + 中段缓缓推进 + 离场急速上推淡出
    const inP = clamp01(localMs / 320);
    const outP = clamp01((localMs - (segDur - 220)) / 220);
    const bounce = easeOutBack(inP);
    const pushZoom = 0.88 + 0.14 * bounce + segP * 0.09 + easeInCubic(outP) * 0.25;
    const alpha = clamp01(inP * 1.8) * (1 - easeInCubic(outP));
    const offsetY = (1 - bounce) * 44 * scale - easeInCubic(outP) * 52 * scale;

    ctx.save();
    ctx.translate(W * 0.5, H * 0.48 + offsetY);
    ctx.scale(pushZoom, pushZoom);
    ctx.globalAlpha = alpha;
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';

    // 顶部细标
    ctx.font = `700 ${Math.round(20 * scale)}px "Segoe UI", "Microsoft YaHei", sans-serif`;
    ctx.fillStyle = active.accent;
    ctx.fillText(active.sub, 0, -82 * scale);

    // 主大字
    ctx.font = `900 ${Math.round(112 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.shadowColor = active.accent;
    ctx.shadowBlur = 32 * scale;
    ctx.fillStyle = '#FFFFFF';
    ctx.fillText(active.main, 0, 12 * scale);
    ctx.restore();

    // 底部节拍光柱与总进度
    const barCount = 28;
    const totalW = 560 * scale;
    const startX = (W - totalW) * 0.5;
    const baseY = H * 0.84;
    for (let i = 0; i < barCount; i += 1) {
      const wave = 0.35 + 0.65 * Math.abs(Math.sin(sec * 6.5 + i * 0.48));
      const bh = (10 + wave * 28) * scale;
      ctx.fillStyle = i / barCount <= tMs / DURATION ? active.accent : 'rgba(255,255,255,0.18)';
      ctx.fillRect(startX + i * (totalW / barCount), baseY - bh * 0.5, 10 * scale, bh);
    }
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs) => {
    driven = true;
    render(tMs);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_DATA_STREAM_CHART: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>星轨数据仪表盘</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #060916;
    font-family: "Microsoft YaHei", "PingFang SC", "Segoe UI", sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="dash"></canvas>
<script>
(() => {
  const canvas = document.getElementById('dash');
  const ctx = canvas.getContext('2d');
  const DURATION = 4000;
  const LABELS = ['M1', 'M2', 'M3', 'M4', 'M5', 'M6', 'M7', 'M8'];
  const VALUES = [38, 52, 47, 68, 76, 84, 91, 98];

  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutExpo = (t) => (t >= 1 ? 1 : 1 - Math.pow(2, -10 * t));

  function roundRect(x, y, w, h, r) {
    ctx.beginPath();
    ctx.roundRect(x, y, w, h, r);
  }

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const scale = Math.min(W / 1280, H / 720);
    const padX = 86 * scale;
    const padY = 58 * scale;

    // 背景与微弱点阵
    const bg = ctx.createLinearGradient(0, 0, W, H);
    bg.addColorStop(0, '#070B1A');
    bg.addColorStop(1, '#0E122B');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, W, H);

    ctx.fillStyle = 'rgba(148, 163, 184, 0.12)';
    const step = 36 * scale;
    for (let x = step; x < W; x += step) {
      for (let y = step; y < H; y += step) {
        ctx.fillRect(x, y, 2, 2);
      }
    }

    // 顶栏标题
    const headerP = easeOutExpo(clamp01(tMs / 700));
    ctx.save();
    ctx.globalAlpha = headerP;
    ctx.font = `700 ${Math.round(32 * scale)}px "Microsoft YaHei", sans-serif`;
    ctx.fillStyle = '#F8FAFC';
    ctx.textAlign = 'left';
    ctx.fillText('星轨创意产能仪表盘', padX, padY + 12 * scale);
    ctx.font = `500 ${Math.round(16 * scale)}px "Segoe UI", "Microsoft YaHei", sans-serif`;
    ctx.fillStyle = '#94A3B8';
    ctx.fillText('ORBITAL TELEMETRY · 实时合成与渲染性能追踪', padX, padY + 42 * scale);
    ctx.restore();

    // 3 张实时滚动计数 KPI 卡
    const kpiP = easeOutExpo(clamp01((tMs - 200) / 1800));
    const cards = [
      { label: '合成效率指数', value: Math.round(12840 * kpiP).toLocaleString('en-US'), accent: '#818CF8' },
      { label: '导出帧率稳定度', value: `${(99.8 * kpiP).toFixed(1)}%`, accent: '#38BDF8' },
      { label: '峰值输出吞吐', value: `${(60.0 * kpiP).toFixed(1)} FPS`, accent: '#34D399' },
    ];
    const cardGap = 22 * scale;
    const cardW = (W - padX * 2 - cardGap * 2) / 3;
    const cardY = padY + 72 * scale;
    const cardH = 108 * scale;

    cards.forEach((c, idx) => {
      const x = padX + idx * (cardW + cardGap);
      ctx.save();
      ctx.fillStyle = 'rgba(15, 23, 42, 0.72)';
      ctx.strokeStyle = 'rgba(148, 163, 184, 0.22)';
      ctx.lineWidth = 1.2 * scale;
      roundRect(x, cardY, cardW, cardH, 18 * scale);
      ctx.fill();
      ctx.stroke();

      ctx.fillStyle = c.accent;
      ctx.fillRect(x + 22 * scale, cardY + 22 * scale, 5 * scale, 64 * scale);

      ctx.font = `500 ${Math.round(16 * scale)}px "Microsoft YaHei", sans-serif`;
      ctx.fillStyle = '#94A3B8';
      ctx.fillText(c.label, x + 42 * scale, cardY + 42 * scale);

      ctx.font = `800 ${Math.round(36 * scale)}px "Segoe UI", "Microsoft YaHei", sans-serif`;
      ctx.fillStyle = '#FFFFFF';
      ctx.fillText(c.value, x + 42 * scale, cardY + 84 * scale);
      ctx.restore();
    });

    // 主图表容器
    const chartX = padX;
    const chartY = cardY + cardH + 30 * scale;
    const chartW = W - padX * 2;
    const chartH = H - chartY - 64 * scale;

    ctx.save();
    ctx.fillStyle = 'rgba(15, 23, 42, 0.65)';
    ctx.strokeStyle = 'rgba(148, 163, 184, 0.20)';
    ctx.lineWidth = 1.2 * scale;
    roundRect(chartX, chartY, chartW, chartH, 22 * scale);
    ctx.fill();
    ctx.stroke();

    // 水平参考网格线
    const innerPadX = 64 * scale;
    const innerTop = chartY + 46 * scale;
    const innerBottom = chartY + chartH - 54 * scale;
    const plotH = innerBottom - innerTop;
    const plotW = chartW - innerPadX * 2;

    for (let g = 0; g <= 4; g += 1) {
      const gy = innerBottom - (plotH * g) / 4;
      ctx.strokeStyle = 'rgba(148, 163, 184, 0.14)';
      ctx.beginPath();
      ctx.moveTo(chartX + innerPadX, gy);
      ctx.lineTo(chartX + chartW - innerPadX, gy);
      ctx.stroke();
      ctx.font = `500 ${Math.round(13 * scale)}px "Segoe UI", sans-serif`;
      ctx.fillStyle = '#64748B';
      ctx.textAlign = 'right';
      ctx.fillText(String(g * 25), chartX + innerPadX - 14 * scale, gy + 4 * scale);
    }

    // 柱状图动态生长
    const colW = plotW / VALUES.length;
    const barW = colW * 0.44;
    const linePts = [];

    VALUES.forEach((val, i) => {
      const delay = 350 + i * 160;
      const bp = easeOutExpo(clamp01((tMs - delay) / 950));
      const h = (val / 100) * plotH * bp;
      const bx = chartX + innerPadX + i * colW + (colW - barW) * 0.5;
      const by = innerBottom - h;
      linePts.push({ x: bx + barW * 0.5, y: by, bp, val });

      const grad = ctx.createLinearGradient(bx, by, bx, innerBottom);
      grad.addColorStop(0, '#38BDF8');
      grad.addColorStop(0.55, '#818CF8');
      grad.addColorStop(1, 'rgba(99, 102, 241, 0.15)');
      ctx.fillStyle = grad;
      roundRect(bx, by, barW, Math.max(2, h), [10 * scale, 10 * scale, 3 * scale, 3 * scale]);
      ctx.fill();

      ctx.font = `600 ${Math.round(15 * scale)}px "Segoe UI", sans-serif`;
      ctx.fillStyle = '#CBD5E1';
      ctx.textAlign = 'center';
      ctx.fillText(LABELS[i], bx + barW * 0.5, innerBottom + 28 * scale);

      if (bp > 0.2) {
        ctx.font = `700 ${Math.round(14 * scale)}px "Segoe UI", sans-serif`;
        ctx.fillStyle = '#E0F2FE';
        ctx.fillText(String(Math.round(val * bp)), bx + barW * 0.5, by - 14 * scale);
      }
    });

    // 发光折线轨迹
    const lineP = clamp01((tMs - 800) / 1800);
    if (lineP > 0 && linePts.length >= 2) {
      const segTotal = linePts.length - 1;
      const exact = lineP * segTotal;
      const fullSegs = Math.floor(exact);
      const frac = exact - fullSegs;

      ctx.save();
      ctx.strokeStyle = '#F472B6';
      ctx.lineWidth = 3.2 * scale;
      ctx.shadowColor = '#F472B6';
      ctx.shadowBlur = 14 * scale;
      ctx.beginPath();
      ctx.moveTo(linePts[0].x, linePts[0].y);
      for (let i = 1; i <= fullSegs && i < linePts.length; i += 1) {
        ctx.lineTo(linePts[i].x, linePts[i].y);
      }
      if (fullSegs < segTotal) {
        const a = linePts[fullSegs];
        const b = linePts[fullSegs + 1];
        ctx.lineTo(a.x + (b.x - a.x) * frac, a.y + (b.y - a.y) * frac);
      }
      ctx.stroke();

      for (let i = 0; i <= fullSegs && i < linePts.length; i += 1) {
        ctx.fillStyle = '#FFFFFF';
        ctx.beginPath();
        ctx.arc(linePts[i].x, linePts[i].y, 5.5 * scale, 0, Math.PI * 2);
        ctx.fill();
      }
      ctx.restore();
    }
    ctx.restore();
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs) => {
    driven = true;
    render(tMs);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_STARLIGHT_TRANSITION: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>蝶翼星光转场</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: transparent;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="fx"></canvas>
<script>
(() => {
  const canvas = document.getElementById('fx');
  const ctx = canvas.getContext('2d');
  const DURATION = 2000;

  function hash(n) {
    const x = Math.sin(n * 157.3 + 43.1) * 43758.5453123;
    return x - Math.floor(x);
  }
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeInOutCubic = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

  const particles = Array.from({ length: 160 }, (_, i) => ({
    lane: hash(i * 5 + 1),
    delay: hash(i * 5 + 2) * 0.34,
    size: 2.5 + hash(i * 5 + 3) * 8.5,
    amp: (hash(i * 5 + 4) - 0.5) * 160,
    freq: 2.5 + hash(i * 7 + 3) * 4.5,
    color: ['#E0F2FE', '#C4B5FD', '#818CF8', '#F472B6'][i % 4],
  }));

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const p = clamp01(tMs / DURATION);
    const scale = Math.min(W / 1280, H / 720);

    ctx.clearRect(0, 0, W, H);

    // 扫屏星光幕帘：在 p = 0.5 完整覆盖画面，起点与终点清透消失
    const sweepX = -W * 0.45 + easeInOutCubic(p) * (W * 1.9);
    const curtainW = W * 0.92;
    const bell = Math.sin(p * Math.PI);

    const curtain = ctx.createLinearGradient(sweepX - curtainW * 0.5, 0, sweepX + curtainW * 0.5, 0);
    curtain.addColorStop(0, 'rgba(9, 12, 30, 0)');
    curtain.addColorStop(0.28, `rgba(49, 46, 129, ${(0.88 * bell).toFixed(3)})`);
    curtain.addColorStop(0.5, `rgba(129, 140, 248, ${(0.96 * bell).toFixed(3)})`);
    curtain.addColorStop(0.72, `rgba(30, 27, 75, ${(0.88 * bell).toFixed(3)})`);
    curtain.addColorStop(1, 'rgba(9, 12, 30, 0)');
    ctx.fillStyle = curtain;
    ctx.fillRect(0, 0, W, H);

    // 对称蝶翼光弧
    ctx.save();
    ctx.globalAlpha = bell;
    for (const sign of [-1, 1]) {
      ctx.beginPath();
      ctx.moveTo(sweepX, H * 0.5);
      ctx.bezierCurveTo(
        sweepX - 240 * scale,
        H * 0.5 + sign * 290 * scale,
        sweepX + 210 * scale,
        H * 0.5 + sign * 330 * scale,
        sweepX + 280 * scale,
        H * 0.5 + sign * 35 * scale,
      );
      ctx.strokeStyle = sign < 0 ? 'rgba(196,181,253,0.92)' : 'rgba(125,211,252,0.92)';
      ctx.lineWidth = 4.5 * scale;
      ctx.shadowColor = '#C4B5FD';
      ctx.shadowBlur = 24 * scale;
      ctx.stroke();
    }
    ctx.restore();

    // 160 枚星光涟漪粒子
    for (const pt of particles) {
      const lp = clamp01((p - pt.delay * 0.6) / 0.72);
      if (lp <= 0 || lp >= 1) continue;
      const px = -120 * scale + easeInOutCubic(lp) * (W + 240 * scale);
      const py = pt.lane * H + Math.sin(lp * Math.PI * pt.freq) * pt.amp * scale;
      const alpha = Math.sin(lp * Math.PI);

      ctx.save();
      ctx.globalAlpha = alpha;
      const r = pt.size * scale;
      const g = ctx.createRadialGradient(px, py, 0, px, py, r * 2.4);
      g.addColorStop(0, '#FFFFFF');
      g.addColorStop(0.4, pt.color);
      g.addColorStop(1, 'rgba(196,181,253,0)');
      ctx.fillStyle = g;
      ctx.beginPath();
      ctx.arc(px, py, r * 2.4, 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs) => {
    driven = true;
    render(tMs);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_BUTTERFLY_LOWER_THIRD: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>月蝶名牌叠层</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: transparent;
    font-family: "Microsoft YaHei", "PingFang SC", sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="stage"></canvas>
<script>
(() => {
  const canvas = document.getElementById('stage');
  const ctx = canvas.getContext('2d');
  const DURATION = 3500;

  function hash(n) {
    const x = Math.sin(n * 141.7 + 79.3) * 43758.5453123;
    return x - Math.floor(x);
  }
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutExpo = (t) => (t >= 1 ? 1 : 1 - Math.pow(2, -10 * t));
  const easeInOutCubic = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);
  const easeOutCubic = (t) => 1 - Math.pow(1 - t, 3);

  function cubicBezier(p0, p1, p2, p3, t) {
    const u = 1 - t;
    return (
      u * u * u * p0 +
      3 * u * u * t * p1 +
      3 * u * t * t * p2 +
      t * t * t * p3
    );
  }

  function cubicBezierDeriv(p0, p1, p2, p3, t) {
    const u = 1 - t;
    return (
      3 * u * u * (p1 - p0) +
      6 * u * t * (p2 - p1) +
      3 * t * t * (p3 - p2)
    );
  }

  function drawStarburst(x, y, r, alpha, color) {
    if (alpha <= 0.01 || r <= 0.5) return;
    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.strokeStyle = color;
    ctx.lineWidth = Math.max(1, r * 0.12);
    ctx.beginPath();
    ctx.moveTo(x - r, y);
    ctx.lineTo(x + r, y);
    ctx.moveTo(x, y - r);
    ctx.lineTo(x, y + r);
    ctx.stroke();
    const g = ctx.createRadialGradient(x, y, 0, x, y, r * 0.9);
    g.addColorStop(0, '#FFFFFF');
    g.addColorStop(0.4, color);
    g.addColorStop(1, 'rgba(125,211,252,0)');
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.arc(x, y, r * 0.9, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }

  function drawOrigamiButterfly(x, y, angleRad, flapPhase, size, alpha) {
    if (alpha <= 0.01) return;
    const fold = 0.24 + 0.76 * Math.abs(Math.cos(flapPhase));
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate(angleRad);
    ctx.globalAlpha = alpha;
    ctx.shadowColor = 'rgba(125, 211, 252, 0.9)';
    ctx.shadowBlur = size * 0.65;

    for (const side of [-1, 1]) {
      ctx.save();
      ctx.scale(side * fold, 1);

      // 上翼主折面（冰蓝到月银渐变）
      const upperGrad = ctx.createLinearGradient(0, -size * 0.1, size * 1.15, -size * 0.85);
      upperGrad.addColorStop(0, '#E0F2FE');
      upperGrad.addColorStop(0.45, '#7DD3FC');
      upperGrad.addColorStop(1, '#C4B5FD');
      ctx.fillStyle = upperGrad;
      ctx.beginPath();
      ctx.moveTo(0, -size * 0.06);
      ctx.lineTo(size * 0.56, -size * 0.92);
      ctx.lineTo(size * 1.18, -size * 0.58);
      ctx.lineTo(size * 0.74, -size * 0.02);
      ctx.closePath();
      ctx.fill();

      // 上翼亮面几何折纸高光
      ctx.fillStyle = 'rgba(255, 255, 255, 0.42)';
      ctx.beginPath();
      ctx.moveTo(0, -size * 0.06);
      ctx.lineTo(size * 0.56, -size * 0.92);
      ctx.lineTo(size * 0.66, -size * 0.30);
      ctx.closePath();
      ctx.fill();

      // 下翼折面（星紫到浅青）
      const lowerGrad = ctx.createLinearGradient(0, 0, size * 0.85, size * 0.82);
      lowerGrad.addColorStop(0, '#E0E7FF');
      lowerGrad.addColorStop(0.55, '#818CF8');
      lowerGrad.addColorStop(1, '#38BDF8');
      ctx.fillStyle = lowerGrad;
      ctx.beginPath();
      ctx.moveTo(0, size * 0.04);
      ctx.lineTo(size * 0.84, size * 0.08);
      ctx.lineTo(size * 0.54, size * 0.76);
      ctx.lineTo(size * 0.14, size * 0.52);
      ctx.closePath();
      ctx.fill();

      // 折纸银白棱边
      ctx.strokeStyle = 'rgba(248, 250, 252, 0.88)';
      ctx.lineWidth = Math.max(1, size * 0.045);
      ctx.beginPath();
      ctx.moveTo(0, -size * 0.06);
      ctx.lineTo(size * 0.56, -size * 0.92);
      ctx.lineTo(size * 1.18, -size * 0.58);
      ctx.lineTo(size * 0.74, -size * 0.02);
      ctx.lineTo(size * 0.54, size * 0.76);
      ctx.lineTo(0, size * 0.04);
      ctx.moveTo(0, -size * 0.06);
      ctx.lineTo(size * 0.66, -size * 0.30);
      ctx.lineTo(size * 1.18, -size * 0.58);
      ctx.stroke();

      ctx.restore();
    }

    // 发光蝶身与纤细触须
    ctx.fillStyle = '#FFFFFF';
    ctx.beginPath();
    ctx.ellipse(0, 0, size * 0.075, size * 0.34, 0, 0, Math.PI * 2);
    ctx.fill();

    ctx.strokeStyle = 'rgba(224, 242, 254, 0.85)';
    ctx.lineWidth = Math.max(1, size * 0.038);
    for (const side of [-1, 1]) {
      ctx.beginPath();
      ctx.moveTo(0, -size * 0.28);
      ctx.quadraticCurveTo(side * size * 0.14, -size * 0.62, side * size * 0.30, -size * 0.68);
      ctx.stroke();
    }
    ctx.restore();
  }

  const dust = Array.from({ length: 24 }, (_, i) => ({
    tNorm: i / 24,
    spreadX: (hash(i * 5 + 1) - 0.5) * 42,
    spreadY: (hash(i * 5 + 2) - 0.5) * 34,
    size: 2.2 + hash(i * 5 + 3) * 4.5,
    color: i % 2 === 0 ? '#BAE6FD' : '#DDD6FE',
  }));

  function buildGlassPath(x, y, w, h, r, cut) {
    const cr = Math.min(r, w * 0.35, h * 0.45);
    const cc = Math.min(cut, w * 0.28, h * 0.45);
    ctx.beginPath();
    ctx.moveTo(x + cr, y);
    ctx.lineTo(x + Math.max(cr, w - cc), y);
    ctx.lineTo(x + w, y + cc);
    ctx.lineTo(x + w, y + h - cr);
    ctx.quadraticCurveTo(x + w, y + h, x + w - cr, y + h);
    ctx.lineTo(x + cr, y + h);
    ctx.quadraticCurveTo(x, y + h, x, y + h - cr);
    ctx.lineTo(x, y + cr);
    ctx.quadraticCurveTo(x, y, x + cr, y);
    ctx.closePath();
  }

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const sec = tMs / 1000;
    const scale = Math.min(W / 1280, H / 720);

    // 100% 透明底，支持 WebM alpha 叠层
    ctx.clearRect(0, 0, W, H);

    const cardX = 76 * scale;
    const cardY = H - 162 * scale;
    const cardW = 556 * scale;
    const cardH = 104 * scale;

    // 进场展开 & 结尾收合
    const pillarIn = easeOutExpo(clamp01(tMs / 260));
    const pillarOut = 1 - easeInOutCubic(clamp01((tMs - 3220) / 280));
    const pillarAlpha = pillarIn * pillarOut;

    const expandIn = easeOutExpo(clamp01((tMs - 110) / 680));
    const expandOut = 1 - easeInOutCubic(clamp01((tMs - 2840) / 560));
    const panelProgress = clamp01(expandIn * expandOut);
    const curW = cardW * panelProgress;

    // 1. 液态玻璃名牌主体
    if (curW > 4 * scale) {
      ctx.save();

      // 外围月光柔雾投影
      ctx.save();
      ctx.shadowColor = 'rgba(56, 189, 248, 0.36)';
      ctx.shadowBlur = 28 * scale;
      ctx.shadowOffsetY = 8 * scale;
      buildGlassPath(cardX, cardY, curW, cardH, 16 * scale, 22 * scale);
      const glassBg = ctx.createLinearGradient(cardX, cardY, cardX + cardW, cardY + cardH);
      glassBg.addColorStop(0, 'rgba(13, 19, 46, 0.86)');
      glassBg.addColorStop(0.55, 'rgba(23, 30, 68, 0.78)');
      glassBg.addColorStop(1, 'rgba(37, 41, 88, 0.68)');
      ctx.fillStyle = glassBg;
      ctx.fill();
      ctx.restore();

      // 裁切至玻璃区域，绘制内部折射反光与文字
      ctx.save();
      buildGlassPath(cardX, cardY, curW, cardH, 16 * scale, 22 * scale);
      ctx.clip();

      // 顶部磨砂冰雾高光层
      const frost = ctx.createLinearGradient(cardX, cardY, cardX, cardY + cardH * 0.62);
      frost.addColorStop(0, 'rgba(224, 242, 254, 0.20)');
      frost.addColorStop(0.5, 'rgba(196, 181, 253, 0.06)');
      frost.addColorStop(1, 'rgba(255, 255, 255, 0)');
      ctx.fillStyle = frost;
      ctx.fillRect(cardX, cardY, cardW, cardH * 0.65);

      // 内部斜向流光扫过
      const sheenP = clamp01((tMs - 850) / 1400);
      if (sheenP > 0 && sheenP < 1) {
        const sx = cardX - 120 * scale + sheenP * (cardW + 260 * scale);
        const sg = ctx.createLinearGradient(sx - 90 * scale, cardY, sx + 90 * scale, cardY + cardH);
        sg.addColorStop(0, 'rgba(255,255,255,0)');
        sg.addColorStop(0.5, 'rgba(224,242,254,0.24)');
        sg.addColorStop(1, 'rgba(255,255,255,0)');
        ctx.fillStyle = sg;
        ctx.fillRect(cardX, cardY, cardW, cardH);
      }

      // 左侧微型新月星章
      const emblemP = easeOutCubic(clamp01((tMs - 320) / 480)) * (1 - clamp01((tMs - 2780) / 360));
      if (emblemP > 0.01) {
        const ex = cardX + 46 * scale;
        const ey = cardY + cardH * 0.5;
        ctx.save();
        ctx.globalAlpha = emblemP;
        const ringG = ctx.createLinearGradient(ex - 20 * scale, ey - 20 * scale, ex + 20 * scale, ey + 20 * scale);
        ringG.addColorStop(0, 'rgba(125, 211, 252, 0.9)');
        ringG.addColorStop(1, 'rgba(196, 181, 253, 0.55)');
        ctx.strokeStyle = ringG;
        ctx.lineWidth = 1.6 * scale;
        ctx.beginPath();
        ctx.arc(ex, ey, 21 * scale, 0, Math.PI * 2);
        ctx.stroke();

        // 绘制实心圆弧新月（无 destination-out 透明孔洞）
        ctx.fillStyle = '#F0F9FF';
        ctx.beginPath();
        ctx.arc(ex - 1 * scale, ey, 10.5 * scale, 0.35 * Math.PI, 1.75 * Math.PI);
        ctx.quadraticCurveTo(ex - 3.5 * scale, ey, ex + 3.8 * scale, ey + 9.4 * scale);
        ctx.closePath();
        ctx.fill();
        drawStarburst(ex + 9 * scale, ey - 6 * scale, 6.5 * scale, emblemP, '#BAE6FD');
        ctx.restore();
      }

      // 主标题与副标题错峰渐显
      const textOut = 1 - easeInOutCubic(clamp01((tMs - 2700) / 380));
      const titleIn = easeOutExpo(clamp01((tMs - 380) / 620));
      const subIn = easeOutCubic(clamp01((tMs - 580) / 600));
      const textX = cardX + 86 * scale;

      ctx.save();
      ctx.globalAlpha = titleIn * textOut;
      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      ctx.font = `700 ${Math.round(31 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
      ctx.shadowColor = 'rgba(125, 211, 252, 0.45)';
      ctx.shadowBlur = 12 * scale;
      const tg = ctx.createLinearGradient(textX, cardY + 20 * scale, textX + 360 * scale, cardY + 20 * scale);
      tg.addColorStop(0, '#FFFFFF');
      tg.addColorStop(0.55, '#E0F2FE');
      tg.addColorStop(1, '#DDD6FE');
      ctx.fillStyle = tg;
      ctx.fillText('月影清辉 · 视觉导演', textX + (1 - titleIn) * 24 * scale, cardY + 37 * scale);
      ctx.restore();

      // 标题中段流光分割丝
      const sepW = 390 * scale * subIn * textOut;
      if (sepW > 2) {
        const lg = ctx.createLinearGradient(textX, 0, textX + sepW, 0);
        lg.addColorStop(0, 'rgba(125, 211, 252, 0.85)');
        lg.addColorStop(0.6, 'rgba(196, 181, 253, 0.45)');
        lg.addColorStop(1, 'rgba(196, 181, 253, 0)');
        ctx.strokeStyle = lg;
        ctx.lineWidth = 1.2 * scale;
        ctx.beginPath();
        ctx.moveTo(textX, cardY + 61 * scale);
        ctx.lineTo(textX + sepW, cardY + 61 * scale);
        ctx.stroke();
      }

      // 副标题
      ctx.save();
      ctx.globalAlpha = subIn * textOut * 0.9;
      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      ctx.font = `500 ${Math.round(15 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
      ctx.fillStyle = '#BAE6FD';
      ctx.fillText('MOONLIGHT VISUAL DIRECTOR  ·  第一幕', textX + (1 - subIn) * 18 * scale, cardY + 80 * scale);
      ctx.restore();

      ctx.restore(); // 结束裁切

      // 外圈银蓝流光玻璃描边
      ctx.save();
      buildGlassPath(cardX, cardY, curW, cardH, 16 * scale, 22 * scale);
      const borderGrad = ctx.createLinearGradient(cardX, cardY, cardX + curW, cardY + cardH);
      borderGrad.addColorStop(0, 'rgba(224, 242, 254, 0.92)');
      borderGrad.addColorStop(0.45, 'rgba(125, 211, 252, 0.55)');
      borderGrad.addColorStop(1, 'rgba(196, 181, 253, 0.72)');
      ctx.strokeStyle = borderGrad;
      ctx.lineWidth = 1.6 * scale;
      ctx.stroke();
      ctx.restore();

      // 底部伴随极细星蓝光轨
      const railY = cardY + cardH + 9 * scale;
      const railGrad = ctx.createLinearGradient(cardX, railY, cardX + curW, railY);
      railGrad.addColorStop(0, 'rgba(125, 211, 252, 0.95)');
      railGrad.addColorStop(0.55, 'rgba(167, 139, 250, 0.65)');
      railGrad.addColorStop(1, 'rgba(125, 211, 252, 0)');
      ctx.strokeStyle = railGrad;
      ctx.lineWidth = 2.2 * scale;
      ctx.beginPath();
      ctx.moveTo(cardX + 10 * scale, railY);
      ctx.lineTo(cardX + curW * 0.92, railY);
      ctx.stroke();

      ctx.restore();
    }

    // 2. 左侧垂直月银光柱锚点
    if (pillarAlpha > 0.01) {
      const ph = cardH * Math.min(1, pillarIn * 1.15) * pillarOut;
      const py = cardY + (cardH - ph) * 0.5;
      ctx.save();
      ctx.globalAlpha = pillarAlpha;
      ctx.shadowColor = '#7DD3FC';
      ctx.shadowBlur = 16 * scale;
      const pg = ctx.createLinearGradient(cardX, py, cardX, py + ph);
      pg.addColorStop(0, '#E0F2FE');
      pg.addColorStop(0.5, '#7DD3FC');
      pg.addColorStop(1, '#C4B5FD');
      ctx.fillStyle = pg;
      ctx.beginPath();
      ctx.roundRect(cardX - 3 * scale, py, 5.5 * scale, ph, 3 * scale);
      ctx.fill();
      ctx.restore();
    }

    // 3. 发光银蓝折纸蝶振翅飞入 → 停落名牌右上角 → 结尾轻盈飞离
    const perchX = cardX + cardW - 18 * scale;
    const perchY = cardY + 8 * scale;

    const p0x = cardX + cardW + 175 * scale;
    const p0y = cardY - 148 * scale;
    const p1x = cardX + cardW + 96 * scale;
    const p1y = cardY - 22 * scale;
    const p2x = cardX + cardW - 84 * scale;
    const p2y = cardY - 82 * scale;

    const e1x = perchX + 52 * scale;
    const e1y = perchY - 76 * scale;
    const e2x = perchX + 128 * scale;
    const e2y = perchY - 98 * scale;
    const e3x = perchX + 215 * scale;
    const e3y = perchY - 175 * scale;

    let bx = perchX;
    let by = perchY;
    let heading = -0.32;
    let flapPhase = 0;
    let bAlpha = 0;

    if (tMs >= 200 && tMs < 1150) {
      const ft = easeOutCubic(clamp01((tMs - 200) / 950));
      bx = cubicBezier(p0x, p1x, p2x, perchX, ft);
      by = cubicBezier(p0y, p1y, p2y, perchY, ft);
      const dx = cubicBezierDeriv(p0x, p1x, p2x, perchX, ft);
      const dy = cubicBezierDeriv(p0y, p1y, p2y, perchY, ft);
      const flightAngle = Math.atan2(dy, dx) + Math.PI * 0.5;
      heading = flightAngle * (1 - ft * 0.65) + -0.32 * (ft * 0.65);
      flapPhase = sec * 24;
      bAlpha = clamp01((tMs - 200) / 240);

      // 飞入沿途银蓝鳞粉微光
      for (const d of dust) {
        if (d.tNorm > ft) continue;
        const age = ft - d.tNorm;
        const da = clamp01(1 - age * 2.4) * 0.85;
        if (da <= 0.02) continue;
        const px = cubicBezier(p0x, p1x, p2x, perchX, d.tNorm) + d.spreadX * scale * age;
        const py = cubicBezier(p0y, p1y, p2y, perchY, d.tNorm) + (d.spreadY + 18) * scale * age;
        drawStarburst(px, py, d.size * scale, da, d.color);
      }
    } else if (tMs >= 1150 && tMs < 2740) {
      const restSec = (tMs - 1150) / 1000;
      bx = perchX;
      by = perchY + Math.sin(restSec * 2.8) * 2.4 * scale;
      heading = -0.32 + Math.sin(restSec * 1.9) * 0.07;
      // 停落呼吸式轻扑
      const pulseFlutter = Math.exp(-Math.pow((restSec - 0.85) * 3.5, 2)) * 4.5;
      flapPhase = restSec * 4.2 + pulseFlutter;
      bAlpha = 1;
      // 停落瞬间星光微芒
      const landGlow = clamp01(1 - restSec * 2.2);
      if (landGlow > 0.02) {
        drawStarburst(perchX, perchY + 4 * scale, 18 * scale * landGlow, landGlow * 0.85, '#BAE6FD');
      }
    } else if (tMs >= 2740 && tMs <= 3420) {
      const ot = easeInOutCubic(clamp01((tMs - 2740) / 680));
      bx = cubicBezier(perchX, e1x, e2x, e3x, ot);
      by = cubicBezier(perchY, e1y, e2y, e3y, ot);
      heading = -0.32 + ot * 0.55;
      flapPhase = sec * 28;
      bAlpha = 1 - clamp01((ot - 0.45) / 0.55);

      for (const d of dust) {
        if (d.tNorm > ot) continue;
        const age = ot - d.tNorm;
        const da = clamp01(1 - age * 2.8) * 0.75 * bAlpha;
        if (da <= 0.02) continue;
        const px = cubicBezier(perchX, e1x, e2x, e3x, d.tNorm) + d.spreadX * scale * age;
        const py = cubicBezier(perchY, e1y, e2y, e3y, d.tNorm) + d.spreadY * scale * age;
        drawStarburst(px, py, d.size * scale, da, d.color);
      }
    }

    drawOrigamiButterfly(bx, by, heading, flapPhase, 25 * scale, bAlpha);
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs, frame, total) => {
    driven = true;
    render(tMs, frame, total);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_MOONLIGHT_CREDITS: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>星轨月相片尾</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #040612;
    font-family: "Microsoft YaHei", "PingFang SC", sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="stage"></canvas>
<script>
(() => {
  const canvas = document.getElementById('stage');
  const ctx = canvas.getContext('2d');
  const DURATION = 5000;

  function hash(n) {
    const x = Math.sin(n * 193.3 + 47.9) * 43758.5453123;
    return x - Math.floor(x);
  }
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutExpo = (t) => (t >= 1 ? 1 : 1 - Math.pow(2, -10 * t));
  const easeInOutCubic = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

  // 140 枚多景深上升星尘
  const dust = Array.from({ length: 140 }, (_, i) => ({
    x: hash(i * 5 + 1),
    y: hash(i * 5 + 2),
    r: 0.8 + hash(i * 5 + 3) * 2.6,
    speed: 0.025 + hash(i * 5 + 4) * 0.065,
    sway: (hash(i * 7 + 1) - 0.5) * 18,
    phase: hash(i * 7 + 2) * Math.PI * 2,
    color: i % 3 === 0 ? '#C4B5FD' : i % 3 === 1 ? '#E0F2FE' : '#F8FAFC',
    soft: hash(i * 11 + 3) > 0.84,
  }));

  // 14 条天文长曝光同心星轨弧
  const trails = Array.from({ length: 14 }, (_, i) => ({
    radius: 170 + i * 54,
    start: hash(i * 9 + 1) * Math.PI * 2,
    span: 0.45 + hash(i * 9 + 2) * 1.15,
    speed: (0.03 + hash(i * 9 + 3) * 0.04) * (i % 2 === 0 ? 1 : -1),
    alpha: 0.05 + hash(i * 9 + 4) * 0.09,
    color: i % 2 === 0 ? '#C7D2FE' : '#7DD3FC',
  }));

  const CREDITS = [
    { kind: 'header', zh: '月影清辉 · 创意工坊', en: 'MOONLIGHT CREATIVE STUDIO' },
    { kind: 'role', en: 'EXECUTIVE PRODUCER  ·  总策划', zh: 'MOONLIGHT STUDIO' },
    { kind: 'role', en: 'VISUAL & CINEMA DIRECTOR  ·  视觉导演', zh: '月影清辉 · 视觉团队' },
    { kind: 'role', en: 'MOTION GRAPHICS & VFX  ·  动效与光影', zh: '月影动态图形工坊' },
    { kind: 'role', en: 'COLOR & SILVER HALIDE  ·  色彩与调色', zh: '星轨电影胶片管线' },
    { kind: 'role', en: 'NATIVE RENDER ENGINE  ·  原生渲染内核', zh: 'CREATIVE STUDIO NATIVE' },
    { kind: 'outro', zh: '致敬每一帧奔赴热爱的光影', en: 'CRAFTED WITH MOONLIGHT  ·  THANK YOU FOR WATCHING' },
  ];

  function drawStarburst(x, y, r, alpha, color) {
    ctx.save();
    ctx.globalAlpha = alpha;
    ctx.strokeStyle = color;
    ctx.lineWidth = 1.2;
    ctx.beginPath();
    ctx.moveTo(x - r, y);
    ctx.lineTo(x + r, y);
    ctx.moveTo(x, y - r);
    ctx.lineTo(x, y + r);
    ctx.stroke();
    const g = ctx.createRadialGradient(x, y, 0, x, y, r * 0.8);
    g.addColorStop(0, '#FFFFFF');
    g.addColorStop(0.45, color);
    g.addColorStop(1, 'rgba(196,181,253,0)');
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.arc(x, y, r * 0.8, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
  }

  function drawMoonDisc(cx, cy, r, shadowOffsetRatio, alpha, isCenter) {
    ctx.save();
    ctx.globalAlpha = alpha;
    if (isCenter) {
      const corona = ctx.createRadialGradient(cx, cy, r * 0.4, cx, cy, r * 3.1);
      corona.addColorStop(0, 'rgba(224, 231, 255, 0.48)');
      corona.addColorStop(0.45, 'rgba(167, 139, 250, 0.18)');
      corona.addColorStop(1, 'rgba(10, 14, 36, 0)');
      ctx.fillStyle = corona;
      ctx.beginPath();
      ctx.arc(cx, cy, r * 3.1, 0, Math.PI * 2);
      ctx.fill();
    }

    // 亮月盘
    ctx.save();
    ctx.beginPath();
    ctx.arc(cx, cy, r, 0, Math.PI * 2);
    ctx.clip();

    const moonG = ctx.createRadialGradient(cx - r * 0.25, cy - r * 0.25, r * 0.1, cx, cy, r);
    moonG.addColorStop(0, '#FFFFFF');
    moonG.addColorStop(0.65, '#E0E7FF');
    moonG.addColorStop(1, '#A5B4FC');
    ctx.fillStyle = moonG;
    ctx.fillRect(cx - r, cy - r, r * 2, r * 2);

    // 暗部地照月影（仅非满月时遮罩）
    if (Math.abs(shadowOffsetRatio) > 0.01) {
      ctx.fillStyle = '#090D24';
      ctx.beginPath();
      ctx.arc(cx + shadowOffsetRatio * r, cy, r * 0.98, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();

    // 极细月晕外描边
    ctx.strokeStyle = isCenter ? 'rgba(224, 242, 254, 0.72)' : 'rgba(196, 181, 253, 0.35)';
    ctx.lineWidth = isCenter ? 1.4 : 1.0;
    ctx.beginPath();
    ctx.arc(cx, cy, r, 0, Math.PI * 2);
    ctx.stroke();
    ctx.restore();
  }

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const sec = tMs / 1000;
    const p = clamp01(tMs / DURATION);
    const cx = W * 0.5;
    const scale = Math.min(W / 1280, H / 720);

    const startFade = easeOutExpo(clamp01(tMs / 750));
    const endFade = 1 - easeInOutCubic(clamp01((tMs - 4320) / 680));
    const globalFade = startFade * endFade;

    // 1. 深空午夜渐变底色
    const bg = ctx.createRadialGradient(cx, H * 0.14, 30 * scale, cx, H * 0.45, Math.max(W, H) * 0.85);
    bg.addColorStop(0, '#161A42');
    bg.addColorStop(0.45, '#090D24');
    bg.addColorStop(1, '#03050F');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, W, H);

    // 2. 深空同心星轨弧
    const poleX = cx;
    const poleY = H * 0.16;
    ctx.save();
    for (const tr of trails) {
      const a0 = tr.start + sec * tr.speed;
      ctx.strokeStyle = tr.color;
      ctx.globalAlpha = tr.alpha * (0.45 + 0.55 * globalFade);
      ctx.lineWidth = 1.15 * scale;
      ctx.beginPath();
      ctx.arc(poleX, poleY, tr.radius * scale, a0, a0 + tr.span);
      ctx.stroke();
    }
    ctx.restore();

    // 3. 细腻星尘缓慢上升
    for (const s of dust) {
      const sy = (((s.y - sec * s.speed) % 1) + 1) % 1 * H;
      const sx = s.x * W + Math.sin(sec * 0.9 + s.phase) * s.sway * scale;
      const twinkle = 0.35 + 0.65 * (0.5 + 0.5 * Math.sin(sec * 2.4 + s.phase));
      const a = twinkle * (0.35 + 0.65 * globalFade);
      if (s.soft) {
        const g = ctx.createRadialGradient(sx, sy, 0, sx, sy, s.r * 3.8 * scale);
        g.addColorStop(0, s.color);
        g.addColorStop(1, 'rgba(196,181,253,0)');
        ctx.save();
        ctx.globalAlpha = a * 0.42;
        ctx.fillStyle = g;
        ctx.beginPath();
        ctx.arc(sx, sy, s.r * 3.8 * scale, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      } else {
        ctx.save();
        ctx.globalAlpha = a * 0.8;
        ctx.fillStyle = s.color;
        ctx.beginPath();
        ctx.arc(sx, sy, s.r * scale, 0, Math.PI * 2);
        ctx.fill();
        ctx.restore();
      }
    }

    // 4. 顶部五相月相渐显
    const moonY = 96 * scale;
    const moonIntro = easeOutExpo(clamp01(tMs / 1000)) * endFade;
    const phases = [
      { dx: -156, r: 10, off: -0.58, center: false },
      { dx: -84, r: 13.5, off: -0.95, center: false },
      { dx: 0, r: 21, off: 0, center: true },
      { dx: 84, r: 13.5, off: 0.95, center: false },
      { dx: 156, r: 10, off: 0.58, center: false },
    ];
    for (let i = 0; i < phases.length; i += 1) {
      const ph = phases[i];
      const stagger = easeOutExpo(clamp01((tMs - Math.abs(i - 2) * 140) / 800)) * endFade;
      drawMoonDisc(
        cx + ph.dx * scale,
        moonY + (1 - stagger) * 10 * scale,
        ph.r * scale,
        ph.off,
        stagger * (ph.center ? 0.98 : 0.72),
        ph.center,
      );
    }
    drawStarburst(
      cx + 28 * scale,
      moonY - 14 * scale,
      (9 + 2.5 * Math.sin(sec * 3.2)) * scale,
      moonIntro * 0.85,
      '#E0F2FE',
    );

    // 顶部细银分隔丝
    const divW = 300 * scale * moonIntro;
    if (divW > 4) {
      const dg = ctx.createLinearGradient(cx - divW, 0, cx + divW, 0);
      dg.addColorStop(0, 'rgba(196,181,253,0)');
      dg.addColorStop(0.5, 'rgba(224,231,255,0.62)');
      dg.addColorStop(1, 'rgba(125,211,252,0)');
      ctx.strokeStyle = dg;
      ctx.lineWidth = 1.2 * scale;
      ctx.beginPath();
      ctx.moveTo(cx - divW, 152 * scale);
      ctx.lineTo(cx + divW, 152 * scale);
      ctx.stroke();
    }

    // 5. 居中柔光中英双语演职员表匀速上滚
    const topFadeStart = 186 * scale;
    const topFadeEnd = 266 * scale;
    const botFadeStart = H - 122 * scale;
    const botFadeEnd = H - 46 * scale;

    function rowAlpha(y) {
      if (y < topFadeStart || y > botFadeEnd) return 0;
      let a = 1;
      if (y < topFadeEnd) a = Math.min(a, (y - topFadeStart) / (topFadeEnd - topFadeStart));
      if (y > botFadeStart) a = Math.min(a, (botFadeEnd - y) / (botFadeEnd - botFadeStart));
      return clamp01(a) * endFade;
    }

    const rowPitch = 104 * scale;
    const totalScrollDist = (CREDITS.length - 1) * rowPitch + 275 * scale;
    const baseY = H * 0.74 - p * totalScrollDist;

    ctx.save();
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';

    CREDITS.forEach((item, idx) => {
      const y = baseY + idx * rowPitch + (item.kind === 'outro' ? 32 * scale : 0);
      const a = rowAlpha(y);
      if (a <= 0.01) return;

      ctx.save();
      ctx.globalAlpha = a;
      if (item.kind === 'header') {
        ctx.font = `700 ${Math.round(38 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
        ctx.shadowColor = 'rgba(167, 139, 250, 0.75)';
        ctx.shadowBlur = 22 * scale;
        ctx.fillStyle = '#F8FAFC';
        ctx.fillText(item.zh, cx, y - 14 * scale);

        ctx.shadowBlur = 0;
        ctx.font = `500 ${Math.round(14 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
        ctx.fillStyle = '#A5B4FC';
        ctx.fillText(item.en, cx, y + 24 * scale);
      } else if (item.kind === 'role') {
        ctx.font = `500 ${Math.round(14 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
        ctx.fillStyle = '#94A3B8';
        ctx.fillText(item.en, cx, y - 18 * scale);

        ctx.font = `700 ${Math.round(28 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
        ctx.shadowColor = 'rgba(125, 211, 252, 0.42)';
        ctx.shadowBlur = 14 * scale;
        ctx.fillStyle = '#F1F5F9';
        ctx.fillText(item.zh, cx, y + 16 * scale);
      } else {
        ctx.font = `600 ${Math.round(26 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
        ctx.shadowColor = 'rgba(196, 181, 253, 0.78)';
        ctx.shadowBlur = 20 * scale;
        ctx.fillStyle = '#E0E7FF';
        ctx.fillText(item.zh, cx, y - 12 * scale);

        ctx.shadowBlur = 0;
        ctx.font = `500 ${Math.round(13 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
        ctx.fillStyle = '#7DD3FC';
        ctx.fillText(item.en, cx, y + 22 * scale);
      }
      ctx.restore();
    });
    ctx.restore();

    // 6. 影院暗角与极细胶片上下边框线
    const vig = ctx.createRadialGradient(cx, H * 0.5, Math.min(W, H) * 0.32, cx, H * 0.5, Math.max(W, H) * 0.72);
    vig.addColorStop(0, 'rgba(0,0,0,0)');
    vig.addColorStop(1, 'rgba(2,4,12,0.62)');
    ctx.fillStyle = vig;
    ctx.fillRect(0, 0, W, H);

    ctx.strokeStyle = `rgba(196, 181, 253, ${(0.22 * endFade).toFixed(3)})`;
    ctx.lineWidth = 1 * scale;
    ctx.beginPath();
    ctx.moveTo(64 * scale, 34 * scale);
    ctx.lineTo(W - 64 * scale, 34 * scale);
    ctx.moveTo(64 * scale, H - 34 * scale);
    ctx.lineTo(W - 64 * scale, H - 34 * scale);
    ctx.stroke();
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs, frame, total) => {
    driven = true;
    render(tMs, frame, total);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_NEON_AUDIO_SPECTRUM: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>星蓝频谱律动</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #050715;
    font-family: "Microsoft YaHei", "PingFang SC", sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="stage"></canvas>
<script>
(() => {
  const canvas = document.getElementById('stage');
  const ctx = canvas.getContext('2d');
  const DURATION = 4000;
  const BAR_COUNT = 48;
  const RING_BARS = 72;

  function hash(n) {
    const x = Math.sin(n * 113.9 + 29.7) * 43758.5453123;
    return x - Math.floor(x);
  }
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutExpo = (t) => (t >= 1 ? 1 : 1 - Math.pow(2, -10 * t));

  // 确定性多谐波音频能量合成（128 BPM 节奏）
  function beatKick(sec) {
    const beat = (sec * 128) / 60;
    const phase = beat - Math.floor(beat);
    return Math.pow(Math.max(0, 1 - phase * 2.7), 2.3);
  }

  function bandEnergy(u, sec) {
    // u = 0 为低频中心，u = 1 为高频边缘
    const kick = beatKick(sec);
    const halfBeat = Math.pow(0.5 + 0.5 * Math.sin(sec * Math.PI * (128 / 60)), 3);
    const h1 = 0.5 + 0.5 * Math.sin(sec * 7.8 + u * 11.4);
    const h2 = 0.5 + 0.5 * Math.sin(sec * 13.6 - u * 19.2 + 1.3);
    const h3 = 0.5 + 0.5 * Math.cos(sec * 21.2 + u * 29.5);
    const bassWeight = Math.exp(-u * 2.1);
    const midWeight = Math.exp(-Math.pow((u - 0.42) * 3.1, 2));
    const highWeight = Math.exp(-Math.pow((u - 0.82) * 3.4, 2));
    const raw =
      0.11 +
      bassWeight * (0.48 * kick + 0.24 * h1) +
      midWeight * (0.36 * h2 + 0.22 * halfBeat) +
      highWeight * (0.30 * h3 + 0.14 * h2) +
      0.12 * (0.5 + 0.5 * Math.sin(sec * 5.2 + u * 7.0));
    return clamp01(raw);
  }

  const radialParticles = Array.from({ length: 88 }, (_, i) => ({
    angle: hash(i * 5 + 1) * Math.PI * 2,
    offset: hash(i * 5 + 2),
    speed: 0.14 + hash(i * 5 + 3) * 0.22,
    size: 1.2 + hash(i * 5 + 4) * 2.4,
    color: i % 3 === 0 ? '#38BDF8' : i % 3 === 1 ? '#A78BFA' : '#F472B6',
  }));

  function spectrumColor(u) {
    if (u < 0.33) return '#38BDF8';
    if (u < 0.66) return '#818CF8';
    return '#C084FC';
  }

  function render(tMs) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const sec = tMs / 1000;
    const p = clamp01(tMs / DURATION);
    const scale = Math.min(W / 1280, H / 720);
    const cx = W * 0.5;
    const cy = H * 0.40;
    const kick = beatKick(sec);
    const intro = easeOutExpo(clamp01(tMs / 620));
    const outro = 1 - 0.12 * clamp01((tMs - 3650) / 350);
    const ampGain = intro * outro;

    // 1. 深空星蓝紫底色与节奏脉冲光晕
    const bg = ctx.createRadialGradient(cx, cy, 20 * scale, cx, cy, Math.max(W, H) * 0.78);
    bg.addColorStop(0, '#1A1648');
    bg.addColorStop(0.45, '#0B0F2B');
    bg.addColorStop(1, '#040612');
    ctx.fillStyle = bg;
    ctx.fillRect(0, 0, W, H);

    const pulseR = (250 + kick * 88) * scale;
    const aura = ctx.createRadialGradient(cx, cy, 18 * scale, cx, cy, pulseR);
    aura.addColorStop(0, `rgba(56, 189, 248, ${(0.24 + kick * 0.16).toFixed(3)})`);
    aura.addColorStop(0.48, `rgba(139, 92, 246, ${(0.14 + kick * 0.10).toFixed(3)})`);
    aura.addColorStop(1, 'rgba(5, 7, 21, 0)');
    ctx.fillStyle = aura;
    ctx.fillRect(0, 0, W, H);

    // 2. 向外辐射的音浪星屑粒子
    for (const pt of radialParticles) {
      const rp = (pt.offset + sec * pt.speed) % 1;
      const dist = (105 + rp * 420) * scale;
      const px = cx + Math.cos(pt.angle) * dist;
      const py = cy + Math.sin(pt.angle) * dist * 0.78;
      const a = Math.sin(rp * Math.PI) * 0.72 * ampGain;
      ctx.save();
      ctx.globalAlpha = a;
      ctx.fillStyle = pt.color;
      ctx.beginPath();
      ctx.arc(px, py, pt.size * scale * (0.7 + 0.5 * rp), 0, Math.PI * 2);
      ctx.fill();
      ctx.restore();
    }

    // 3. 外层发光旋转双星轨
    const baseR = (112 + kick * 8.5) * scale;
    ctx.save();
    ctx.translate(cx, cy);

    // 外虚线轨
    ctx.save();
    ctx.rotate(sec * 0.25);
    ctx.strokeStyle = 'rgba(125, 211, 252, 0.26)';
    ctx.lineWidth = 1.4 * scale;
    ctx.setLineDash([8 * scale, 10 * scale]);
    ctx.beginPath();
    ctx.arc(0, 0, baseR + 96 * scale, 0, Math.PI * 2);
    ctx.stroke();
    ctx.restore();

    // 流光旋转半弧
    ctx.save();
    ctx.rotate(-sec * 0.65);
    const arcGrad = ctx.createLinearGradient(-baseR, -baseR, baseR, baseR);
    arcGrad.addColorStop(0, 'rgba(56, 189, 248, 0.85)');
    arcGrad.addColorStop(0.5, 'rgba(192, 132, 252, 0.75)');
    arcGrad.addColorStop(1, 'rgba(244, 114, 182, 0.05)');
    ctx.strokeStyle = arcGrad;
    ctx.lineWidth = 2.4 * scale;
    ctx.shadowColor = '#38BDF8';
    ctx.shadowBlur = 14 * scale;
    ctx.beginPath();
    ctx.arc(0, 0, baseR + 74 * scale, 0, Math.PI * 1.15);
    ctx.stroke();
    ctx.beginPath();
    ctx.arc(0, 0, baseR + 74 * scale, Math.PI, Math.PI * 1.75);
    ctx.stroke();
    ctx.restore();

    // 4. 环形 72 柱星蓝紫光频谱（左右镜像对称）
    for (let i = 0; i < RING_BARS; i += 1) {
      const half = RING_BARS / 2;
      const mirrorIdx = i < half ? i : RING_BARS - 1 - i;
      const u = mirrorIdx / (half - 1);
      const energy = bandEnergy(u, sec) * ampGain;
      const theta = (i / RING_BARS) * Math.PI * 2 - Math.PI * 0.5;
      const len = (10 + energy * 76) * scale;

      const x0 = Math.cos(theta) * (baseR + 5 * scale);
      const y0 = Math.sin(theta) * (baseR + 5 * scale);
      const x1 = Math.cos(theta) * (baseR + 5 * scale + len);
      const y1 = Math.sin(theta) * (baseR + 5 * scale + len);

      const lg = ctx.createLinearGradient(x0, y0, x1, y1);
      lg.addColorStop(0, '#38BDF8');
      lg.addColorStop(0.55, '#818CF8');
      lg.addColorStop(1, '#F472B6');

      ctx.strokeStyle = lg;
      ctx.lineWidth = 3.2 * scale;
      ctx.lineCap = 'round';
      ctx.shadowColor = spectrumColor(u);
      ctx.shadowBlur = 10 * scale;
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(x1, y1);
      ctx.stroke();

      // 外端悬浮峰值星点
      const peakX = Math.cos(theta) * (baseR + 13 * scale + len);
      const peakY = Math.sin(theta) * (baseR + 13 * scale + len);
      ctx.fillStyle = '#F0F9FF';
      ctx.shadowBlur = 0;
      ctx.beginPath();
      ctx.arc(peakX, peakY, 1.8 * scale, 0, Math.PI * 2);
      ctx.fill();
    }

    // 5. 环形中心液态玻璃曲目核心
    const coreGrad = ctx.createRadialGradient(-20 * scale, -24 * scale, 10 * scale, 0, 0, baseR);
    coreGrad.addColorStop(0, 'rgba(30, 41, 92, 0.92)');
    coreGrad.addColorStop(0.75, 'rgba(13, 18, 46, 0.94)');
    coreGrad.addColorStop(1, 'rgba(8, 11, 30, 0.98)');
    ctx.fillStyle = coreGrad;
    ctx.beginPath();
    ctx.arc(0, 0, baseR, 0, Math.PI * 2);
    ctx.fill();

    ctx.strokeStyle = 'rgba(186, 230, 253, 0.65)';
    ctx.lineWidth = 1.8 * scale;
    ctx.stroke();

    // 盘内实时双层正弦波形
    ctx.save();
    ctx.beginPath();
    ctx.arc(0, 0, baseR - 6 * scale, 0, Math.PI * 2);
    ctx.clip();
    for (const layer of [0, 1]) {
      ctx.beginPath();
      for (let x = -baseR; x <= baseR; x += 4 * scale) {
        const nx = x / baseR;
        const env = Math.max(0, 1 - nx * nx);
        const yWave =
          Math.sin(nx * (layer === 0 ? 7.5 : 11.2) + sec * (layer === 0 ? 9.5 : -13.0)) *
          (14 + kick * 16) *
          scale *
          env *
          ampGain;
        if (x === -baseR) ctx.moveTo(x, yWave + 32 * scale);
        else ctx.lineTo(x, yWave + 32 * scale);
      }
      ctx.strokeStyle = layer === 0 ? 'rgba(56, 189, 248, 0.45)' : 'rgba(192, 132, 252, 0.35)';
      ctx.lineWidth = 1.6 * scale;
      ctx.stroke();
    }
    ctx.restore();

    // 中心曲目标题
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    ctx.font = `700 ${Math.round(13 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.fillStyle = '#7DD3FC';
    ctx.fillText('NOW PLAYING · 128 BPM', 0, -28 * scale);

    ctx.font = `800 ${Math.round(28 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.shadowColor = 'rgba(129, 140, 248, 0.8)';
    ctx.shadowBlur = 16 * scale;
    ctx.fillStyle = '#FFFFFF';
    ctx.fillText('星夜律动', 0, 2 * scale);

    ctx.shadowBlur = 0;
    ctx.font = `500 ${Math.round(13 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.fillStyle = '#C7D2FE';
    ctx.fillText('MOONLIGHT PULSE', 0, 30 * scale);
    ctx.restore();

    // 6. 底部对称 48 柱音频频谱（含倒影与悬浮顶帽）
    const specW = W * 0.78;
    const specLeft = (W - specW) * 0.5;
    const baseY = H * 0.845;
    const slotW = specW / BAR_COUNT;
    const barW = slotW * 0.62;
    const maxBarH = 128 * scale;

    // 基准微光地平线
    const groundG = ctx.createLinearGradient(specLeft, baseY, specLeft + specW, baseY);
    groundG.addColorStop(0, 'rgba(56,189,248,0)');
    groundG.addColorStop(0.5, 'rgba(186,230,253,0.55)');
    groundG.addColorStop(1, 'rgba(192,132,252,0)');
    ctx.strokeStyle = groundG;
    ctx.lineWidth = 1.4 * scale;
    ctx.beginPath();
    ctx.moveTo(specLeft, baseY);
    ctx.lineTo(specLeft + specW, baseY);
    ctx.stroke();

    for (let i = 0; i < BAR_COUNT; i += 1) {
      const distNorm = Math.abs(i - (BAR_COUNT - 1) / 2) / ((BAR_COUNT - 1) / 2);
      const energy = bandEnergy(distNorm, sec + 0.04) * ampGain;
      const bh = Math.max(4 * scale, energy * maxBarH);
      const bx = specLeft + i * slotW + (slotW - barW) * 0.5;
      const by = baseY - bh;

      // 主柱体渐变
      const bgGrad = ctx.createLinearGradient(bx, by, bx, baseY);
      bgGrad.addColorStop(0, '#F472B6');
      bgGrad.addColorStop(0.35, '#A78BFA');
      bgGrad.addColorStop(0.75, '#38BDF8');
      bgGrad.addColorStop(1, 'rgba(56, 189, 248, 0.25)');
      ctx.fillStyle = bgGrad;
      ctx.beginPath();
      ctx.roundRect(bx, by, barW, bh, [4 * scale, 4 * scale, 1 * scale, 1 * scale]);
      ctx.fill();

      // 悬浮亮白峰值顶帽
      ctx.fillStyle = '#F0F9FF';
      ctx.fillRect(bx, by - 5.5 * scale, barW, 2.6 * scale);

      // 下方柔和倒影
      const refH = bh * 0.34;
      const refGrad = ctx.createLinearGradient(bx, baseY + 2 * scale, bx, baseY + 2 * scale + refH);
      refGrad.addColorStop(0, 'rgba(56, 189, 248, 0.30)');
      refGrad.addColorStop(1, 'rgba(56, 189, 248, 0)');
      ctx.fillStyle = refGrad;
      ctx.fillRect(bx, baseY + 2 * scale, barW, refH);
    }

    // 7. 顶角 HUD 曲目状态卡 & 底部播放进度条
    const padX = 56 * scale;
    const padY = 40 * scale;
    ctx.save();
    ctx.font = `600 ${Math.round(15 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.fillStyle = '#38BDF8';
    ctx.beginPath();
    ctx.arc(padX + 6 * scale, padY, 4.5 * scale, 0, Math.PI * 2);
    ctx.fill();
    ctx.fillStyle = '#E2E8F0';
    ctx.fillText('LIVE SPECTRUM  ·  STEREO 48-BAND', padX + 20 * scale, padY);

    ctx.textAlign = 'right';
    const db = (-8.4 + kick * 6.2).toFixed(1);
    const mm = '00';
    const ss = String(Math.floor(sec)).padStart(2, '0');
    const cs = String(Math.floor((tMs % 1000) / 10)).padStart(2, '0');
    ctx.fillStyle = '#A5B4FC';
    ctx.fillText(`${mm}:${ss}.${cs}   |   ${db} dB`, W - padX, padY);
    ctx.restore();

    // 底部流光进度细条
    const progY = H - 30 * scale;
    ctx.fillStyle = 'rgba(148, 163, 184, 0.20)';
    ctx.beginPath();
    ctx.roundRect(specLeft, progY, specW, 3.5 * scale, 2 * scale);
    ctx.fill();
    const progGrad = ctx.createLinearGradient(specLeft, progY, specLeft + specW, progY);
    progGrad.addColorStop(0, '#38BDF8');
    progGrad.addColorStop(0.55, '#818CF8');
    progGrad.addColorStop(1, '#F472B6');
    ctx.fillStyle = progGrad;
    ctx.beginPath();
    ctx.roundRect(specLeft, progY, specW * p, 3.5 * scale, 2 * scale);
    ctx.fill();
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs, frame, total) => {
    driven = true;
    render(tMs, frame, total);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

const TEMPLATE_SPLIT_CHAPTER_CARD: &str = r####"<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="UTF-8" />
<title>斜切分屏章节卡</title>
<style>
  * { box-sizing: border-box; margin: 0; padding: 0; }
  html, body {
    width: 100%;
    height: 100%;
    overflow: hidden;
    background: #060916;
    font-family: "Microsoft YaHei", "PingFang SC", sans-serif;
  }
  canvas { display: block; width: 100vw; height: 100vh; }
</style>
</head>
<body>
<canvas id="stage"></canvas>
<script>
(() => {
  const canvas = document.getElementById('stage');
  const ctx = canvas.getContext('2d');
  const DURATION = 3000;

  function hash(n) {
    const x = Math.sin(n * 173.1 + 61.7) * 43758.5453123;
    return x - Math.floor(x);
  }
  const clamp01 = (v) => Math.max(0, Math.min(1, v));
  const easeOutExpo = (t) => (t >= 1 ? 1 : 1 - Math.pow(2, -10 * t));
  const easeInOutCubic = (t) => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);
  const easeOutBack = (t) => {
    const c1 = 1.70158;
    const c3 = c1 + 1;
    return 1 + c3 * Math.pow(t - 1, 3) + c1 * Math.pow(t - 1, 2);
  };

  const sparks = Array.from({ length: 18 }, (_, i) => ({
    u: hash(i * 5 + 1),
    drift: (hash(i * 5 + 2) - 0.5) * 90,
    size: 2.0 + hash(i * 5 + 3) * 4.2,
    speed: 0.6 + hash(i * 5 + 4) * 1.1,
    color: i % 2 === 0 ? '#E0F2FE' : '#C4B5FD',
  }));

  function render(tMs, frame) {
    const W = window.innerWidth || 1280;
    const H = window.innerHeight || 720;
    if (canvas.width !== W || canvas.height !== H) {
      canvas.width = W;
      canvas.height = H;
    }
    const sec = tMs / 1000;
    const scale = Math.min(W / 1280, H / 720);

    const bladeIn = easeOutExpo(clamp01(tMs / 640));
    const splitOpen = easeOutExpo(clamp01((tMs - 140) / 760));
    const outro = easeInOutCubic(clamp01((tMs - 2520) / 480));
    const vis = 1 - outro;

    // 斜切对角几何参数（右上向左下倾斜）
    const topX = W * 0.65;
    const botX = W * 0.47;
    const dx = botX - topX;
    const dy = H;
    const diagLen = Math.hypot(dx, dy);
    const ux = dx / diagLen;
    const uy = dy / diagLen;
    // 法向量（指向右侧）
    const nx = -uy;
    const ny = ux;

    // 基础深暗底色
    ctx.fillStyle = '#050814';
    ctx.fillRect(0, 0, W, H);

    // 1. 左侧深曜墨蓝分屏画幅
    const leftShift = (1 - splitOpen) * 42 * scale + outro * 36 * scale;
    ctx.save();
    ctx.translate(-nx * leftShift, -ny * leftShift);
    ctx.beginPath();
    ctx.moveTo(-60, -20);
    ctx.lineTo(topX, -20);
    ctx.lineTo(botX, H + 20);
    ctx.lineTo(-60, H + 20);
    ctx.closePath();
    const leftBg = ctx.createLinearGradient(0, 0, topX, H);
    leftBg.addColorStop(0, '#070C1F');
    leftBg.addColorStop(0.6, '#0E1533');
    leftBg.addColorStop(1, '#141B40');
    ctx.fillStyle = leftBg;
    ctx.fill();
    ctx.clip();

    // 编辑杂志细网格
    ctx.strokeStyle = 'rgba(148, 163, 184, 0.075)';
    ctx.lineWidth = 1;
    const grid = 48 * scale;
    for (let x = grid; x < topX + 40; x += grid) {
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, H);
      ctx.stroke();
    }
    for (let y = grid; y < H; y += grid) {
      ctx.beginPath();
      ctx.moveTo(0, y);
      ctx.lineTo(topX + 40, y);
      ctx.stroke();
    }

    // 巨幅杂志水印数字 "01"
    const wmP = easeOutExpo(clamp01((tMs - 260) / 860)) * vis;
    ctx.save();
    ctx.globalAlpha = 0.075 * wmP;
    ctx.font = `900 ${Math.round(330 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.fillStyle = '#E0E7FF';
    ctx.textAlign = 'left';
    ctx.textBaseline = 'alphabetic';
    ctx.fillText('01', 42 * scale - (1 - wmP) * 32 * scale, H * 0.86);
    ctx.restore();

    ctx.restore();

    // 2. 右侧冷月银紫几何分屏画幅
    const rightShift = (1 - splitOpen) * 42 * scale + outro * 36 * scale;
    ctx.save();
    ctx.translate(nx * rightShift, ny * rightShift);
    ctx.beginPath();
    ctx.moveTo(topX, -20);
    ctx.lineTo(W + 60, -20);
    ctx.lineTo(W + 60, H + 20);
    ctx.lineTo(botX, H + 20);
    ctx.closePath();
    const rightBg = ctx.createLinearGradient(botX, 0, W, H);
    rightBg.addColorStop(0, '#192248');
    rightBg.addColorStop(0.52, '#2B2457');
    rightBg.addColorStop(1, '#131838');
    ctx.fillStyle = rightBg;
    ctx.fill();
    ctx.clip();

    // 右侧错层斜切半透明几何叠片
    const shardShift = Math.sin(sec * 1.4) * 8 * scale;
    ctx.fillStyle = 'rgba(125, 211, 252, 0.085)';
    ctx.beginPath();
    ctx.moveTo(topX + 44 * scale + shardShift, 0);
    ctx.lineTo(topX + 210 * scale + shardShift, 0);
    ctx.lineTo(botX + 165 * scale + shardShift, H);
    ctx.lineTo(botX + 18 * scale + shardShift, H);
    ctx.closePath();
    ctx.fill();

    ctx.fillStyle = 'rgba(196, 181, 253, 0.08)';
    ctx.beginPath();
    ctx.moveTo(W - 210 * scale, 0);
    ctx.lineTo(W + 20, 0);
    ctx.lineTo(W + 20, H);
    ctx.lineTo(W - 320 * scale, H);
    ctx.closePath();
    ctx.fill();

    // 右侧精致天文月相准星图腾
    const emblemP = easeOutExpo(clamp01((tMs - 520) / 780)) * vis;
    const ex = W * 0.785;
    const ey = H * 0.40;
    ctx.save();
    ctx.translate(ex, ey);
    ctx.globalAlpha = emblemP;
    ctx.rotate(sec * 0.14);
    ctx.strokeStyle = 'rgba(224, 242, 254, 0.34)';
    ctx.lineWidth = 1.4 * scale;
    ctx.beginPath();
    ctx.arc(0, 0, 88 * scale, 0, Math.PI * 2);
    ctx.stroke();
    ctx.setLineDash([6 * scale, 8 * scale]);
    ctx.strokeStyle = 'rgba(196, 181, 253, 0.45)';
    ctx.beginPath();
    ctx.arc(0, 0, 62 * scale, 0, Math.PI * 2);
    ctx.stroke();
    ctx.setLineDash([]);
    // 十字标线
    ctx.strokeStyle = 'rgba(186, 230, 253, 0.42)';
    ctx.beginPath();
    ctx.moveTo(-108 * scale, 0);
    ctx.lineTo(108 * scale, 0);
    ctx.moveTo(0, -108 * scale);
    ctx.lineTo(0, 108 * scale);
    ctx.stroke();
    ctx.restore();

    // 右侧电影场记微信息卡
    const slateP = easeOutExpo(clamp01((tMs - 680) / 680)) * vis;
    if (slateP > 0.02) {
      const sx = W * 0.68;
      const sy = H * 0.62 + (1 - slateP) * 18 * scale;
      ctx.save();
      ctx.globalAlpha = slateP;
      ctx.fillStyle = 'rgba(10, 15, 36, 0.56)';
      ctx.strokeStyle = 'rgba(196, 181, 253, 0.40)';
      ctx.lineWidth = 1.2 * scale;
      ctx.beginPath();
      ctx.roundRect(sx, sy, 290 * scale, 118 * scale, 12 * scale);
      ctx.fill();
      ctx.stroke();

      ctx.textAlign = 'left';
      ctx.textBaseline = 'middle';
      ctx.font = `700 ${Math.round(13 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
      ctx.fillStyle = '#7DD3FC';
      ctx.fillText('SCENE 01A  ·  TAKE 04', sx + 22 * scale, sy + 28 * scale);

      ctx.font = `600 ${Math.round(16 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
      ctx.fillStyle = '#F8FAFC';
      ctx.fillText('35MM ANAMORPHIC', sx + 22 * scale, sy + 58 * scale);

      ctx.font = `500 ${Math.round(13 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
      ctx.fillStyle = '#C7D2FE';
      ctx.fillText('SHUTTER 180°  ·  ISO 400', sx + 22 * scale, sy + 88 * scale);
      ctx.restore();
    }

    ctx.restore();

    // 3. 对角线月银高光刀锋划开画面
    const bladeLen = diagLen * bladeIn;
    const tipX = topX + ux * bladeLen;
    const tipY = uy * bladeLen;
    const bladeGlowAlpha = (0.95 - 0.25 * clamp01((tMs - 700) / 900)) * vis;

    ctx.save();
    ctx.globalAlpha = bladeGlowAlpha;
    // 外层月紫冰蓝宽辉光
    ctx.strokeStyle = 'rgba(125, 211, 252, 0.45)';
    ctx.lineWidth = 16 * scale;
    ctx.shadowColor = '#7DD3FC';
    ctx.shadowBlur = 32 * scale;
    ctx.beginPath();
    ctx.moveTo(topX, 0);
    ctx.lineTo(tipX, tipY);
    ctx.stroke();

    // 炽白锋刃核心
    const bladeGrad = ctx.createLinearGradient(topX, 0, tipX, tipY);
    bladeGrad.addColorStop(0, 'rgba(224, 242, 254, 0.35)');
    bladeGrad.addColorStop(0.55, '#FFFFFF');
    bladeGrad.addColorStop(1, '#BAE6FD');
    ctx.strokeStyle = bladeGrad;
    ctx.lineWidth = 3.2 * scale;
    ctx.beginPath();
    ctx.moveTo(topX, 0);
    ctx.lineTo(tipX, tipY);
    ctx.stroke();

    // 刀锋切开瞬间飞溅星屑
    if (tMs < 1100) {
      const sparkFade = clamp01(1 - (tMs - 220) / 880);
      for (const sp of sparks) {
        if (sp.u > bladeIn) continue;
        const age = (bladeIn - sp.u) * sp.speed;
        const px = topX + ux * (sp.u * diagLen) + nx * sp.drift * scale * age;
        const py = uy * (sp.u * diagLen) + ny * sp.drift * scale * age;
        ctx.fillStyle = sp.color;
        ctx.globalAlpha = sparkFade * clamp01(1 - age * 1.4);
        ctx.beginPath();
        ctx.arc(px, py, sp.size * scale, 0, Math.PI * 2);
        ctx.fill();
      }
    }
    ctx.restore();

    // 4. 左侧杂志章节编号 + 中文大标题弹性落位
    const anchorX = 92 * scale;
    const tagP = easeOutExpo(clamp01((tMs - 300) / 560)) * vis;
    const titleRaw = clamp01((tMs - 440) / 720);
    const titleBounce = titleRaw > 0 ? easeOutBack(titleRaw) : 0;
    const subP = easeOutExpo(clamp01((tMs - 760) / 620)) * vis;

    // CHAPTER 01 胶囊标签
    ctx.save();
    ctx.globalAlpha = tagP;
    const tagY = H * 0.32;
    ctx.fillStyle = 'rgba(125, 211, 252, 0.16)';
    ctx.strokeStyle = 'rgba(186, 230, 253, 0.62)';
    ctx.lineWidth = 1.4 * scale;
    ctx.beginPath();
    ctx.roundRect(anchorX, tagY - 19 * scale, 186 * scale, 38 * scale, 999);
    ctx.fill();
    ctx.stroke();

    ctx.fillStyle = '#38BDF8';
    ctx.beginPath();
    ctx.arc(anchorX + 22 * scale, tagY, 4.5 * scale, 0, Math.PI * 2);
    ctx.fill();

    ctx.font = `700 ${Math.round(16 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.fillStyle = '#E0F2FE';
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.fillText('CHAPTER 01', anchorX + 38 * scale, tagY);

    // 胶囊右侧延伸银线
    const extW = 140 * scale * tagP;
    ctx.strokeStyle = 'rgba(196, 181, 253, 0.55)';
    ctx.lineWidth = 1.4 * scale;
    ctx.beginPath();
    ctx.moveTo(anchorX + 202 * scale, tagY);
    ctx.lineTo(anchorX + 202 * scale + extW, tagY);
    ctx.stroke();
    ctx.restore();

    // 中文大标题弹性落位（带裁剪揭示槽）
    ctx.save();
    const titleY = H * 0.47;
    ctx.globalAlpha = clamp01(titleRaw * 2.2) * vis;
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    const ty = titleY + (1 - titleBounce) * 52 * scale;
    ctx.font = `900 ${Math.round(78 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.shadowColor = 'rgba(129, 140, 248, 0.55)';
    ctx.shadowBlur = 22 * scale;
    const tGrad = ctx.createLinearGradient(anchorX, ty - 30 * scale, anchorX + 480 * scale, ty + 30 * scale);
    tGrad.addColorStop(0, '#FFFFFF');
    tGrad.addColorStop(0.6, '#E0F2FE');
    tGrad.addColorStop(1, '#DDD6FE');
    ctx.fillStyle = tGrad;
    ctx.fillText('序章 · 破晓星穹', anchorX, ty);
    ctx.restore();

    // 中英双语副标题
    ctx.save();
    ctx.globalAlpha = subP;
    ctx.textAlign = 'left';
    ctx.textBaseline = 'middle';
    ctx.font = `600 ${Math.round(20 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.fillStyle = '#A5B4FC';
    ctx.fillText('ACT I  —  DAWN OVER SILVER HORIZON', anchorX + (1 - subP) * 20 * scale, H * 0.585);

    ctx.font = `500 ${Math.round(17 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.fillStyle = 'rgba(226, 232, 240, 0.80)';
    ctx.fillText('第一幕 · 银辉初现的电影分镜序曲', anchorX + (1 - subP) * 24 * scale, H * 0.642);
    ctx.restore();

    // 5. 上下 35mm 胶片齿孔刻度 & 实时微动胶片时间码
    const fIdx = typeof frame === 'number' ? frame : Math.floor((tMs / 1000) * 30);
    const tcSec = String(Math.floor(fIdx / 30)).padStart(2, '0');
    const tcFrm = String(fIdx % 30).padStart(2, '0');

    ctx.save();
    ctx.globalAlpha = 0.78 * vis;
    // 顶部细标尺
    ctx.fillStyle = 'rgba(148, 163, 184, 0.25)';
    const tickSpacing = 28 * scale;
    const tickShift = ((sec * 24) % 28) * scale;
    for (let x = -tickSpacing + tickShift; x < W + tickSpacing; x += tickSpacing) {
      ctx.fillRect(x, 14 * scale, 10 * scale, 4 * scale);
      ctx.fillRect(x, H - 18 * scale, 10 * scale, 4 * scale);
    }

    ctx.font = `600 ${Math.round(15 * scale)}px "Microsoft YaHei", "PingFang SC", sans-serif`;
    ctx.textBaseline = 'middle';
    ctx.textAlign = 'left';
    ctx.fillStyle = '#CBD5E1';
    ctx.fillText(`TC 01:00:${tcSec}:${tcFrm}   ·   30.00 FPS`, 48 * scale, H - 46 * scale);

    ctx.textAlign = 'right';
    ctx.fillStyle = '#93C5FD';
    ctx.fillText('ML-5219  //  EDITORIAL SPLIT', W - 48 * scale, 44 * scale);
    ctx.restore();
  }

  let driven = false;
  window.__STUDIO_SEEK__ = (tMs, frame, total) => {
    driven = true;
    render(tMs, frame, total);
  };

  render(0);
  const start = performance.now();
  function loop(now) {
    if (driven) return;
    render((now - start) % DURATION);
    requestAnimationFrame(loop);
  }
  requestAnimationFrame(loop);
})();
</script>
</body>
</html>
"####;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_templates_are_complete_offline_and_valid() {
        let templates = builtin_templates();
        assert_eq!(templates.len(), 10);
        let expected_ids = [
            "moonlight-intro",
            "cyber-glitch-title",
            "glass-product-card",
            "kinetic-lyrics",
            "data-stream-chart",
            "starlight-transition",
            "butterfly-lower-third",
            "moonlight-credits",
            "neon-audio-spectrum",
            "split-chapter-card",
        ];
        for (tpl, expected_id) in templates.iter().zip(expected_ids) {
            assert_eq!(tpl.id, expected_id);
            assert!(!tpl.name.trim().is_empty());
            assert!(!tpl.category.trim().is_empty());
            assert!(!tpl.description.trim().is_empty());
            assert!(
                tpl.html.contains("__STUDIO_SEEK__"),
                "template {} must implement window.__STUDIO_SEEK__",
                tpl.id
            );
            assert!(
                tpl.html.contains("render(0)"),
                "template {} must render initial frame immediately on load",
                tpl.id
            );
            assert!(
                !tpl.html.contains("http://") && !tpl.html.contains("https://"),
                "template {} must not reference external network URLs",
                tpl.id
            );
            let is_transparent =
                tpl.id == "starlight-transition" || tpl.id == "butterfly-lower-third";
            let req = HtmlAnimationRenderRequest {
                title: Some(tpl.name.clone()),
                html: tpl.html.clone(),
                width: Some(tpl.width),
                height: Some(tpl.height),
                fps: Some(tpl.fps),
                duration_ms: Some(tpl.duration_ms),
                format: Some(if is_transparent { "webm" } else { "mp4" }.into()),
                transparent: is_transparent,
                attach_to_project_id: None,
            };
            req.validate()
                .unwrap_or_else(|err| panic!("template {} invalid: {}", tpl.id, err.message));
        }
        assert!(find_template("moonlight-intro").is_some());
        assert!(find_template("butterfly-lower-third").is_some());
        assert!(find_template("moonlight-credits").is_some());
        assert!(find_template("neon-audio-spectrum").is_some());
        assert!(find_template("split-chapter-card").is_some());
        assert!(find_template("nonexistent").is_none());
    }

    #[test]
    fn ensure_runtime_script_materializes_and_refreshes_stale_copy() {
        let dir = env::temp_dir().join(format!("studio-html-anim-script-{}", Uuid::new_v4()));
        let svc = HtmlAnimService::new(&dir);
        let script_path = svc.ensure_runtime_script().unwrap();
        assert!(script_path.is_file());
        assert_eq!(fs::read_to_string(&script_path).unwrap(), RENDER_SCRIPT_SOURCE);

        fs::write(&script_path, "// stale script").unwrap();
        let refreshed = svc.ensure_runtime_script().unwrap();
        assert_eq!(refreshed, script_path);
        assert_eq!(fs::read_to_string(&refreshed).unwrap(), RENDER_SCRIPT_SOURCE);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_and_result_json_lines_parse_cleanly() {
        assert_eq!(parse_progress_line(r#"{"progress":40}"#), Some(40));
        assert_eq!(parse_progress_line(r#"{"progress":140}"#), Some(100));
        assert_eq!(parse_progress_line("not json"), None);
        assert_eq!(
            parse_result_line(r#"{"ok":true,"out":"C:\\tmp\\a.mp4","frames":15}"#),
            Some((true, Some(15)))
        );
        assert_eq!(parse_result_line(r#"{"progress":20}"#), None);
    }

    #[test]
    fn capability_reports_unavailable_for_missing_explicit_binaries() {
        let dir = env::temp_dir().join(format!("studio-html-anim-cap-{}", Uuid::new_v4()));
        let svc = HtmlAnimService::with_config(
            &dir,
            HtmlAnimConfig {
                node_program: Some(dir.join("missing-node.exe")),
                browser_program: Some(dir.join("missing-edge.exe")),
                ffmpeg_program: Some(dir.join("missing-ffmpeg.exe")),
                timeout_ms: 10_000,
            },
        );
        let cap = svc.capability_status();
        assert!(!cap.available);
        assert!(cap.node_path.is_none());
        assert!(cap.browser_path.is_none());
        assert!(cap.ffmpeg_path.is_none());
        let reason = cap.reason.unwrap_or_default();
        assert!(reason.contains("Node.js"));
        assert!(reason.contains("Chromium/Edge"));
        assert!(reason.contains("FFmpeg"));
    }

    #[test]
    fn render_to_file_rejects_invalid_requests_before_spawning() {
        let dir = env::temp_dir().join(format!("studio-html-anim-val-{}", Uuid::new_v4()));
        let svc = HtmlAnimService::new(&dir);
        let bad_req = HtmlAnimationRenderRequest {
            title: None,
            html: "   ".into(),
            width: Some(641),
            height: Some(360),
            fps: Some(30),
            duration_ms: Some(1000),
            format: Some("mp4".into()),
            transparent: false,
            attach_to_project_id: None,
        };
        let err = svc
            .render_to_file(&bad_req, &dir.join("out.mp4"), |_| {})
            .unwrap_err();
        assert!(!err.is_empty());
    }
}
