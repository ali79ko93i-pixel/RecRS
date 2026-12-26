#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;

use eframe::egui::{self, vec2, Color32, RichText, Rounding, Stroke};
use rec_core::{
    default_videos_dir, find_ffmpeg, format_bytes, format_duration, get_cursor_pos, is_vk_down,
    list_audio_devices, open_path, reveal_in_explorer, start_recording, CaptureMode,
    ContainerFormat, HotkeyOption, QualityPreset, RecordConfig, RecordingSession, VideoEncoder,
};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};
use theme::{
    ar, card_frame, status_pill, ACCENT_AMBER, ACCENT_BLUE, ACCENT_CYAN, ACCENT_GREEN, ACCENT_RED,
    BG_CARD, BG_DEEP, BG_PANEL, BORDER, TEXT_MUTED, TEXT_PRIMARY,
};

const VK_F7: i32 = 0x76;

enum BgEvent {
    FolderPicked(PathBuf),
    FfmpegPicked(PathBuf),
    AudioDevices(Vec<String>),
    DialogClosed,
}

struct RecEntry {
    path: PathBuf,
    size: u64,
}

struct RecApp {
    ffmpeg_path: Option<PathBuf>,
    mode: CaptureMode,
    window_title: String,
    region_x: u32,
    region_y: u32,
    region_w: u32,
    region_h: u32,
    region_pick_p1: Option<(i32, i32)>,
    fps: u32,
    encoder: VideoEncoder,
    quality: QualityPreset,
    format: ContainerFormat,
    record_cursor: bool,
    record_mic: bool,
    record_system_audio: bool,
    audio_devices: Vec<String>,
    selected_mic: String,
    selected_sys_audio: String,
    hotkey_toggle: HotkeyOption,
    hotkey_pause: HotkeyOption,
    hotkeys_enabled: bool,
    prev_toggle_down: bool,
    prev_pause_down: bool,
    prev_f7_down: bool,
    auto_minimize: bool,
    output_dir: PathBuf,
    session: Option<RecordingSession>,
    elapsed_accum: Duration,
    segment_started: Option<Instant>,
    recent: Vec<RecEntry>,
    status: String,
    dialog_open: bool,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
}

impl Default for RecApp {
    fn default() -> Self {
        let (tx, rx) = channel();
        let ffmpeg_path = find_ffmpeg();
        let output_dir = default_videos_dir();
        let status = if ffmpeg_path.is_some() {
            "جاهز للتسجيل — اضغط (بدء التسجيل) أو F9".into()
        } else {
            "FFmpeg غير موجود — ثبّته بأمر winget أو اختر مساره يدوياً".into()
        };
        let mut app = Self {
            ffmpeg_path,
            mode: CaptureMode::FullScreen,
            window_title: String::new(),
            region_x: 0,
            region_y: 0,
            region_w: 1280,
            region_h: 720,
            region_pick_p1: None,
            fps: 60,
            encoder: VideoEncoder::Libx264,
            quality: QualityPreset::Balanced,
            format: ContainerFormat::Mp4,
            record_cursor: true,
            record_mic: false,
            record_system_audio: false,
            audio_devices: Vec::new(),
            selected_mic: String::new(),
            selected_sys_audio: String::new(),
            hotkey_toggle: HotkeyOption::F9,
            hotkey_pause: HotkeyOption::F10,
            hotkeys_enabled: true,
            prev_toggle_down: false,
            prev_pause_down: false,
            prev_f7_down: false,
            auto_minimize: true,
            output_dir,
            session: None,
            elapsed_accum: Duration::ZERO,
            segment_started: None,
            recent: Vec::new(),
            status,
            dialog_open: false,
            tx,
            rx,
        };
        app.refresh_recent();
        app
    }
}

impl RecApp {
    fn current_elapsed_secs(&self) -> u64 {
        let live = self
            .segment_started
            .map(|s| s.elapsed())
            .unwrap_or(Duration::ZERO);
        (self.elapsed_accum + live).as_secs()
    }

    fn refresh_recent(&mut self) {
        self.recent.clear();
        let Ok(rd) = fs::read_dir(&self.output_dir) else {
            return;
        };
        let mut items: Vec<(std::time::SystemTime, RecEntry)> = Vec::new();
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let ext = p
                .extension()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "mp4" | "mkv" | "webm") {
                continue;
            }
            if let Ok(m) = entry.metadata() {
                let ts = m.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                items.push((ts, RecEntry { path: p, size: m.len() }));
            }
        }
        items.sort_by(|a, b| b.0.cmp(&a.0));
        self.recent = items.into_iter().take(10).map(|(_, e)| e).collect();
    }

    fn pick_folder_async(&mut self, ctx: &egui::Context) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        thread::spawn(move || {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                let _ = tx.send(BgEvent::FolderPicked(dir));
            }
            let _ = tx.send(BgEvent::DialogClosed);
            ctx_c.request_repaint();
        });
    }

    fn pick_ffmpeg_async(&mut self, ctx: &egui::Context) {
        if self.dialog_open {
            return;
        }
        self.dialog_open = true;
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        thread::spawn(move || {
            if let Some(f) = rfd::FileDialog::new()
                .add_filter("FFmpeg", &["exe"])
                .pick_file()
            {
                let _ = tx.send(BgEvent::FfmpegPicked(f));
            }
            let _ = tx.send(BgEvent::DialogClosed);
            ctx_c.request_repaint();
        });
    }

    fn scan_audio_async(&mut self, ctx: &egui::Context) {
        let Some(ff) = self.ffmpeg_path.clone() else {
            self.status = "اختر/ثبّت FFmpeg أولاً لفحص أجهزة الصوت".into();
            return;
        };
        let tx = self.tx.clone();
        let ctx_c = ctx.clone();
        self.status = "جارٍ فحص أجهزة الصوت (ميكروفون / صوت النظام)...".into();
        thread::spawn(move || {
            let devs = list_audio_devices(&ff);
            let _ = tx.send(BgEvent::AudioDevices(devs));
            ctx_c.request_repaint();
        });
    }

    fn poll_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                BgEvent::DialogClosed => self.dialog_open = false,
                BgEvent::FolderPicked(dir) => {
                    self.output_dir = dir;
                    self.refresh_recent();
                    self.status = "تم تغيير مجلد الحفظ".into();
                }
                BgEvent::FfmpegPicked(f) => {
                    self.ffmpeg_path = Some(f);
                    self.status = "تم تحديد FFmpeg بنجاح — جاهز للتسجيل!".into();
                }
                BgEvent::AudioDevices(devs) => {
                    if !devs.is_empty() {
                        if self.selected_mic.is_empty() {
                            self.selected_mic = devs[0].clone();
                        }
                        if self.selected_sys_audio.is_empty() {
                            // Prefer Stereo Mix / virtual-audio-capturer / VB-Cable if present
                            let sys_guess = devs.iter().find(|d| {
                                let l = d.to_lowercase();
                                l.contains("stereo mix")
                                    || l.contains("virtual")
                                    || l.contains("cable")
                                    || l.contains("loopback")
                                    || l.contains("mix")
                            });
                            self.selected_sys_audio =
                                sys_guess.cloned().unwrap_or_else(|| devs[0].clone());
                        }
                        self.status = format!("تم العثور على {} جهاز صوت", devs.len());
                    } else {
                        self.status = "لم يتم العثور على أجهزة DirectShow".into();
                    }
                    self.audio_devices = devs;
                }
            }
        }
    }

    fn toggle_pause(&mut self) {
        let Some(sess) = &mut self.session else {
            return;
        };
        if sess.paused {
            if sess.set_paused(false) {
                self.segment_started = Some(Instant::now());
                self.status = "تم استئناف التسجيل".into();
            }
        } else if sess.set_paused(true) {
            if let Some(st) = self.segment_started.take() {
                self.elapsed_accum += st.elapsed();
            }
            self.status = "تم الإيقاف المؤقت — اضغط استئناف أو F10 للمتابعة".into();
        }
    }

    fn toggle_record(&mut self, ctx: &egui::Context) {
        if let Some(session) = self.session.take() {
            self.elapsed_accum = Duration::ZERO;
            self.segment_started = None;
            self.status = "جارٍ إغلاق وحفظ الفيديو بشكل آمن...".into();
            match session.stop() {
                Ok(p) => {
                    self.status = format!(
                        "تم الحفظ بنجاح: {}",
                        p.file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default()
                    );
                }
                Err(e) => self.status = format!("خطأ عند الإيقاف: {}", e),
            }
            self.refresh_recent();
            return;
        }

        let Some(ffmpeg_path) = self.ffmpeg_path.clone() else {
            self.status = "FFmpeg غير موجود — اضغط (تحديد ffmpeg.exe) أو ثبّته بـ winget".into();
            return;
        };

        let cfg = RecordConfig {
            ffmpeg_path,
            mode: self.mode,
            window_title: self.window_title.clone(),
            region_x: self.region_x,
            region_y: self.region_y,
            region_w: self.region_w,
            region_h: self.region_h,
            fps: self.fps,
            encoder: self.encoder,
            quality: self.quality,
            format: self.format,
            record_cursor: self.record_cursor,
            mic_device: if self.record_mic && !self.selected_mic.trim().is_empty() {
                Some(self.selected_mic.clone())
            } else {
                None
            },
            system_audio_device: if self.record_system_audio
                && !self.selected_sys_audio.trim().is_empty()
            {
                Some(self.selected_sys_audio.clone())
            } else {
                None
            },
            output_dir: self.output_dir.clone(),
        };

        match start_recording(&cfg) {
            Ok(session) => {
                self.session = Some(session);
                self.elapsed_accum = Duration::ZERO;
                self.segment_started = Some(Instant::now());
                self.status = format!(
                    "جارٍ التسجيل... ({} للإيقاف | {} للإيقاف المؤقت)",
                    self.hotkey_toggle.label(),
                    self.hotkey_pause.label()
                );
                if self.auto_minimize {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
            }
            Err(e) => {
                self.status = format!("فشل بدء التسجيل: {}", e);
            }
        }
    }

    fn poll_global_hotkeys(&mut self, ctx: &egui::Context) {
        if !self.hotkeys_enabled {
            return;
        }
        let toggle_down = is_vk_down(self.hotkey_toggle.vkey());
        if toggle_down && !self.prev_toggle_down {
            self.toggle_record(ctx);
        }
        self.prev_toggle_down = toggle_down;

        let pause_down = is_vk_down(self.hotkey_pause.vkey());
        if pause_down && !self.prev_pause_down && self.session.is_some() {
            self.toggle_pause();
        }
        self.prev_pause_down = pause_down;

        // F7 two-corner region picker
        let f7_down = is_vk_down(VK_F7);
        if f7_down && !self.prev_f7_down && self.mode == CaptureMode::Region {
            if let Some((cx, cy)) = get_cursor_pos() {
                if let Some((x1, y1)) = self.region_pick_p1.take() {
                    let rx = x1.min(cx).max(0) as u32;
                    let ry = y1.min(cy).max(0) as u32;
                    let rw = (x1 - cx).unsigned_abs().max(64);
                    let rh = (y1 - cy).unsigned_abs().max(64);
                    self.region_x = rx;
                    self.region_y = ry;
                    self.region_w = (rw / 2) * 2;
                    self.region_h = (rh / 2) * 2;
                    self.status = format!(
                        "تم تحديد المنطقة: X={} Y={} W={} H={}",
                        self.region_x, self.region_y, self.region_w, self.region_h
                    );
                } else {
                    self.region_pick_p1 = Some((cx, cy));
                    self.status = format!(
                        "الزاوية الأولى ({}, {}) — حرّك الماوس للزاوية المقابلة واضغط F7",
                        cx, cy
                    );
                }
            }
        }
        self.prev_f7_down = f7_down;
    }
}

impl eframe::App for RecApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();
        self.poll_global_hotkeys(ctx);

        // Check if FFmpeg exited unexpectedly
        let mut crashed = false;
        if let Some(sess) = &mut self.session {
            if !sess.paused && !sess.is_running() {
                crashed = true;
            }
        }
        if crashed {
            self.session = None;
            self.elapsed_accum = Duration::ZERO;
            self.segment_started = None;
            self.status = "توقف التسجيل (تحقق من اختيار الكرت أو جهاز الصوت أو عنوان النافذة)".into();
            self.refresh_recent();
        }

        let is_recording = self.session.is_some();
        let is_paused = self.session.as_ref().map(|s| s.paused).unwrap_or(false);

        // Keep polling smoothly for global hotkeys and live timer
        if is_recording || self.hotkeys_enabled {
            ctx.request_repaint_after(Duration::from_millis(80));
        }

        // Top header
        egui::TopBottomPanel::top("top")
            .frame(egui::Frame::none().fill(BG_PANEL).inner_margin(egui::Margin::symmetric(14.0, 10.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("RecRS")
                            .size(20.0)
                            .strong()
                            .color(ACCENT_CYAN),
                    );
                    status_pill(ui, "v1.2", ACCENT_BLUE);

                    if let Some(ff) = &self.ffmpeg_path {
                        status_pill(ui, "FFmpeg جاهز", ACCENT_GREEN);
                        ui.label(
                            RichText::new(ff.to_string_lossy())
                                .size(11.0)
                                .color(TEXT_MUTED),
                        );
                    } else {
                        status_pill(ui, "FFmpeg غير موجود", ACCENT_RED);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(ar("إعادة فحص FFmpeg")).clicked() {
                            self.ffmpeg_path = find_ffmpeg();
                            if self.ffmpeg_path.is_some() {
                                self.status = "تم العثور على FFmpeg — جاهز للتسجيل!".into();
                            }
                        }
                        if ui
                            .add_enabled(!self.dialog_open, egui::Button::new(ar("تحديد ffmpeg.exe")))
                            .clicked()
                        {
                            self.pick_ffmpeg_async(ctx);
                        }
                    });
                });
            });

        // Status bar
        egui::TopBottomPanel::bottom("bottom")
            .frame(egui::Frame::none().fill(BG_PANEL).inner_margin(egui::Margin::symmetric(14.0, 6.0)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(ar(&self.status)).size(12.0).color(TEXT_MUTED));
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_DEEP).inner_margin(egui::Margin::same(14.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.ffmpeg_path.is_none() {
                        card_frame().show(ui, |ui| {
                            ui.label(
                                RichText::new(ar("تثبيت FFmpeg (مرة واحدة فقط)"))
                                    .size(14.0)
                                    .strong()
                                    .color(ACCENT_AMBER),
                            );
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("winget install Gyan.FFmpeg")
                                        .monospace()
                                        .color(ACCENT_CYAN),
                                );
                                if ui.button(ar("نسخ الأمر")).clicked() {
                                    ui.ctx().copy_text("winget install Gyan.FFmpeg".into());
                                    self.status = "تم نسخ الأمر — الصقه في PowerShell ثم اضغط إعادة فحص".into();
                                }
                            });
                        });
                        ui.add_space(10.0);
                    }

                    // Main record control hero card
                    egui::Frame::none()
                        .fill(BG_CARD)
                        .stroke(Stroke::new(
                            if is_recording { 2.0 } else { 1.0 },
                            if is_paused {
                                ACCENT_AMBER
                            } else if is_recording {
                                ACCENT_RED
                            } else {
                                BORDER
                            },
                        ))
                        .rounding(Rounding::same(12.0))
                        .inner_margin(egui::Margin::same(16.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let elapsed = self.current_elapsed_secs();
                                let dot_col = if is_paused {
                                    ACCENT_AMBER
                                } else if is_recording {
                                    ACCENT_RED
                                } else {
                                    TEXT_MUTED
                                };
                                let (rect, _) = ui.allocate_exact_size(vec2(14.0, 14.0), egui::Sense::hover());
                                ui.painter().circle_filled(rect.center(), 6.0, dot_col);
                                ui.label(
                                    RichText::new(format_duration(elapsed))
                                        .monospace()
                                        .size(28.0)
                                        .strong()
                                        .color(if is_paused {
                                            ACCENT_AMBER
                                        } else if is_recording {
                                            ACCENT_RED
                                        } else {
                                            TEXT_PRIMARY
                                        }),
                                );
                                if is_paused {
                                    status_pill(ui, "موقوف مؤقتاً", ACCENT_AMBER);
                                }

                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    let btn_text = if is_recording {
                                        "إيقاف وحفظ"
                                    } else {
                                        "بدء التسجيل"
                                    };
                                    let btn_fill = if is_recording { ACCENT_RED } else { ACCENT_BLUE };
                                    let btn = egui::Button::new(
                                        RichText::new(ar(btn_text))
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(btn_fill)
                                    .min_size(vec2(160.0, 42.0))
                                    .rounding(Rounding::same(8.0));
                                    if ui.add(btn).clicked() {
                                        self.toggle_record(ctx);
                                    }

                                    if is_recording {
                                        let p_label = if is_paused { "استئناف" } else { "إيقاف مؤقت" };
                                        let p_fill = if is_paused { ACCENT_GREEN } else { ACCENT_AMBER };
                                        let pbtn = egui::Button::new(
                                            RichText::new(ar(p_label))
                                                .size(14.0)
                                                .strong()
                                                .color(Color32::BLACK),
                                        )
                                        .fill(p_fill)
                                        .min_size(vec2(130.0, 42.0))
                                        .rounding(Rounding::same(8.0));
                                        if ui.add(pbtn).clicked() {
                                            self.toggle_pause();
                                        }
                                    }
                                });
                            });
                        });

                    ui.add_space(10.0);

                    // Recording Settings Card
                    card_frame().show(ui, |ui| {
                        ui.label(
                            RichText::new(ar("إعدادات التسجيل والاختصارات"))
                                .size(15.0)
                                .strong()
                                .color(ACCENT_CYAN),
                        );
                        ui.add_space(8.0);

                        // Capture mode
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(ar("وضع الالتقاط:")).color(TEXT_MUTED));
                            for m in [
                                CaptureMode::FullScreen,
                                CaptureMode::WindowTitle,
                                CaptureMode::Region,
                            ] {
                                ui.selectable_value(&mut self.mode, m, ar(m.label_ar()));
                            }
                        });

                        if self.mode == CaptureMode::WindowTitle {
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(ar("عنوان النافذة:")).color(TEXT_MUTED));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.window_title)
                                        .desired_width(280.0)
                                        .hint_text(ar("مثال: Hollow Knight")),
                                );
                            });
                        } else if self.mode == CaptureMode::Region {
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.label("X:");
                                ui.add(egui::DragValue::new(&mut self.region_x).range(0..=7680));
                                ui.label("Y:");
                                ui.add(egui::DragValue::new(&mut self.region_y).range(0..=4320));
                                ui.label("W:");
                                ui.add(egui::DragValue::new(&mut self.region_w).range(64..=7680));
                                ui.label("H:");
                                ui.add(egui::DragValue::new(&mut self.region_h).range(64..=4320));
                                status_pill(ui, "F7 لتحديد الزاويتين بالماوس", ACCENT_CYAN);
                            });
                        }

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(ar("الإطارات (FPS):")).color(TEXT_MUTED));
                            for f in [24u32, 30, 60] {
                                ui.selectable_value(&mut self.fps, f, format!("{} FPS", f));
                            }
                            ui.separator();
                            ui.label(RichText::new(ar("الصيغة:")).color(TEXT_MUTED));
                            ui.selectable_value(&mut self.format, ContainerFormat::Mp4, "MP4");
                            ui.selectable_value(&mut self.format, ContainerFormat::Mkv, "MKV");
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(ar("المُشفّر:")).color(TEXT_MUTED));
                            egui::ComboBox::from_id_salt("enc_box")
                                .selected_text(self.encoder.label())
                                .show_ui(ui, |ui| {
                                    for e in VideoEncoder::ALL {
                                        ui.selectable_value(&mut self.encoder, e, e.label());
                                    }
                                });
                            ui.separator();
                            ui.label(RichText::new(ar("الجودة:")).color(TEXT_MUTED));
                            egui::ComboBox::from_id_salt("qual_box")
                                .selected_text(ar(self.quality.label_ar()))
                                .show_ui(ui, |ui| {
                                    for q in QualityPreset::ALL {
                                        ui.selectable_value(&mut self.quality, q, ar(q.label_ar()));
                                    }
                                });
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.hotkeys_enabled, ar("اختصارات عالمية (داخل الألعاب):"));
                            ui.label(RichText::new(ar("بدء/إيقاف:")).color(TEXT_MUTED));
                            egui::ComboBox::from_id_salt("hk_toggle")
                                .selected_text(self.hotkey_toggle.label())
                                .width(64.0)
                                .show_ui(ui, |ui| {
                                    for k in HotkeyOption::ALL {
                                        ui.selectable_value(&mut self.hotkey_toggle, k, k.label());
                                    }
                                });
                            ui.label(RichText::new(ar("إيقاف مؤقت:")).color(TEXT_MUTED));
                            egui::ComboBox::from_id_salt("hk_pause")
                                .selected_text(self.hotkey_pause.label())
                                .width(64.0)
                                .show_ui(ui, |ui| {
                                    for k in HotkeyOption::ALL {
                                        ui.selectable_value(&mut self.hotkey_pause, k, k.label());
                                    }
                                });
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.record_cursor, ar("إظهار مؤشر الماوس"));
                            ui.checkbox(&mut self.auto_minimize, ar("تصغير النافذة تلقائياً عند البدء"));
                        });

                        // Audio section (Mic + System/Game Audio)
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.record_mic, ar("تسجيل الميكروفون"));
                            ui.checkbox(&mut self.record_system_audio, ar("تسجيل صوت النظام / اللعبة"));
                            if (self.record_mic || self.record_system_audio)
                                && ui.button(ar("فحص أجهزة الصوت")).clicked()
                            {
                                self.scan_audio_async(ctx);
                            }
                        });
                        if self.record_mic {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(ar("الميكروفون:")).color(TEXT_MUTED));
                                if !self.audio_devices.is_empty() {
                                    egui::ComboBox::from_id_salt("mic_box")
                                        .selected_text(&self.selected_mic)
                                        .show_ui(ui, |ui| {
                                            for d in &self.audio_devices {
                                                ui.selectable_value(&mut self.selected_mic, d.clone(), d);
                                            }
                                        });
                                } else {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.selected_mic)
                                            .desired_width(260.0)
                                            .hint_text(ar("اضغط فحص أجهزة الصوت")),
                                    );
                                }
                            });
                        }
                        if self.record_system_audio {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(ar("صوت النظام:")).color(TEXT_MUTED));
                                if !self.audio_devices.is_empty() {
                                    egui::ComboBox::from_id_salt("sys_box")
                                        .selected_text(&self.selected_sys_audio)
                                        .show_ui(ui, |ui| {
                                            for d in &self.audio_devices {
                                                ui.selectable_value(&mut self.selected_sys_audio, d.clone(), d);
                                            }
                                        });
                                } else {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.selected_sys_audio)
                                            .desired_width(260.0)
                                            .hint_text(ar("Stereo Mix / virtual-audio-capturer")),
                                    );
                                }
                            });
                            ui.label(
                                RichText::new(ar("تلميح: فعّل Stereo Mix في إعدادات الصوت بويندوز أو ثبّت virtual-audio-capturer."))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            );
                        }

                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(ar("مجلد الحفظ:")).color(TEXT_MUTED));
                            ui.label(
                                RichText::new(self.output_dir.to_string_lossy())
                                    .size(12.0)
                                    .color(TEXT_PRIMARY),
                            );
                            if ui
                                .add_enabled(!self.dialog_open, egui::Button::new(ar("تغيير")))
                                .clicked()
                            {
                                self.pick_folder_async(ctx);
                            }
                            if ui.button(ar("فتح المجلد")).clicked() {
                                let _ = fs::create_dir_all(&self.output_dir);
                                open_path(&self.output_dir);
                            }
                        });
                    });

                    ui.add_space(10.0);

                    // Recent recordings list
                    card_frame().show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(ar("التسجيلات الأخيرة"))
                                    .size(15.0)
                                    .strong()
                                    .color(ACCENT_GREEN),
                            );
                            if ui.small_button(ar("تحديث")).clicked() {
                                self.refresh_recent();
                            }
                        });
                        ui.add_space(6.0);
                        if self.recent.is_empty() {
                            ui.label(RichText::new(ar("لا توجد تسجيلات بعد.")).color(TEXT_MUTED));
                        } else {
                            for item in &self.recent {
                                ui.horizontal(|ui| {
                                    let name = item
                                        .path
                                        .file_name()
                                        .map(|s| s.to_string_lossy().to_string())
                                        .unwrap_or_default();
                                    ui.label(RichText::new(&name).color(TEXT_PRIMARY));
                                    status_pill(ui, &format_bytes(item.size), ACCENT_CYAN);
                                    if ui.small_button(ar("تشغيل")).clicked() {
                                        open_path(&item.path);
                                    }
                                    if ui.small_button(ar("المجلد")).clicked() {
                                        reveal_in_explorer(&item.path);
                                    }
                                });
                            }
                        }
                    });
                });
            });
    }
}

fn load_app_icon() -> Option<egui::IconData> {
    let png_bytes = include_bytes!("../assets/icon_64.png");
    let img = image::load_from_memory(png_bytes).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("RecRS v1.2 — Screen Recorder")
        .with_inner_size([900.0, 720.0])
        .with_min_inner_size([700.0, 540.0]);
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "RecRS",
        options,
        Box::new(|cc| {
            theme::apply_theme(&cc.egui_ctx);
            Ok(Box::new(RecApp::default()))
        }),
    )
}
