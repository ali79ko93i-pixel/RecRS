#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod recorder;
mod theme;

use eframe::egui::{self, vec2, Color32, RichText, Rounding, Stroke};
use recorder::{
    build_output_path, default_videos_dir, format_bytes, format_duration, is_vk_down, open_path,
    reveal_in_explorer, start_native_recording, CaptureSourceMode, NativeRecordConfig,
    NativeSession,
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

const VK_F9: i32 = 0x78;
const VK_F10: i32 = 0x79;

struct RecEntry {
    path: PathBuf,
    size: u64,
}

enum BgEvent {
    FolderPicked(PathBuf),
    DialogClosed,
}

struct RecNativeApp {
    source_mode: CaptureSourceMode,
    show_cursor: bool,
    show_border: bool,
    auto_minimize: bool,
    hotkeys_enabled: bool,
    prev_f9: bool,
    prev_f10: bool,
    output_dir: PathBuf,
    session: Option<NativeSession>,
    elapsed_accum: Duration,
    segment_started: Option<Instant>,
    recent: Vec<RecEntry>,
    status: String,
    dialog_open: bool,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
}

impl Default for RecNativeApp {
    fn default() -> Self {
        let (tx, rx) = channel();
        let mut app = Self {
            source_mode: CaptureSourceMode::PrimaryMonitor,
            show_cursor: true,
            show_border: false,
            auto_minimize: true,
            hotkeys_enabled: true,
            prev_f9: false,
            prev_f10: false,
            output_dir: default_videos_dir(),
            session: None,
            elapsed_accum: Duration::ZERO,
            segment_started: None,
            recent: Vec::new(),
            status: "جاهز — محرّك WGC الأصلي مدمج بالكامل (بدون FFmpeg)".into(),
            dialog_open: false,
            tx,
            rx,
        };
        app.refresh_recent();
        app
    }
}

impl RecNativeApp {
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

    fn poll_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                BgEvent::DialogClosed => self.dialog_open = false,
                BgEvent::FolderPicked(dir) => {
                    self.output_dir = dir;
                    self.refresh_recent();
                    self.status = "تم تغيير مجلد الحفظ".into();
                }
            }
        }
    }

    fn toggle_pause(&mut self) {
        let Some(sess) = &self.session else {
            return;
        };
        let next = !sess.is_paused();
        sess.set_paused(next);
        if next {
            if let Some(st) = self.segment_started.take() {
                self.elapsed_accum += st.elapsed();
            }
            self.status = "موقوف مؤقتاً (F10 للاستئناف)".into();
        } else {
            self.segment_started = Some(Instant::now());
            self.status = "تم استئناف التسجيل".into();
        }
    }

    fn toggle_record(&mut self, ctx: &egui::Context) {
        if let Some(sess) = self.session.take() {
            self.elapsed_accum = Duration::ZERO;
            self.segment_started = None;
            let err = sess.last_error();
            let path = sess.stop();
            if let Some(e) = err {
                self.status = format!("توقف التسجيل: {}", e);
            } else {
                self.status = format!(
                    "تم الحفظ بنجاح: {}",
                    path.file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default()
                );
            }
            self.refresh_recent();
            return;
        }

        if let Err(e) = fs::create_dir_all(&self.output_dir) {
            self.status = format!("تعذّر إنشاء مجلد الحفظ: {}", e);
            return;
        }
        let out_path = build_output_path(&self.output_dir);
        let cfg = NativeRecordConfig {
            source: self.source_mode,
            output_path: out_path,
            show_cursor: self.show_cursor,
            show_border: self.show_border,
        };
        let sess = start_native_recording(cfg);
        self.session = Some(sess);
        self.elapsed_accum = Duration::ZERO;
        self.segment_started = Some(Instant::now());
        self.status = "جارٍ التسجيل بمحرّك WGC المسرّع (F9 للإيقاف | F10 مؤقت)".into();
        if self.auto_minimize && self.source_mode == CaptureSourceMode::PrimaryMonitor {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    fn poll_hotkeys(&mut self, ctx: &egui::Context) {
        if !self.hotkeys_enabled {
            return;
        }
        let f9 = is_vk_down(VK_F9);
        if f9 && !self.prev_f9 {
            self.toggle_record(ctx);
        }
        self.prev_f9 = f9;

        let f10 = is_vk_down(VK_F10);
        if f10 && !self.prev_f10 && self.session.is_some() {
            self.toggle_pause();
        }
        self.prev_f10 = f10;
    }
}

impl eframe::App for RecNativeApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();
        self.poll_hotkeys(ctx);

        // Detect if capture finished on its own (e.g., closed window or canceled picker)
        let finished = self.session.as_ref().map(|s| s.is_done()).unwrap_or(false);
        if finished {
            if let Some(sess) = self.session.take() {
                self.elapsed_accum = Duration::ZERO;
                self.segment_started = None;
                let err = sess.last_error();
                let path = sess.stop();
                if let Some(e) = err {
                    self.status = e;
                } else {
                    self.status = format!(
                        "تم حفظ الفيديو: {}",
                        path.file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default()
                    );
                }
                self.refresh_recent();
            }
        }

        let is_recording = self.session.is_some();
        let is_paused = self
            .session
            .as_ref()
            .map(|s| s.is_paused())
            .unwrap_or(false);

        if is_recording || self.hotkeys_enabled {
            ctx.request_repaint_after(Duration::from_millis(if is_recording { 300 } else { 180 }));
        }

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
                    status_pill(ui, "v2.0", ACCENT_BLUE);
                    status_pill(ui, "Native GPU — بدون FFmpeg", ACCENT_GREEN);
                });
            });

        egui::TopBottomPanel::bottom("bottom")
            .frame(egui::Frame::none().fill(BG_PANEL).inner_margin(egui::Margin::symmetric(14.0, 6.0)))
            .show(ctx, |ui| {
                ui.label(RichText::new(ar(&self.status)).size(12.0).color(TEXT_MUTED));
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_DEEP).inner_margin(egui::Margin::same(14.0)))
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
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
                                let dot_col = if is_paused {
                                    ACCENT_AMBER
                                } else if is_recording {
                                    ACCENT_RED
                                } else {
                                    TEXT_MUTED
                                };
                                let (rect, _) =
                                    ui.allocate_exact_size(vec2(14.0, 14.0), egui::Sense::hover());
                                ui.painter().circle_filled(rect.center(), 6.0, dot_col);
                                ui.label(
                                    RichText::new(format_duration(self.current_elapsed_secs()))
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
                                        "إيقاف وحفظ MP4"
                                    } else {
                                        "بدء التسجيل (F9)"
                                    };
                                    let btn_fill = if is_recording { ACCENT_RED } else { ACCENT_BLUE };
                                    let btn = egui::Button::new(
                                        RichText::new(ar(btn_text))
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    )
                                    .fill(btn_fill)
                                    .min_size(vec2(175.0, 42.0))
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

                    card_frame().show(ui, |ui| {
                        ui.label(
                            RichText::new(ar("إعدادات المحرّك الأصلي (WGC + Media Foundation)"))
                                .size(15.0)
                                .strong()
                                .color(ACCENT_CYAN),
                        );
                        ui.add_space(8.0);

                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(ar("المصدر:")).color(TEXT_MUTED));
                            for m in [
                                CaptureSourceMode::PrimaryMonitor,
                                CaptureSourceMode::SystemPicker,
                            ] {
                                ui.selectable_value(&mut self.source_mode, m, ar(m.label_ar()));
                            }
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.show_cursor, ar("إظهار مؤشر الماوس"));
                            ui.checkbox(&mut self.show_border, ar("إطار التحديد الأصفر"));
                            ui.checkbox(&mut self.auto_minimize, ar("تصغير النافذة عند البدء"));
                        });
                        ui.checkbox(
                            &mut self.hotkeys_enabled,
                            ar("تفعيل اختصارات الكيبورد داخل الألعاب (F9 بدء/إيقاف | F10 مؤقت)"),
                        );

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
        .with_title("RecRS v2.0 — Native GPU Screen Recorder")
        .with_inner_size([840.0, 560.0])
        .with_min_inner_size([660.0, 440.0]);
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
            Ok(Box::new(RecNativeApp::default()))
        }),
    )
}
