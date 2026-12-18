use rayon::prelude::*;
use serde::Deserialize;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use walkdir::WalkDir;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "mts", "m2ts",
    "3gp", "ogv", "vob", "asf",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HwAccel {
    Auto,
    Cpu,
    D3d11va,
    Cuda,
    Qsv,
    Dxva2,
    Vulkan,
}

impl HwAccel {
    pub const ALL: &'static [HwAccel] = &[
        HwAccel::Auto,
        HwAccel::Cpu,
        HwAccel::D3d11va,
        HwAccel::Cuda,
        HwAccel::Qsv,
        HwAccel::Dxva2,
        HwAccel::Vulkan,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HwAccel::Auto => "Automático (GPU/CPU)",
            HwAccel::Cpu => "CPU (Multi-thread)",
            HwAccel::D3d11va => "GPU - Direct3D 11",
            HwAccel::Cuda => "GPU - NVIDIA CUDA",
            HwAccel::Qsv => "GPU - Intel QSV",
            HwAccel::Dxva2 => "GPU - DirectX (DXVA2)",
            HwAccel::Vulkan => "GPU - Vulkan",
        }
    }

    pub fn ffmpeg_flag(self) -> Option<&'static str> {
        match self {
            HwAccel::Auto | HwAccel::Cpu => None,
            HwAccel::D3d11va => Some("d3d11va"),
            HwAccel::Cuda => Some("cuda"),
            HwAccel::Qsv => Some("qsv"),
            HwAccel::Dxva2 => Some("dxva2"),
            HwAccel::Vulkan => Some("vulkan"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct GpuDevice {
    pub index: usize,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoWeight {
    Light,
    Medium,
    Heavy,
}

impl VideoWeight {
    pub fn label(self) -> &'static str {
        match self {
            VideoWeight::Light => "Leve",
            VideoWeight::Medium => "Médio",
            VideoWeight::Heavy => "Pesado",
        }
    }
}

#[derive(Debug, Clone)]
pub struct VideoInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub bitrate: u64,
    pub file_size: u64,
    pub codec: String,
}

#[derive(Debug, Clone)]
pub struct ExtractResult {
    pub video_path: PathBuf,
    pub output_dir: PathBuf,
    pub frames_extracted: usize,
    pub elapsed: Duration,
    pub accel_used: HwAccel,
    pub accel_label: String,
    pub weight: VideoWeight,
}

#[derive(Debug, Clone)]
pub enum ProgressEvent {
    Log(String),
    VideoStarted {
        index: usize,
        total: usize,
        video_name: String,
    },
    VideoFinished {
        index: usize,
        total: usize,
        result: Result<ExtractResult, String>,
    },
    BatchCompleted {
        total: usize,
        succeeded: usize,
        failed: usize,
        cancelled: bool,
        elapsed: Duration,
    },
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    format: Option<FfprobeFormat>,
    streams: Option<Vec<FfprobeStream>>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    bit_rate: Option<String>,
    size: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    bit_rate: Option<String>,
    duration: Option<String>,
}

fn new_command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    cmd
}

pub fn is_supported_video(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            SUPPORTED_EXTENSIONS.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

pub fn collect_videos_in_folder(folder: &Path, recursive: bool) -> Vec<PathBuf> {
    let mut walker = WalkDir::new(folder);
    if !recursive {
        walker = walker.max_depth(1);
    }
    let mut videos: Vec<PathBuf> = walker
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file() && is_supported_video(e.path()))
        .map(|e| e.into_path())
        .collect();
    videos.sort();
    videos
}

pub fn find_ffmpeg_binaries() -> Option<(PathBuf, PathBuf)> {
    let mut candidate_dirs: Vec<PathBuf> = Vec::new();

    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(dir) = exe_path.parent() {
            candidate_dirs.push(dir.to_path_buf());
            candidate_dirs.push(dir.join("bin"));
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidate_dirs.push(cwd.clone());
        candidate_dirs.push(cwd.join("bin"));
    }

    for dir in candidate_dirs {
        let ffmpeg = dir.join("ffmpeg.exe");
        let ffprobe = dir.join("ffprobe.exe");
        if ffmpeg.is_file() && ffprobe.is_file() {
            return Some((ffmpeg, ffprobe));
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        let mut found_ffmpeg = None;
        let mut found_ffprobe = None;
        for dir in std::env::split_paths(&path_var) {
            if found_ffmpeg.is_none() {
                let p = dir.join("ffmpeg.exe");
                if p.is_file() {
                    found_ffmpeg = Some(p);
                }
            }
            if found_ffprobe.is_none() {
                let p = dir.join("ffprobe.exe");
                if p.is_file() {
                    found_ffprobe = Some(p);
                }
            }
            if found_ffmpeg.is_some() && found_ffprobe.is_some() {
                return Some((found_ffmpeg.unwrap(), found_ffprobe.unwrap()));
            }
        }
    }

    None
}

pub fn detect_gpus() -> Vec<GpuDevice> {
    #[cfg(windows)]
    {
        let output = new_command(Path::new("powershell.exe"))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Get-CimInstance Win32_VideoController | Select-Object -ExpandProperty Name",
            ])
            .output();

        if let Ok(out) = output {
            if out.status.success() {
                let stdout = String::from_utf8_lossy(&out.stdout);
                return stdout
                    .lines()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .enumerate()
                    .map(|(index, name)| GpuDevice {
                        index,
                        name: name.to_string(),
                    })
                    .collect();
            }
        }
    }
    Vec::new()
}

pub fn detect_hwaccels(ffmpeg: &Path) -> Vec<HwAccel> {
    let output = match new_command(ffmpeg)
        .args(["-hide_banner", "-hwaccels"])
        .output()
    {
        Ok(out) => out,
        Err(_) => return Vec::new(),
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut detected = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim().to_ascii_lowercase();
        match trimmed.as_str() {
            "d3d11va" => detected.push(HwAccel::D3d11va),
            "dxva2" => detected.push(HwAccel::Dxva2),
            "cuda" => detected.push(HwAccel::Cuda),
            "qsv" => detected.push(HwAccel::Qsv),
            "vulkan" => detected.push(HwAccel::Vulkan),
            _ => {}
        }
    }
    detected
}

pub fn probe_video_info(ffprobe: &Path, video: &Path) -> Result<VideoInfo, String> {
    let output = new_command(ffprobe)
        .args(["-v", "quiet", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(video)
        .output()
        .map_err(|e| format!("Falha ao executar ffprobe: {e}"))?;

    if !output.status.success() {
        return Err("ffprobe retornou erro ao analisar o vídeo".to_string());
    }

    let parsed: FfprobeOutput = serde_json::from_slice(&output.stdout)
        .map_err(|e| format!("Falha ao ler JSON do ffprobe: {e}"))?;

    let mut duration: Option<f64> = None;
    let mut bitrate: u64 = 0;
    let mut file_size: u64 = std::fs::metadata(video).map(|m| m.len()).unwrap_or(0);

    if let Some(fmt) = parsed.format {
        if let Some(dur_str) = fmt.duration {
            if let Ok(dur) = dur_str.parse::<f64>() {
                if dur.is_finite() && dur > 0.0 {
                    duration = Some(dur);
                }
            }
        }
        if let Some(br_str) = fmt.bit_rate {
            if let Ok(br) = br_str.parse::<u64>() {
                bitrate = br;
            }
        }
        if let Some(sz_str) = fmt.size {
            if let Ok(sz) = sz_str.parse::<u64>() {
                file_size = sz;
            }
        }
    }

    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut codec = String::new();

    if let Some(streams) = parsed.streams {
        for stream in streams {
            if stream.codec_type.as_deref() == Some("video") {
                width = stream.width.unwrap_or(0);
                height = stream.height.unwrap_or(0);
                codec = stream.codec_name.unwrap_or_default().to_ascii_lowercase();
                if bitrate == 0 {
                    if let Some(br_str) = stream.bit_rate {
                        if let Ok(br) = br_str.parse::<u64>() {
                            bitrate = br;
                        }
                    }
                }
                if duration.is_none() {
                    if let Some(dur_str) = stream.duration {
                        if let Ok(dur) = dur_str.parse::<f64>() {
                            if dur.is_finite() && dur > 0.0 {
                                duration = Some(dur);
                            }
                        }
                    }
                }
                break;
            }
        }
    }

    let duration = duration.ok_or_else(|| "Não foi possível determinar a duração do vídeo".to_string())?;
    Ok(VideoInfo {
        duration,
        width,
        height,
        bitrate,
        file_size,
        codec,
    })
}

pub fn classify_video_weight(info: &VideoInfo, frame_count: u32) -> VideoWeight {
    let pixels = info.width as u64 * info.height as u64;
    let dense_long = info.duration >= 1800.0 && (info.duration / frame_count.max(1) as f64) < 2.5;
    let heavy_codec_hd = matches!(info.codec.as_str(), "av1" | "prores" | "dnxhd") && info.height >= 1080;

    if pixels >= 3840 * 2160
        || info.height >= 2160
        || info.bitrate >= 25_000_000
        || info.file_size >= 1_500_000_000
        || heavy_codec_hd
        || dense_long
    {
        VideoWeight::Heavy
    } else if info.height >= 1080 || info.bitrate >= 8_000_000 || info.file_size >= 300_000_000 {
        VideoWeight::Medium
    } else {
        VideoWeight::Light
    }
}

pub fn sanitize_frame_prefix(raw: &str) -> String {
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();

    let mut collapsed = String::with_capacity(sanitized.len());
    let mut prev_sep = false;
    for c in sanitized.chars() {
        let is_sep = c == ' ' || c == '_';
        if is_sep {
            if !prev_sep && !collapsed.is_empty() {
                collapsed.push('_');
            }
            prev_sep = true;
        } else {
            collapsed.push(c);
            prev_sep = false;
        }
    }

    let trimmed = collapsed.trim_matches(|c| c == '_' || c == '.' || c == ' ');
    let truncated: String = trimmed.chars().take(40).collect();
    let final_name = truncated.trim_matches(|c| c == '_' || c == '.' || c == ' ');

    if final_name.is_empty() {
        "frame".to_string()
    } else {
        final_name.to_string()
    }
}

struct ResourceBudget {
    capacity: usize,
    state: Mutex<usize>,
    cvar: Condvar,
}

struct BudgetGuard<'a> {
    budget: &'a ResourceBudget,
    cost: usize,
}

impl<'a> Drop for BudgetGuard<'a> {
    fn drop(&mut self) {
        let mut used = self.budget.state.lock().unwrap();
        *used = used.saturating_sub(self.cost);
        self.budget.cvar.notify_all();
    }
}

impl ResourceBudget {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            state: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    fn acquire(&self, cost: usize) -> BudgetGuard<'_> {
        let cost = cost.clamp(1, self.capacity);
        let mut used = self.state.lock().unwrap();
        while *used + cost > self.capacity {
            used = self.cvar.wait(used).unwrap();
        }
        *used += cost;
        BudgetGuard { budget: self, cost }
    }
}

/// Shortens a video file stem to a safe, concise Windows folder name (max 32 chars).
pub fn shorten_video_name(stem: &str) -> String {
    let sanitized: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();

    let mut collapsed = String::with_capacity(sanitized.len());
    let mut prev_sep = false;
    for c in sanitized.chars() {
        let is_sep = c == ' ' || c == '_';
        if is_sep {
            if !prev_sep && !collapsed.is_empty() {
                collapsed.push('_');
            }
            prev_sep = true;
        } else {
            collapsed.push(c);
            prev_sep = false;
        }
    }

    let trimmed = collapsed.trim_matches(|c| c == '_' || c == '.' || c == ' ');
    let truncated: String = trimmed.chars().take(32).collect();
    let final_name = truncated.trim_matches(|c| c == '_' || c == '.' || c == ' ');

    if final_name.is_empty() {
        "video".to_string()
    } else {
        final_name.to_string()
    }
}

pub fn unique_output_subdir(
    base_dir: &Path,
    video_path: &Path,
    used_names: &mut HashSet<String>,
) -> PathBuf {
    let stem = video_path
        .file_stem()
        .and_then(OsStr::to_str)
        .unwrap_or("video");
    let short = shorten_video_name(stem);

    let mut candidate = short.clone();
    let mut suffix = 2usize;
    while used_names.contains(&candidate.to_ascii_lowercase())
        || base_dir.join(&candidate).exists()
    {
        candidate = format!("{short}_{suffix}");
        suffix += 1;
    }
    used_names.insert(candidate.to_ascii_lowercase());
    base_dir.join(candidate)
}

pub fn compute_evenly_spaced_timestamps(duration: f64, frame_count: u32) -> Vec<f64> {
    if frame_count == 0 || duration <= 0.0 {
        return Vec::new();
    }
    if frame_count == 1 {
        return vec![(duration / 2.0).max(0.0)];
    }
    let step = duration / frame_count as f64;
    (0..frame_count)
        .map(|i| ((i as f64 + 0.5) * step).min((duration - 0.001).max(0.0)))
        .collect()
}

fn count_jpg_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(OsStr::to_str)
                .map(|ext| ext.eq_ignore_ascii_case("jpg"))
                .unwrap_or(false)
        })
        .count()
}

fn clear_jpg_files(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension()
                .and_then(OsStr::to_str)
                .map(|ext| ext.eq_ignore_ascii_case("jpg"))
                .unwrap_or(false)
            {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

fn build_accel_chain(requested: HwAccel, detected: &[HwAccel]) -> Vec<HwAccel> {
    match requested {
        HwAccel::Cpu => vec![HwAccel::Cpu],
        HwAccel::Auto => {
            let preferred = [
                HwAccel::D3d11va,
                HwAccel::Dxva2,
                HwAccel::Cuda,
                HwAccel::Qsv,
                HwAccel::Vulkan,
            ];
            let mut chain: Vec<HwAccel> = preferred
                .into_iter()
                .filter(|a| detected.contains(a))
                .collect();
            chain.push(HwAccel::Cpu);
            chain
        }
        other => vec![other, HwAccel::Cpu],
    }
}

fn safe_ffmpeg_threads(weight: VideoWeight) -> usize {
    let cpus = num_cpus::get();
    match weight {
        VideoWeight::Heavy => cpus.saturating_sub(2).clamp(2, 8),
        VideoWeight::Medium => (cpus / 3).clamp(1, 4),
        VideoWeight::Light => (cpus / 4).clamp(1, 3),
    }
}

fn run_dense_pass(
    ffmpeg: &Path,
    video_path: &Path,
    output_dir: &Path,
    duration: f64,
    frame_count: u32,
    jpeg_quality: u8,
    frame_prefix: &str,
    ffmpeg_threads: usize,
    accel: HwAccel,
    gpu_device: Option<usize>,
) -> Result<usize, String> {
    clear_jpg_files(output_dir);

    let mut cmd = new_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if let Some(flag) = accel.ffmpeg_flag() {
        cmd.args(["-hwaccel", flag]);
        if let Some(dev) = gpu_device {
            cmd.args(["-hwaccel_device", &dev.to_string()]);
        }
    }
    let fps_filter = format!("fps={frame_count}/{duration:.6}");
    let out_pattern = output_dir.join(format!("{frame_prefix}_%04d.jpg"));

    cmd.args(["-threads", &ffmpeg_threads.to_string(), "-i"])
        .arg(video_path)
        .args(["-vf", &fps_filter, "-frames:v", &frame_count.to_string()])
        .args(["-q:v", &jpeg_quality.to_string(), "-y"])
        .arg(&out_pattern);

    let output = cmd
        .output()
        .map_err(|e| format!("Falha ao executar ffmpeg: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "FFmpeg falhou durante a extração".to_string()
        } else {
            err
        });
    }

    let count = count_jpg_files(output_dir);
    if count == 0 {
        return Err("Nenhum frame foi gerado pelo FFmpeg".to_string());
    }
    Ok(count)
}

fn run_sparse_parallel_seek(
    ffmpeg: &Path,
    video_path: &Path,
    output_dir: &Path,
    duration: f64,
    frame_count: u32,
    jpeg_quality: u8,
    frame_prefix: &str,
    weight: VideoWeight,
    accel: HwAccel,
    gpu_indices: &[usize],
    cancel: &AtomicBool,
) -> Result<usize, String> {
    clear_jpg_files(output_dir);
    let timestamps = compute_evenly_spaced_timestamps(duration, frame_count);

    let cpus = num_cpus::get();
    let seek_workers = match weight {
        VideoWeight::Heavy => (cpus / 2).clamp(2, 4),
        VideoWeight::Medium | VideoWeight::Light => 2,
    };

    let run_seeks = || -> Vec<String> {
        timestamps
            .par_iter()
            .enumerate()
            .filter_map(|(idx, &ts)| {
                if cancel.load(Ordering::Relaxed) {
                    return Some("Cancelado pelo usuário".to_string());
                }
                let out_file = output_dir.join(format!("{frame_prefix}_{:04}.jpg", idx + 1));
                let mut cmd = new_command(ffmpeg);
                cmd.args(["-hide_banner", "-loglevel", "error"]);
                if let Some(flag) = accel.ffmpeg_flag() {
                    cmd.args(["-hwaccel", flag]);
                    if !gpu_indices.is_empty() {
                        let dev = gpu_indices[idx % gpu_indices.len()];
                        cmd.args(["-hwaccel_device", &dev.to_string()]);
                    }
                }
                cmd.args(["-threads", "2", "-ss", &format!("{ts:.3}"), "-i"])
                    .arg(video_path)
                    .args(["-frames:v", "1", "-q:v", &jpeg_quality.to_string(), "-y"])
                    .arg(&out_file);

                match cmd.output() {
                    Ok(out) if out.status.success() => None,
                    Ok(out) => {
                        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        Some(if msg.is_empty() {
                            format!("Erro no frame {}", idx + 1)
                        } else {
                            msg
                        })
                    }
                    Err(e) => Some(format!("Falha ao executar ffmpeg: {e}")),
                }
            })
            .collect()
    };

    let errors = match rayon::ThreadPoolBuilder::new().num_threads(seek_workers).build() {
        Ok(pool) => pool.install(run_seeks),
        Err(_) => run_seeks(),
    };

    if cancel.load(Ordering::Relaxed) {
        return Err("Extração cancelada pelo usuário".to_string());
    }

    let count = count_jpg_files(output_dir);
    if count == 0 {
        return Err(errors
            .into_iter()
            .next()
            .unwrap_or_else(|| "Nenhum frame gerado".to_string()));
    }
    Ok(count)
}

pub fn extract_video_frames(
    ffmpeg: &Path,
    video_info: &VideoInfo,
    weight: VideoWeight,
    video_path: &Path,
    output_dir: &Path,
    frame_count: u32,
    jpeg_quality: u8,
    frame_prefix: &str,
    hwaccel: HwAccel,
    detected_hwaccels: &[HwAccel],
    gpu_indices: &[usize],
    cancel: &Arc<AtomicBool>,
) -> Result<ExtractResult, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Cancelado pelo usuário".to_string());
    }
    if frame_count == 0 {
        return Err("A quantidade de frames deve ser maior que zero".to_string());
    }

    let started = Instant::now();
    std::fs::create_dir_all(output_dir)
        .map_err(|e| format!("Não foi possível criar pasta de saída: {e}"))?;

    let duration = video_info.duration;
    let use_sparse_seek = frame_count == 1 || (duration / frame_count as f64) >= 2.5;
    let chain = build_accel_chain(hwaccel, detected_hwaccels);
    let ffmpeg_threads = safe_ffmpeg_threads(weight);

    let mut last_err = String::from("Erro desconhecido");
    for accel in chain {
        if cancel.load(Ordering::Relaxed) {
            return Err("Cancelado pelo usuário".to_string());
        }

        let gpu_attempts: Vec<&[usize]> = if accel.ffmpeg_flag().is_some() && !gpu_indices.is_empty() {
            vec![gpu_indices, &[]]
        } else {
            vec![&[]]
        };

        for active_gpus in gpu_attempts {
            let res = if use_sparse_seek {
                run_sparse_parallel_seek(
                    ffmpeg,
                    video_path,
                    output_dir,
                    duration,
                    frame_count,
                    jpeg_quality,
                    frame_prefix,
                    weight,
                    accel,
                    active_gpus,
                    cancel,
                )
            } else {
                run_dense_pass(
                    ffmpeg,
                    video_path,
                    output_dir,
                    duration,
                    frame_count,
                    jpeg_quality,
                    frame_prefix,
                    ffmpeg_threads,
                    accel,
                    active_gpus.first().copied(),
                )
            };

            match res {
                Ok(frames_extracted) => {
                    let accel_label = if accel.ffmpeg_flag().is_some() && !active_gpus.is_empty() {
                        if active_gpus.len() > 1 {
                            format!("{} [Multi-GPU: {} GPUs]", accel.label(), active_gpus.len())
                        } else {
                            format!("{} [GPU {}]", accel.label(), active_gpus[0])
                        }
                    } else {
                        accel.label().to_string()
                    };
                    return Ok(ExtractResult {
                        video_path: video_path.to_path_buf(),
                        output_dir: output_dir.to_path_buf(),
                        frames_extracted,
                        elapsed: started.elapsed(),
                        accel_used: accel,
                        accel_label,
                        weight,
                    });
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }
    }

    Err(last_err)
}

pub fn run_extraction_batch(
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    videos: Vec<PathBuf>,
    base_output_dir: PathBuf,
    frame_count: u32,
    jpeg_quality: u8,
    frame_prefix: String,
    hwaccel: HwAccel,
    detected_hwaccels: Vec<HwAccel>,
    multi_gpu: bool,
    gpus: Vec<GpuDevice>,
    parallel_videos: usize,
    auto_resource_control: bool,
    cancel: Arc<AtomicBool>,
    tx: Sender<ProgressEvent>,
) {
    let batch_start = Instant::now();
    let total = videos.len();
    let prefix = sanitize_frame_prefix(&frame_prefix);
    let all_gpu_indices: Vec<usize> = gpus.iter().map(|g| g.index).collect();
    let use_multi_gpu = multi_gpu && all_gpu_indices.len() > 1 && hwaccel != HwAccel::Cpu;

    let mut used_names = HashSet::new();
    let jobs: Vec<(usize, PathBuf, PathBuf)> = videos
        .into_iter()
        .enumerate()
        .map(|(idx, video)| {
            let out_dir = unique_output_subdir(&base_output_dir, &video, &mut used_names);
            (idx, video, out_dir)
        })
        .collect();

    let threads = parallel_videos.max(1).min(total.max(1));
    let budget = Arc::new(ResourceBudget::new(threads));
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build();

    let succeeded = std::sync::atomic::AtomicUsize::new(0);
    let failed = std::sync::atomic::AtomicUsize::new(0);

    let process_job = |(idx, video, out_dir): &(usize, PathBuf, PathBuf)| {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let video_name = video
            .file_name()
            .and_then(OsStr::to_str)
            .unwrap_or("vídeo")
            .to_string();

        let info = match probe_video_info(&ffprobe, video) {
            Ok(i) => i,
            Err(e) => {
                failed.fetch_add(1, Ordering::Relaxed);
                let _ = tx.send(ProgressEvent::Log(format!("[ERRO] {}: {}", video_name, e)));
                let _ = tx.send(ProgressEvent::VideoFinished {
                    index: *idx,
                    total,
                    result: Err(e),
                });
                return;
            }
        };

        let weight = classify_video_weight(&info, frame_count);
        let cost = if auto_resource_control {
            match weight {
                VideoWeight::Heavy => threads,
                VideoWeight::Medium => (threads / 2).max(1),
                VideoWeight::Light => 1,
            }
        } else {
            1
        };

        let _guard = budget.acquire(cost);
        if cancel.load(Ordering::Relaxed) {
            return;
        }

        let exec_mode = if cost >= threads && threads > 1 {
            "isolado"
        } else {
            "paralelo"
        };

        let _ = tx.send(ProgressEvent::VideoStarted {
            index: *idx,
            total,
            video_name: format!("{} [{} | {}]", video_name, weight.label(), exec_mode),
        });

        let assigned_gpus: Vec<usize> = if use_multi_gpu {
            if total == 1 || (auto_resource_control && weight == VideoWeight::Heavy) {
                all_gpu_indices.clone()
            } else {
                vec![all_gpu_indices[*idx % all_gpu_indices.len()]]
            }
        } else {
            Vec::new()
        };

        let result = extract_video_frames(
            &ffmpeg,
            &info,
            weight,
            video,
            out_dir,
            frame_count,
            jpeg_quality,
            &prefix,
            hwaccel,
            &detected_hwaccels,
            &assigned_gpus,
            &cancel,
        );

        match &result {
            Ok(r) => {
                succeeded.fetch_add(1, Ordering::Relaxed);
                let _ = tx.send(ProgressEvent::Log(format!(
                    "[OK] {} [{}] -> {} frames em {:.2}s ({}) | Pasta: {}",
                    video_name,
                    r.weight.label(),
                    r.frames_extracted,
                    r.elapsed.as_secs_f64(),
                    r.accel_label,
                    r.output_dir.display()
                )));
            }
            Err(e) => {
                failed.fetch_add(1, Ordering::Relaxed);
                let _ = tx.send(ProgressEvent::Log(format!("[ERRO] {}: {}", video_name, e)));
            }
        }

        let _ = tx.send(ProgressEvent::VideoFinished {
            index: *idx,
            total,
            result,
        });
    };

    match pool {
        Ok(p) => p.install(|| {
            jobs.par_iter().for_each(process_job);
        }),
        Err(_) => {
            jobs.iter().for_each(process_job);
        }
    }

    let _ = tx.send(ProgressEvent::BatchCompleted {
        total,
        succeeded: succeeded.load(Ordering::Relaxed),
        failed: failed.load(Ordering::Relaxed),
        cancelled: cancel.load(Ordering::Relaxed),
        elapsed: batch_start.elapsed(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shorten_video_name() {
        assert_eq!(
            shorten_video_name("Meu Vídeo Incrível 2026 - Parte 1 (Full HD)"),
            "Meu_Vídeo_Incrível_2026_-_Parte"
        );
        assert_eq!(shorten_video_name("a<b>c:d/e\\f|g?h*i"), "a_b_c_d_e_f_g_h_i");
        assert_eq!(shorten_video_name("   ...___   "), "video");
        assert!(shorten_video_name("nome_muito_longo_que_ultrapassa_trinta_e_dois_caracteres")
            .chars()
            .count()
            <= 32);
    }

    #[test]
    fn test_is_supported_video() {
        assert!(is_supported_video(Path::new("filme.MP4")));
        assert!(is_supported_video(Path::new("clip.mkv")));
        assert!(is_supported_video(Path::new("gravacao.mov")));
        assert!(!is_supported_video(Path::new("imagem.jpg")));
        assert!(!is_supported_video(Path::new("documento.txt")));
    }

    #[test]
    fn test_compute_evenly_spaced_timestamps() {
        let ts = compute_evenly_spaced_timestamps(60.0, 60);
        assert_eq!(ts.len(), 60);
        assert!((ts[0] - 0.5).abs() < 1e-6);
        assert!((ts[59] - 59.5).abs() < 1e-6);

        let single = compute_evenly_spaced_timestamps(10.0, 1);
        assert_eq!(single, vec![5.0]);
    }

    #[test]
    fn test_sanitize_frame_prefix() {
        assert_eq!(sanitize_frame_prefix(""), "frame");
        assert_eq!(sanitize_frame_prefix("   ...___   "), "frame");
        assert_eq!(sanitize_frame_prefix("cena:01/teste*"), "cena_01_teste");
        assert_eq!(sanitize_frame_prefix("meu_frame"), "meu_frame");
    }

    #[test]
    fn test_classify_video_weight() {
        let light = VideoInfo {
            duration: 60.0,
            width: 1280,
            height: 720,
            bitrate: 2_000_000,
            file_size: 15_000_000,
            codec: "h264".to_string(),
        };
        assert_eq!(classify_video_weight(&light, 60), VideoWeight::Light);

        let medium = VideoInfo {
            duration: 120.0,
            width: 1920,
            height: 1080,
            bitrate: 10_000_000,
            file_size: 150_000_000,
            codec: "h264".to_string(),
        };
        assert_eq!(classify_video_weight(&medium, 60), VideoWeight::Medium);

        let heavy = VideoInfo {
            duration: 60.0,
            width: 3840,
            height: 2160,
            bitrate: 45_000_000,
            file_size: 350_000_000,
            codec: "hevc".to_string(),
        };
        assert_eq!(classify_video_weight(&heavy, 60), VideoWeight::Heavy);
    }
}
