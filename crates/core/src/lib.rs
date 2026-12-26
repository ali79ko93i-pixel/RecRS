use anyhow::{bail, Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
mod win_ffi {
    #[repr(C)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    pub const PROCESS_SUSPEND_RESUME: u32 = 0x0800;

    extern "system" {
        pub fn GetAsyncKeyState(vkey: i32) -> i16;
        pub fn GetCursorPos(lp_point: *mut POINT) -> i32;
        pub fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> isize;
        pub fn CloseHandle(handle: isize) -> i32;
    }

    #[link(name = "ntdll")]
    extern "system" {
        pub fn NtSuspendProcess(process_handle: isize) -> i32;
        pub fn NtResumeProcess(process_handle: isize) -> i32;
    }
}

/// Returns true while the given Windows virtual key (e.g. VK_F9 = 0x78) is pressed.
pub fn is_vk_down(vkey: i32) -> bool {
    #[cfg(target_os = "windows")]
    {
        unsafe { (win_ffi::GetAsyncKeyState(vkey) as u16 & 0x8000) != 0 }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = vkey;
        false
    }
}

/// Returns the current screen cursor position (x, y) on Windows.
pub fn get_cursor_pos() -> Option<(i32, i32)> {
    #[cfg(target_os = "windows")]
    {
        let mut pt = win_ffi::POINT { x: 0, y: 0 };
        let ok = unsafe { win_ffi::GetCursorPos(&mut pt) };
        if ok != 0 {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyOption {
    F8,
    F9,
    F10,
    F11,
    F12,
}

impl HotkeyOption {
    pub const ALL: [HotkeyOption; 5] = [Self::F8, Self::F9, Self::F10, Self::F11, Self::F12];

    pub fn label(self) -> &'static str {
        match self {
            Self::F8 => "F8",
            Self::F9 => "F9",
            Self::F10 => "F10",
            Self::F11 => "F11",
            Self::F12 => "F12",
        }
    }

    pub fn vkey(self) -> i32 {
        match self {
            Self::F8 => 0x77,
            Self::F9 => 0x78,
            Self::F10 => 0x79,
            Self::F11 => 0x7A,
            Self::F12 => 0x7B,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    FullScreen,
    WindowTitle,
    Region,
}

impl CaptureMode {
    pub fn label_ar(self) -> &'static str {
        match self {
            Self::FullScreen => "كامل الشاشة",
            Self::WindowTitle => "نافذة محددة",
            Self::Region => "منطقة مخصصة",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncoder {
    Libx264,
    Nvenc,
    Amf,
    Qsv,
}

impl VideoEncoder {
    pub const ALL: [VideoEncoder; 4] = [Self::Libx264, Self::Nvenc, Self::Amf, Self::Qsv];

    pub fn label(self) -> &'static str {
        match self {
            Self::Libx264 => "CPU (libx264)",
            Self::Nvenc => "NVIDIA (NVENC)",
            Self::Amf => "AMD (AMF)",
            Self::Qsv => "Intel (QSV)",
        }
    }

    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Libx264 => "libx264",
            Self::Nvenc => "h264_nvenc",
            Self::Amf => "h264_amf",
            Self::Qsv => "h264_qsv",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QualityPreset {
    Light,
    Balanced,
    High,
    Ultra,
}

impl QualityPreset {
    pub const ALL: [QualityPreset; 4] = [Self::Light, Self::Balanced, Self::High, Self::Ultra];

    pub fn label_ar(self) -> &'static str {
        match self {
            Self::Light => "خفيف (حجم صغير)",
            Self::Balanced => "متوازن (موصى به)",
            Self::High => "جودة عالية",
            Self::Ultra => "فائق",
        }
    }

    pub fn crf(self) -> &'static str {
        match self {
            Self::Light => "28",
            Self::Balanced => "22",
            Self::High => "18",
            Self::Ultra => "14",
        }
    }

    pub fn x264_preset(self) -> &'static str {
        match self {
            Self::Light => "veryfast",
            Self::Balanced => "veryfast",
            Self::High => "fast",
            Self::Ultra => "ultrafast",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormat {
    Mp4,
    Mkv,
}

impl ContainerFormat {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordConfig {
    pub ffmpeg_path: PathBuf,
    pub mode: CaptureMode,
    pub window_title: String,
    pub region_x: u32,
    pub region_y: u32,
    pub region_w: u32,
    pub region_h: u32,
    pub fps: u32,
    pub encoder: VideoEncoder,
    pub quality: QualityPreset,
    pub format: ContainerFormat,
    pub record_cursor: bool,
    pub mic_device: Option<String>,
    pub system_audio_device: Option<String>,
    pub output_dir: PathBuf,
}

pub struct RecordingSession {
    child: Child,
    pub output_path: PathBuf,
    pub paused: bool,
}

impl RecordingSession {
    pub fn set_paused(&mut self, pause: bool) -> bool {
        if self.paused == pause {
            return true;
        }
        #[cfg(target_os = "windows")]
        {
            let pid = self.child.id();
            unsafe {
                let h = win_ffi::OpenProcess(win_ffi::PROCESS_SUSPEND_RESUME, 0, pid);
                if h != 0 {
                    let status = if pause {
                        win_ffi::NtSuspendProcess(h)
                    } else {
                        win_ffi::NtResumeProcess(h)
                    };
                    win_ffi::CloseHandle(h);
                    if status == 0 {
                        self.paused = pause;
                        return true;
                    }
                }
            }
            false
        }
        #[cfg(not(target_os = "windows"))]
        {
            self.paused = pause;
            true
        }
    }

    /// Gracefully stops FFmpeg by resuming if paused, then writing 'q\n' to stdin.
    pub fn stop(mut self) -> Result<PathBuf> {
        if self.paused {
            let _ = self.set_paused(false);
        }
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"q\n");
            let _ = stdin.flush();
        }
        for _ in 0..60 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return Ok(self.output_path);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        Ok(self.output_path)
    }

    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

pub fn default_videos_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        return PathBuf::from(profile).join("Videos").join("RecRS");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join("Videos").join("RecRS");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("RecRS")
}

/// Finds ffmpeg.exe next to the app, in PATH, or common Windows install locations.
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local = dir.join("ffmpeg.exe");
            if local.is_file() {
                return Some(local);
            }
            let local_unix = dir.join("ffmpeg");
            if local_unix.is_file() {
                return Some(local_unix);
            }
        }
    }

    let check_name = if cfg!(target_os = "windows") {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    let mut cmd = Command::new(check_name);
    cmd.arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);
    if cmd.status().map(|s| s.success()).unwrap_or(false) {
        return Some(PathBuf::from(check_name));
    }

    #[cfg(target_os = "windows")]
    {
        for candidate in [
            r"C:\ffmpeg\bin\ffmpeg.exe",
            r"C:\Program Files\ffmpeg\bin\ffmpeg.exe",
        ] {
            let p = PathBuf::from(candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

/// Lists DirectShow audio input devices on Windows using `ffmpeg -list_devices true`.
pub fn list_audio_devices(ffmpeg: &Path) -> Vec<String> {
    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stderr);
    let mut devices = Vec::new();
    for line in text.lines() {
        if line.contains("(audio)") {
            if let Some(first_q) = line.find('"') {
                if let Some(end_q) = line[first_q + 1..].find('"') {
                    let name = line[first_q + 1..first_q + 1 + end_q].trim();
                    if !name.is_empty() && !devices.iter().any(|d| d == name) {
                        devices.push(name.to_string());
                    }
                }
            }
        }
    }
    devices
}

pub fn build_output_path(dir: &Path, fmt: ContainerFormat) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dir.join(format!("RecRS_{}.{}", secs, fmt.ext()))
}

pub fn start_recording(cfg: &RecordConfig) -> Result<RecordingSession> {
    if !cfg.output_dir.exists() {
        fs::create_dir_all(&cfg.output_dir).context("تعذّر إنشاء مجلد الحفظ")?;
    }
    let output_path = build_output_path(&cfg.output_dir, cfg.format);

    let mut args: Vec<String> = vec!["-y".into()];

    // Input 0: Video (Windows gdigrab)
    args.push("-f".into());
    args.push("gdigrab".into());
    args.push("-framerate".into());
    args.push(cfg.fps.to_string());
    args.push("-draw_mouse".into());
    args.push(if cfg.record_cursor { "1" } else { "0" }.into());

    match cfg.mode {
        CaptureMode::FullScreen => {
            args.push("-i".into());
            args.push("desktop".into());
        }
        CaptureMode::WindowTitle => {
            let t = cfg.window_title.trim();
            if t.is_empty() {
                bail!("اكتب عنوان النافذة أولاً");
            }
            args.push("-i".into());
            args.push(format!("title={}", t));
        }
        CaptureMode::Region => {
            let w = (cfg.region_w.max(64) / 2) * 2;
            let h = (cfg.region_h.max(64) / 2) * 2;
            args.push("-offset_x".into());
            args.push(cfg.region_x.to_string());
            args.push("-offset_y".into());
            args.push(cfg.region_y.to_string());
            args.push("-video_size".into());
            args.push(format!("{}x{}", w, h));
            args.push("-i".into());
            args.push("desktop".into());
        }
    }

    // Optional audio inputs (mic and/or system loopback)
    let mic = cfg.mic_device.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let sys = cfg
        .system_audio_device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut audio_inputs = 0usize;
    if let Some(m) = mic {
        args.push("-f".into());
        args.push("dshow".into());
        args.push("-i".into());
        args.push(format!("audio={}", m));
        audio_inputs += 1;
    }
    if let Some(s) = sys {
        args.push("-f".into());
        args.push("dshow".into());
        args.push("-i".into());
        args.push(format!("audio={}", s));
        audio_inputs += 1;
    }

    // Video codec + pixel format
    args.push("-vf".into());
    args.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".into());
    args.push("-c:v".into());
    args.push(cfg.encoder.ffmpeg_name().into());
    args.push("-pix_fmt".into());
    args.push("yuv420p".into());

    match cfg.encoder {
        VideoEncoder::Libx264 => {
            args.push("-preset".into());
            args.push(cfg.quality.x264_preset().into());
            args.push("-crf".into());
            args.push(cfg.quality.crf().into());
        }
        VideoEncoder::Nvenc => {
            args.push("-preset".into());
            args.push("p4".into());
            args.push("-cq".into());
            args.push(cfg.quality.crf().into());
        }
        VideoEncoder::Amf => {
            args.push("-quality".into());
            args.push("speed".into());
        }
        VideoEncoder::Qsv => {
            args.push("-global_quality".into());
            args.push(cfg.quality.crf().into());
        }
    }

    if audio_inputs == 1 {
        args.push("-c:a".into());
        args.push("aac".into());
        args.push("-b:a".into());
        args.push("160k".into());
    } else if audio_inputs == 2 {
        // Mix mic + system audio into a single AAC track
        args.push("-filter_complex".into());
        args.push("[1:a][2:a]amix=inputs=2:duration=longest:dropout_transition=0[aout]".into());
        args.push("-map".into());
        args.push("0:v".into());
        args.push("-map".into());
        args.push("[aout]".into());
        args.push("-c:a".into());
        args.push("aac".into());
        args.push("-b:a".into());
        args.push("192k".into());
    }

    args.push(output_path.to_string_lossy().to_string());

    let mut cmd = Command::new(&cfg.ffmpeg_path);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let child = cmd.spawn().context("فشل تشغيل FFmpeg — تأكد من تثبيته ومساره")?;
    Ok(RecordingSession {
        child,
        output_path,
        paused: false,
    })
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.2} MB", b / MB)
    } else {
        format!("{:.1} KB", b / 1024.0)
    }
}

pub fn open_path(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = Command::new("xdg-open").arg(path).spawn();
    }
}

pub fn reveal_in_explorer(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = Command::new("explorer.exe")
            .arg(format!("/select,{}", path.to_string_lossy()))
            .spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(p) = path.parent() {
            let _ = Command::new("xdg-open").arg(p).spawn();
        }
    }
}
