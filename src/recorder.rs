use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSourceMode {
    PrimaryMonitor,
    SystemPicker,
}

impl CaptureSourceMode {
    pub fn label_ar(self) -> &'static str {
        match self {
            Self::PrimaryMonitor => "الشاشة الرئيسية (مباشر)",
            Self::SystemPicker => "اختيار نافذة أو شاشة",
        }
    }
}

#[derive(Debug, Clone)]
pub struct NativeRecordConfig {
    pub source: CaptureSourceMode,
    pub output_path: PathBuf,
    pub show_cursor: bool,
    pub show_border: bool,
}

pub struct NativeSession {
    pub output_path: PathBuf,
    pub stop_flag: Arc<AtomicBool>,
    pub pause_flag: Arc<AtomicBool>,
    pub error_slot: Arc<Mutex<Option<String>>>,
    pub done_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl NativeSession {
    pub fn set_paused(&self, paused: bool) {
        self.pause_flag.store(paused, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.pause_flag.load(Ordering::Relaxed)
    }

    pub fn is_done(&self) -> bool {
        self.done_flag.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.error_slot.lock().ok().and_then(|g| g.clone())
    }

    pub fn stop(mut self) -> PathBuf {
        self.pause_flag.store(false, Ordering::Relaxed);
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        self.output_path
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

pub fn build_output_path(dir: &Path) -> PathBuf {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    dir.join(format!("RecRS_{}.mp4", secs))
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

#[cfg(target_os = "windows")]
pub fn is_vk_down(vkey: i32) -> bool {
    extern "system" {
        fn GetAsyncKeyState(vkey: i32) -> i16;
    }
    unsafe { (GetAsyncKeyState(vkey) as u16 & 0x8000) != 0 }
}

#[cfg(not(target_os = "windows"))]
pub fn is_vk_down(_vkey: i32) -> bool {
    false
}

#[cfg(target_os = "windows")]
mod win_impl {
    use super::*;
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::encoder::{
        AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder,
    };
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::graphics_capture_picker::GraphicsCapturePicker;
    use windows_capture::monitor::Monitor;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };

    struct HandlerFlags {
        output_path: PathBuf,
        stop_flag: Arc<AtomicBool>,
        pause_flag: Arc<AtomicBool>,
    }

    struct CaptureHandler {
        encoder: Option<VideoEncoder>,
        output_path: PathBuf,
        stop_flag: Arc<AtomicBool>,
        pause_flag: Arc<AtomicBool>,
    }

    impl GraphicsCaptureApiHandler for CaptureHandler {
        type Flags = HandlerFlags;
        type Error = Box<dyn std::error::Error + Send + Sync>;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self {
                encoder: None,
                output_path: ctx.flags.output_path,
                stop_flag: ctx.flags.stop_flag,
                pause_flag: ctx.flags.pause_flag,
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            capture_control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            if self.stop_flag.load(Ordering::Relaxed) {
                if let Some(enc) = self.encoder.take() {
                    enc.finish()?;
                }
                capture_control.stop();
                return Ok(());
            }

            if self.pause_flag.load(Ordering::Relaxed) {
                return Ok(());
            }

            // Initialize hardware-accelerated Media Foundation H.264 encoder lazily on first frame
            if self.encoder.is_none() {
                let w = frame.width() & !1;
                let h = frame.height() & !1;
                let out_str = self.output_path.to_string_lossy().to_string();
                let enc = VideoEncoder::new(
                    VideoSettingsBuilder::new(w.max(2), h.max(2)),
                    AudioSettingsBuilder::default().disabled(true),
                    ContainerSettingsBuilder::default(),
                    &out_str,
                )?;
                self.encoder = Some(enc);
            }

            if let Some(enc) = self.encoder.as_mut() {
                enc.send_frame(frame)?;
            }
            Ok(())
        }

        fn on_closed(&mut self) -> Result<(), Self::Error> {
            if let Some(enc) = self.encoder.take() {
                let _ = enc.finish();
            }
            self.stop_flag.store(true, Ordering::Relaxed);
            Ok(())
        }
    }

    pub fn start_native(cfg: NativeRecordConfig) -> NativeSession {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let pause_flag = Arc::new(AtomicBool::new(false));
        let done_flag = Arc::new(AtomicBool::new(false));
        let error_slot = Arc::new(Mutex::new(None));

        let stop_c = stop_flag.clone();
        let pause_c = pause_flag.clone();
        let done_c = done_flag.clone();
        let err_c = error_slot.clone();
        let out_c = cfg.output_path.clone();

        let handle = thread::spawn(move || {
            let cursor = if cfg.show_cursor {
                CursorCaptureSettings::WithCursor
            } else {
                CursorCaptureSettings::WithoutCursor
            };
            let border = if cfg.show_border {
                DrawBorderSettings::Default
            } else {
                DrawBorderSettings::WithoutBorder
            };
            let flags = HandlerFlags {
                output_path: out_c,
                stop_flag: stop_c,
                pause_flag: pause_c,
            };

            let res: Result<(), String> = match cfg.source {
                CaptureSourceMode::PrimaryMonitor => match Monitor::primary() {
                    Ok(monitor) => {
                        let settings = Settings::new(
                            monitor,
                            cursor,
                            border,
                            SecondaryWindowSettings::Default,
                            MinimumUpdateIntervalSettings::Default,
                            DirtyRegionSettings::Default,
                            ColorFormat::Rgba8,
                            flags,
                        );
                        CaptureHandler::start(settings).map_err(|e| e.to_string())
                    }
                    Err(e) => Err(format!("تعذّر الوصول للشاشة الرئيسية: {}", e)),
                },
                CaptureSourceMode::SystemPicker => match GraphicsCapturePicker::pick_item() {
                    Ok(Some(item)) => {
                        let settings = Settings::new(
                            item,
                            cursor,
                            border,
                            SecondaryWindowSettings::Default,
                            MinimumUpdateIntervalSettings::Default,
                            DirtyRegionSettings::Default,
                            ColorFormat::Rgba8,
                            flags,
                        );
                        CaptureHandler::start(settings).map_err(|e| e.to_string())
                    }
                    Ok(None) => Err("تم إلغاء اختيار النافذة".into()),
                    Err(e) => Err(format!("خطأ في نافذة الاختيار: {}", e)),
                },
            };

            if let Err(msg) = res {
                if let Ok(mut g) = err_c.lock() {
                    *g = Some(msg);
                }
            }
            done_c.store(true, Ordering::Relaxed);
        });

        NativeSession {
            output_path: cfg.output_path,
            stop_flag,
            pause_flag,
            error_slot,
            done_flag,
            handle: Some(handle),
        }
    }
}

#[cfg(target_os = "windows")]
pub fn start_native_recording(cfg: NativeRecordConfig) -> NativeSession {
    win_impl::start_native(cfg)
}

#[cfg(not(target_os = "windows"))]
pub fn start_native_recording(cfg: NativeRecordConfig) -> NativeSession {
    NativeSession {
        output_path: cfg.output_path,
        stop_flag: Arc::new(AtomicBool::new(true)),
        pause_flag: Arc::new(AtomicBool::new(false)),
        error_slot: Arc::new(Mutex::new(Some("Native WGC capture requires Windows 10/11".into()))),
        done_flag: Arc::new(AtomicBool::new(true)),
        handle: None,
    }
}
