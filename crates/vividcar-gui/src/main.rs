//! VividCar 车载音乐转换器 — Rust 桌面界面（egui / eframe），单窗口现代深色布局。
//!
//! 布局：顶部品牌栏 · 中间转换队列 · 右侧转换设置 · 底部常驻操作栏。ffmpeg（含 AVS3 解码插件）
//! 完全内置于可执行文件，界面不再展示解码引擎状态或预设方案。
//! 「开始转换」「取消」位于操作栏右侧并用 right_to_left 布局优先分配宽度，窗口再窄也不会被挤出屏幕。
//!
//! 所有耗时操作（ffmpeg 探测、文件探测、文件选择器、转换）都在后台线程 / tokio 运行时执行，
//! 界面线程只负责绘制与消息处理。

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontFamily, FontId, Layout, Margin, Pos2, Rect, RichText, Sense, Shape,
    Stroke, StrokeKind, Vec2,
};
use vividcar_core::error::{CancelToken, Reporter};
use vividcar_core::ncm::NcmFile;
use vividcar_core::paths;
use vividcar_core::pipeline::catalog::FormatCatalog;
use vividcar_core::pipeline::options::*;
use vividcar_core::pipeline::ConversionPipeline;
use vividcar_core::tools::FfmpegTool;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

fn c(hex: u32) -> Color32 {
    Color32::from_rgb(((hex >> 16) & 0xFF) as u8, ((hex >> 8) & 0xFF) as u8, (hex & 0xFF) as u8)
}

fn ca(hex: u32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(((hex >> 16) & 0xFF) as u8, ((hex >> 8) & 0xFF) as u8, (hex & 0xFF) as u8, alpha)
}

// ---- palette ---------------------------------------------------------------------------------
const COL_BG: u32 = 0x0A0E15;
const COL_CARD: u32 = 0x111826;
const COL_BORDER: u32 = 0x1D2838;
const COL_BORDER_HI: u32 = 0x2A3A54;
const COL_TEXT: u32 = 0xE8EEF7;
const COL_TEXT_SOFT: u32 = 0xB9C6D8;
const COL_MUTED: u32 = 0x7E8FA9;
const COL_FAINT: u32 = 0x56657C;
const COL_ACCENT: u32 = 0x4F8DFF;
const COL_ACCENT_HI: u32 = 0x6BA0FF;
const COL_ACCENT_LO: u32 = 0x2F6BE0;
const COL_GREEN: u32 = 0x34D399;
const COL_AMBER: u32 = 0xFBBF24;
const COL_RED: u32 = 0xF87171;

// ---- custom widgets --------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Icon {
    None,
    Play,
    Stop,
    Plus,
    Folder,
    Log,
    Check,
}

#[derive(Clone, Copy, PartialEq)]
enum BtnKind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

fn paint_icon(painter: &egui::Painter, center: Pos2, icon: Icon, color: Color32) {
    let stroke = Stroke::new(1.8_f32, color);
    match icon {
        Icon::None => {}
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![center + Vec2::new(-4.0, -5.5), center + Vec2::new(-4.0, 5.5), center + Vec2::new(5.5, 0.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Stop => {
            painter.rect_filled(Rect::from_center_size(center, Vec2::new(9.0, 9.0)), CornerRadius::same(2), color);
        }
        Icon::Plus => {
            painter.line_segment([center + Vec2::new(-5.0, 0.0), center + Vec2::new(5.0, 0.0)], stroke);
            painter.line_segment([center + Vec2::new(0.0, -5.0), center + Vec2::new(0.0, 5.0)], stroke);
        }
        Icon::Folder => {
            let r = Rect::from_center_size(center + Vec2::new(0.0, 1.0), Vec2::new(13.0, 9.0));
            painter.rect_stroke(r, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.line_segment([center + Vec2::new(-6.5, -4.5), center + Vec2::new(-2.0, -4.5)], stroke);
            painter.line_segment([center + Vec2::new(-2.0, -4.5), center + Vec2::new(-0.5, -3.0)], stroke);
        }
        Icon::Log => {
            for dy in [-4.0_f32, 0.0, 4.0] {
                let w = if dy == 4.0 { 4.5 } else { 5.5 };
                painter.line_segment([center + Vec2::new(-5.5, dy), center + Vec2::new(w, dy)], stroke);
            }
        }
        Icon::Check => {
            painter.add(Shape::line(
                vec![center + Vec2::new(-5.0, 0.0), center + Vec2::new(-1.5, 3.8), center + Vec2::new(5.2, -3.8)],
                Stroke::new(2.0_f32, color),
            ));
        }
    }
}

/// Fully custom button: hover / pressed / disabled states and a soft glow on the primary action.
/// Width <= 0.0 sizes the button to its content.
fn draw_button(ui: &mut egui::Ui, width: f32, height: f32, label: &str, icon: Icon, kind: BtnKind, enabled: bool) -> egui::Response {
    let font = FontId::proportional(if kind == BtnKind::Primary { 14.0 } else { 12.5 });
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, Color32::WHITE);
    let icon_w = if icon == Icon::None { 0.0 } else { 18.0 };
    let auto_w = galley.size().x + icon_w + 28.0;
    let w = if width > 0.0 { width } else { auto_w };
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, height), sense);

    if ui.is_rect_visible(rect) {
        let hovered = enabled && response.hovered();
        let pressed = enabled && response.is_pointer_button_down_on();
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let (bg, border, fg) = match kind {
            BtnKind::Primary => {
                if !enabled {
                    (c(0x233350), c(0x2E4160), c(0x7086A6))
                } else if pressed {
                    (c(0x1D4ED8), c(0x60A5FA), Color32::WHITE)
                } else if hovered {
                    (c(COL_ACCENT_HI), c(0x9CC2FF), Color32::WHITE)
                } else {
                    (c(COL_ACCENT), c(0x6EA6FF), Color32::WHITE)
                }
            }
            BtnKind::Secondary => {
                if pressed {
                    (c(0x1A2436), c(0x3E5170), c(COL_TEXT))
                } else if hovered {
                    (c(0x223049), c(0x3F5273), c(0xF4F8FD))
                } else {
                    (c(0x172133), c(0x2A3A54), c(COL_TEXT_SOFT))
                }
            }
            BtnKind::Ghost => {
                if hovered {
                    (c(0x1A2436), c(0x1A2436), c(COL_TEXT))
                } else {
                    (Color32::TRANSPARENT, Color32::TRANSPARENT, c(COL_MUTED))
                }
            }
            BtnKind::Danger => {
                if pressed {
                    (c(0x3B1D1D), c(0x7F1D1D), c(0xFECACA))
                } else if hovered {
                    (c(0x3A2020), c(0x7F2A2A), c(0xFCA5A5))
                } else {
                    (c(0x2A1A1A), c(0x4C2626), c(COL_RED))
                }
            }
        };

        let painter = ui.painter();
        let radius = CornerRadius::same(10);
        if kind == BtnKind::Primary && enabled {
            // soft accent glow under the main call-to-action
            painter.rect_filled(rect.expand(2.0).translate(Vec2::new(0.0, 3.0)), CornerRadius::same(12), ca(COL_ACCENT, 42));
        }
        painter.rect_filled(rect, radius, bg);
        if border != Color32::TRANSPARENT {
            painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, border), StrokeKind::Inside);
        }

        let total_w = icon_w + galley.size().x;
        let start_x = rect.center().x - total_w / 2.0;
        if icon != Icon::None {
            paint_icon(painter, Pos2::new(start_x + 6.0, rect.center().y), icon, fg);
        }
        painter.galley(Pos2::new(start_x + icon_w, rect.center().y - galley.size().y / 2.0), galley, fg);
    }
    response
}

fn paint_checkbox(painter: &egui::Painter, rect: Rect, checked: bool, hovered: bool) {
    let radius = CornerRadius::same(5);
    if checked {
        painter.rect_filled(rect, radius, c(COL_ACCENT));
        paint_icon(painter, rect.center(), Icon::Check, Color32::WHITE);
    } else {
        painter.rect_filled(rect, radius, if hovered { c(0x1D2A3F) } else { c(0x101724) });
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.2_f32, if hovered { c(COL_ACCENT) } else { c(0x33425B) }),
            StrokeKind::Inside,
        );
    }
}

fn paint_pill(painter: &egui::Painter, right_top: Pos2, text: &str, fg: Color32, bg: Color32, border: Color32) -> f32 {
    let galley = painter.layout_no_wrap(text.to_owned(), FontId::proportional(10.5), fg);
    let size = Vec2::new(galley.size().x + 16.0, 20.0);
    let rect = Rect::from_min_size(Pos2::new(right_top.x - size.x, right_top.y), size);
    painter.rect_filled(rect, CornerRadius::same(10), bg);
    if border != Color32::TRANSPARENT {
        painter.rect_stroke(rect, CornerRadius::same(10), Stroke::new(1.0_f32, border), StrokeKind::Inside);
    }
    painter.galley(Pos2::new(rect.left() + 8.0, rect.center().y - galley.size().y / 2.0), galley, fg);
    size.x
}

/// Character-count based truncation with an ellipsis (CJK glyphs are roughly square, Latin ~0.56em).
fn fit_text(text: &str, font_size: f32, max_width: f32) -> String {
    let width_of = |ch: char| if (ch as u32) >= 0x2E80 { font_size } else { font_size * 0.56 };
    if text.chars().map(width_of).sum::<f32>() <= max_width {
        return text.to_owned();
    }
    let mut acc = 0.0;
    let mut out = String::new();
    for ch in text.chars() {
        let w = width_of(ch);
        if acc + w + font_size > max_width {
            break;
        }
        out.push(ch);
        acc += w;
    }
    out.push('…');
    out
}

fn section_title(ui: &mut egui::Ui, text: &str) {
    ui.add_space(12.0);
    ui.label(RichText::new(text).size(11.0).strong().color(c(COL_MUTED)));
    ui.add_space(4.0);
}

fn hint(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(10.5).color(c(COL_FAINT)));
}

fn panel_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(c(COL_CARD))
        .stroke(Stroke::new(1.0_f32, c(COL_BORDER)))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(14))
        .show(ui, add_contents);
}

// ---------------------------------------------------------------------------
// Messages & queue items
// ---------------------------------------------------------------------------

enum UiMsg {
    Probed { path: PathBuf, detail: String, status: String },
    PathsPicked(Vec<PathBuf>),
    DirPicked(PathBuf),
    Log(String),
    TrackStatus { path: PathBuf, status: String, progress: Option<f32>, detail: Option<String> },
    BatchFinished { succeeded: usize, failed: usize, cancelled: usize },
    FfmpegStatus {
        ok: bool,
        av3a: bool,
        path: String,
        bundled: bool,
        summary: String,
        families: Vec<HardwareAcceleration>,
    },
}

struct TrackItem {
    path: PathBuf,
    file_name: String,
    file_size: u64,
    detail: String,
    status: String,
    progress: f32,
    selected: bool,
}

impl TrackItem {
    fn new(path: PathBuf) -> Self {
        let file_name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let file_size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Self {
            path,
            file_name,
            file_size,
            detail: "探测中…".into(),
            status: "等待".into(),
            progress: 0.0,
            selected: true,
        }
    }

    fn size_display(&self) -> String {
        let b = self.file_size;
        if b >= 1 << 30 {
            format!("{:.2} GB", b as f64 / (1 << 30) as f64)
        } else if b >= 1 << 20 {
            format!("{:.1} MB", b as f64 / (1 << 20) as f64)
        } else if b >= 1 << 10 {
            format!("{:.0} KB", b as f64 / (1 << 10) as f64)
        } else {
            format!("{b} B")
        }
    }
}

/// (foreground, background, border) for a status pill.
fn status_colors(status: &str) -> (u32, u32, u32) {
    match status {
        "完成" => (COL_GREEN, 0x0F2A1F, 0x1D5B3E),
        "失败" | "不是有效的 .ncm" | "无法读取" => (COL_RED, 0x2A1616, 0x5B1D1D),
        "已取消" => (COL_AMBER, 0x2A2310, 0x5B4A1D),
        "转换中" => (0xBFD7FF, 0x1B2F55, 0x2F5BA8),
        "就绪" => (0x93C5FD, 0x13223A, 0x24406B),
        _ => (0x9FB0C8, 0x161F2E, 0x263347),
    }
}

fn describe_ncm(path: &Path) -> (String, String) {
    match NcmFile::open(path) {
        Ok(ncm) => {
            let mut parts: Vec<String> = vec![ncm.codec_display_name()];
            if let Some(ch) = ConversionPipeline::resolve_channel_count(&ncm) {
                parts.push(format!("{ch} 声道"));
            }
            if ncm.embedded_image().is_some() {
                parts.push("内嵌封面".into());
            }
            if ncm.layout() == vividcar_core::ncm::NcmPayloadLayout::AfterEmbeddedImage {
                parts.push("沉浸声布局".into());
            }
            (parts.join(" · "), "就绪".into())
        }
        Err(e) => (e.to_string(), "不是有效的 .ncm".into()),
    }
}

// ---------------------------------------------------------------------------
// App state
// ---------------------------------------------------------------------------

struct App {
    tracks: Vec<TrackItem>,
    log: Vec<String>,
    status_text: String,
    warning_text: String,
    progress: f32,
    is_busy: bool,
    show_log: bool,

    selected_format: usize,
    surround: SurroundMapping,
    cover: CoverMode,
    lyrics: LyricsMode,
    bitrate: i32,
    sample_rate: i32,
    parallelism: usize,
    flac_level: i32,
    reencode: bool,
    hardware: HardwareAcceleration,
    output_dir: String,
    extract_es: bool,
    keep_temp: bool,

    hardware_summary: String,
    hardware_modes: Vec<HardwareAcceleration>,

    runtime: tokio::runtime::Runtime,
    tx: Sender<UiMsg>,
    rx: Receiver<UiMsg>,
    cancel: CancelToken,
    pending_probes: usize,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_fonts(&cc.egui_ctx);
        install_visuals(&cc.egui_ctx);

        // Built-in defaults: car 7.1 high-bitrate M4A (AAC-LC 768 kbps, 44.1 kHz). Nothing is read
        // from or written to disk — the app is fully self-contained and leaves no settings file.
        let selected_format = FormatCatalog::all()
            .iter()
            .position(|o| o.format == OutputFormat::Compatible && o.codec_key.as_deref() == Some("aac"))
            .unwrap_or(0);

        let (tx, rx) = channel();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("building the async runtime");

        let mut app = Self {
            tracks: Vec::new(),
            log: Vec::new(),
            status_text: "把 .ncm 文件或文件夹拖进窗口，或点击「添加文件」".into(),
            warning_text: String::new(),
            progress: 0.0,
            is_busy: false,
            show_log: true,
            selected_format,
            surround: SurroundMapping::DownmixTo71,
            cover: CoverMode::Embedded,
            lyrics: LyricsMode::Sidecar,
            bitrate: 768,
            sample_rate: 44_100,
            parallelism: 4,
            flac_level: 5,
            reencode: false,
            hardware: HardwareAcceleration::Disabled,
            output_dir: String::new(),
            extract_es: false,
            keep_temp: false,
            hardware_summary: String::new(),
            hardware_modes: vec![HardwareAcceleration::Disabled, HardwareAcceleration::Auto],
            runtime,
            tx,
            rx,
            cancel: CancelToken::new(),
            pending_probes: 0,
        };
        app.append_log(format!("VividCar {}", env!("CARGO_PKG_VERSION")));
        app.detect_ffmpeg_async();
        // Smoke-test hook: VIVIDCAR_GUI_PRELOAD="a.ncm;b.ncm" seeds the queue at startup.
        if let Ok(preload) = std::env::var("VIVIDCAR_GUI_PRELOAD") {
            let seeds: Vec<PathBuf> = preload.split(';').filter(|s| !s.trim().is_empty()).map(PathBuf::from).collect();
            app.add_paths(seeds);
        }
        app
    }

    fn append_log(&mut self, message: impl AsRef<str>) {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 86_400)
            .unwrap_or(0);
        self.log.push(format!("[{:02}:{:02}:{:02}] {}", secs / 3600, (secs % 3600) / 60, secs % 60, message.as_ref()));
        while self.log.len() > 500 {
            self.log.remove(0);
        }
    }

    fn detect_ffmpeg_async(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let status = match FfmpegTool::locate(None) {
                None => UiMsg::FfmpegStatus {
                    ok: false,
                    av3a: false,
                    path: String::new(),
                    bundled: false,
                    summary: "未找到 ffmpeg：无法转码，仅可使用无损提取。".into(),
                    families: Vec::new(),
                },
                Some(tool) => {
                    let av3a = tool.has_decoder_for(Some("av3a"));
                    let families = tool.hardware_families();
                    let available: Vec<_> = families.iter().filter(|f| f.is_available()).collect();
                    let mut modes = vec![HardwareAcceleration::Disabled, HardwareAcceleration::Auto];
                    for f in &available {
                        if !modes.contains(&f.family) {
                            modes.push(f.family);
                        }
                    }
                    let summary = if available.is_empty() {
                        "本机 ffmpeg 未提供任何硬件编码器。".to_owned()
                    } else {
                        format!(
                            "已探测到：{}",
                            available
                                .iter()
                                .map(|f| format!("{}{}", f.name, if f.has_audio_encoder { "（含音频编码器）" } else { "（仅视频）" }))
                                .collect::<Vec<_>>()
                                .join("、")
                        )
                    };
                    UiMsg::FfmpegStatus {
                        ok: true,
                        av3a,
                        path: tool.ffmpeg_path().display().to_string(),
                        bundled: tool.is_bundled(),
                        summary,
                        families: modes,
                    }
                }
            };
            let _ = tx.send(status);
        });
    }

    fn build_options(&self) -> ConversionOptions {
        let fmt = &FormatCatalog::all()[self.selected_format];
        let non_empty = |s: &str| if s.trim().is_empty() { None } else { Some(s.trim().to_owned()) };
        ConversionOptions {
            format: fmt.format,
            target_codec: fmt.codec_key.clone(),
            force_reencode: self.reencode || fmt.codec_key.is_some(),
            sample_rate: self.sample_rate,
            hardware: if self.reencode { self.hardware } else { HardwareAcceleration::Disabled },
            surround: self.surround,
            cover: self.cover,
            lyrics: self.lyrics,
            bitrate_kbps: self.bitrate,
            flac_compression_level: self.flac_level,
            output_directory: non_empty(&self.output_dir).map(PathBuf::from),
            ffmpeg_path: None,
            external_decoder_command: None,
            external_decoder_input: ExternalDecoderInput::ElementaryStream,
            extract_elementary_stream: self.extract_es,
            keep_temporary_files: self.keep_temp,
            overwrite: true,
            ..Default::default()
        }
    }

    fn pick_files(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let files = rfd::FileDialog::new()
                .set_title("选择 .ncm 文件")
                .add_filter("网易云音乐加密文件", &["ncm"])
                .pick_files()
                .unwrap_or_default();
            if !files.is_empty() {
                let _ = tx.send(UiMsg::PathsPicked(files));
            }
        });
    }

    fn pick_folder(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Some(folder) = rfd::FileDialog::new().set_title("选择包含 .ncm 的文件夹").pick_folder() {
                let _ = tx.send(UiMsg::PathsPicked(vec![folder]));
            }
        });
    }

    fn pick_output_dir(&self) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Some(folder) = rfd::FileDialog::new().set_title("选择输出文件夹").pick_folder() {
                let _ = tx.send(UiMsg::DirPicked(folder));
            }
        });
    }

    fn add_paths(&mut self, paths_in: Vec<PathBuf>) {
        let mut seen: std::collections::HashSet<PathBuf> = self.tracks.iter().map(|t| t.path.clone()).collect();
        let mut added: Vec<PathBuf> = Vec::new();
        for path in paths_in {
            for file in expand_path(&path) {
                if seen.insert(file.clone()) {
                    added.push(file);
                }
            }
        }
        if added.is_empty() {
            self.append_log("没有新增文件（可能已在队列中，或不是 .ncm）");
            return;
        }
        let count = added.len();
        for path in &added {
            self.tracks.push(TrackItem::new(path.clone()));
        }
        self.append_log(format!("已加入 {count} 个文件"));
        self.status_text = format!("队列中共 {} 个文件", self.tracks.len());

        self.pending_probes += count;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            for path in added {
                let (detail, status) = describe_ncm(&path);
                let _ = tx.send(UiMsg::Probed { path, detail, status });
            }
        });
    }

    fn remove_selected(&mut self) {
        self.tracks.retain(|t| !t.selected);
    }

    fn set_all_selected(&mut self, selected: bool) {
        for t in &mut self.tracks {
            t.selected = selected;
        }
    }

    fn selected_count(&self) -> usize {
        self.tracks.iter().filter(|t| t.selected).count()
    }

    fn start_conversion(&mut self) {
        if self.is_busy {
            return;
        }
        let queue: Vec<PathBuf> = self.tracks.iter().filter(|t| t.selected).map(|t| t.path.clone()).collect();
        if queue.is_empty() {
            self.status_text = "未勾选歌曲：请先勾选要转换的歌曲，或点击「全选」".into();
            let msg = self.status_text.clone();
            self.append_log(msg);
            return;
        }

        let options = self.build_options();
        self.is_busy = true;
        self.progress = 0.0;
        self.warning_text.clear();
        self.cancel = CancelToken::new();
        let cancel = self.cancel.clone();
        let total = queue.len();
        let parallelism = self.parallelism.clamp(1, 16);
        self.status_text = format!("正在并行转换选中项 · 0/{total}");
        self.append_log(format!("开始转换选中的 {total} 个文件（并发数 {parallelism}）"));

        let tx = self.tx.clone();
        let pipeline = Arc::new(ConversionPipeline::with_default_client());
        let _guard = self.runtime.enter();

        self.runtime.spawn(async move {
            use futures_util::stream::{self, StreamExt};

            let finished = Arc::new(AtomicUsize::new(0));
            let succeeded = Arc::new(AtomicUsize::new(0));
            let failed = Arc::new(AtomicUsize::new(0));
            let cancelled = Arc::new(AtomicUsize::new(0));

            stream::iter(queue)
                .for_each_concurrent(parallelism, |path| {
                    let pipeline = pipeline.clone();
                    let options = options.clone();
                    let tx = tx.clone();
                    let cancel = cancel.clone();
                    let finished = finished.clone();
                    let succeeded = succeeded.clone();
                    let failed = failed.clone();
                    let cancelled = cancelled.clone();
                    async move {
                        if cancel.is_cancelled() {
                            let _ = tx.send(UiMsg::TrackStatus { path: path.clone(), status: "已取消".into(), progress: None, detail: None });
                            cancelled.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                        let _ = tx.send(UiMsg::TrackStatus { path: path.clone(), status: "转换中".into(), progress: Some(0.0), detail: None });

                        let tag: String = path
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                            .map(|s| if s.chars().count() > 18 { format!("{}…", s.chars().take(18).collect::<String>()) } else { s })
                            .unwrap_or_default();

                        let tx_log = tx.clone();
                        let tx_prog = tx.clone();
                        let path_prog = path.clone();
                        let tag_for_log = tag.clone();
                        let reporter = Reporter::new(
                            move |message| {
                                let _ = tx_log.send(UiMsg::Log(format!("[{tag_for_log}] {message}")));
                            },
                            move |value| {
                                let _ = tx_prog.send(UiMsg::TrackStatus {
                                    path: path_prog.clone(),
                                    status: "转换中".into(),
                                    progress: Some((value * 100.0) as f32),
                                    detail: None,
                                });
                            },
                        );

                        let result = pipeline.convert(&path, &options, &reporter, &cancel).await;
                        let done = finished.fetch_add(1, Ordering::SeqCst) + 1;

                        match result {
                            Ok(res) => {
                                succeeded.fetch_add(1, Ordering::SeqCst);
                                let detail = format!(
                                    "{} → {}",
                                    res.codec,
                                    res.output_path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                                );
                                let _ = tx.send(UiMsg::TrackStatus { path: path.clone(), status: "完成".into(), progress: Some(100.0), detail: Some(detail) });
                                let _ = tx.send(UiMsg::Log(format!(
                                    "完成 ({done}/{total}) → {}",
                                    res.output_path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                                )));
                            }
                            Err(vividcar_core::Error::Cancelled) => {
                                cancelled.fetch_add(1, Ordering::SeqCst);
                                let _ = tx.send(UiMsg::TrackStatus { path: path.clone(), status: "已取消".into(), progress: None, detail: None });
                            }
                            Err(e) => {
                                failed.fetch_add(1, Ordering::SeqCst);
                                let _ = tx.send(UiMsg::TrackStatus { path: path.clone(), status: "失败".into(), progress: Some(0.0), detail: None });
                                let _ = tx.send(UiMsg::Log(format!("失败 [{tag}]：{e}")));
                            }
                        }
                    }
                })
                .await;

            let _ = tx.send(UiMsg::BatchFinished {
                succeeded: succeeded.load(Ordering::SeqCst),
                failed: failed.load(Ordering::SeqCst),
                cancelled: cancelled.load(Ordering::SeqCst),
            });
        });
    }

    fn handle_msg(&mut self, msg: UiMsg) {
        match msg {
            UiMsg::Probed { path, detail, status } => {
                if let Some(item) = self.tracks.iter_mut().find(|t| t.path == path) {
                    item.detail = detail;
                    item.status = status;
                }
                self.pending_probes = self.pending_probes.saturating_sub(1);
            }
            UiMsg::PathsPicked(paths_in) => self.add_paths(paths_in),
            UiMsg::DirPicked(dir) => {
                self.output_dir = dir.display().to_string();
            }
            UiMsg::Log(line) => self.append_log(line),
            UiMsg::TrackStatus { path, status, progress, detail } => {
                if let Some(item) = self.tracks.iter_mut().find(|t| t.path == path) {
                    item.status = status;
                    if let Some(p) = progress {
                        item.progress = p;
                    }
                    if let Some(d) = detail {
                        item.detail = d;
                    }
                }
            }
            UiMsg::BatchFinished { succeeded, failed, cancelled } => {
                self.is_busy = false;
                let summary = if cancelled > 0 {
                    format!("批次结束：成功 {succeeded} 个，失败 {failed} 个，取消 {cancelled} 个（可继续添加或勾选新歌转换）")
                } else {
                    format!("批次结束：成功 {succeeded} 个，失败 {failed} 个（可继续添加或勾选新歌转换）")
                };
                self.status_text = summary.clone();
                self.append_log(summary);
                if failed > 0 {
                    self.warning_text = "部分曲目未成功，详情见日志。".into();
                }
            }
            UiMsg::FfmpegStatus { ok, av3a, path, bundled, summary, families } => {
                self.hardware_summary = summary.clone();
                self.hardware_modes = families;
                if !self.hardware_modes.contains(&self.hardware) {
                    self.hardware = HardwareAcceleration::Disabled;
                }
                if ok {
                    self.append_log(format!("ffmpeg 位置：{path}（{}）", if bundled { "程序内置" } else { "外部路径" }));
                    self.append_log(format!("AV3A / 全景声解码器支持：{}", if av3a { "yes（可用）" } else { "no" }));
                    self.append_log(summary);
                } else {
                    self.append_log("未找到可用的 ffmpeg：无法转码，仅可使用无损提取。");
                }
            }
        }
    }

    fn open_output_dir(&mut self) {
        let dir = if self.output_dir.trim().is_empty() {
            self.tracks
                .first()
                .and_then(|t| t.path.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| paths::default_output_directory().clone())
        } else {
            PathBuf::from(self.output_dir.trim())
        };
        let _ = std::fs::create_dir_all(&dir);
        #[cfg(windows)]
        let result = std::process::Command::new("explorer").arg(&dir).spawn();
        #[cfg(target_os = "macos")]
        let result = std::process::Command::new("open").arg(&dir).spawn();
        #[cfg(all(unix, not(target_os = "macos")))]
        let result = std::process::Command::new("xdg-open").arg(&dir).spawn();
        if let Err(e) = result {
            self.append_log(format!("无法打开目录：{e}"));
        }
    }

    fn is_flac_selected(&self) -> bool {
        let fmt = &FormatCatalog::all()[self.selected_format];
        fmt.format == OutputFormat::Flac || fmt.codec_key.as_deref() == Some("flac")
    }

    fn hardware_label(mode: HardwareAcceleration) -> &'static str {
        match mode {
            HardwareAcceleration::Disabled => "关闭（CPU 编码，质量基准）",
            HardwareAcceleration::Auto => "自动（优先硬件/系统编码器，失败回退 CPU）",
            HardwareAcceleration::MediaFoundation => "Windows Media Foundation（含音频编码器）",
            HardwareAcceleration::Nvenc => "NVIDIA NVENC（仅视频编码器）",
            HardwareAcceleration::NvCuda => "NVIDIA CUDA（仅视频编码器）",
            HardwareAcceleration::Qsv => "Intel Quick Sync Video（仅视频编码器）",
            HardwareAcceleration::Amf => "AMD AMF / VCE / UVD（仅视频编码器）",
            HardwareAcceleration::VaApi => "Linux VA-API（仅视频编码器）",
            HardwareAcceleration::VideoToolbox => "Apple VideoToolbox（仅视频编码器）",
            HardwareAcceleration::MediaCodec => "Android MediaCodec（仅视频编码器）",
            HardwareAcceleration::V4l2 => "嵌入式 VPU / V4L2（仅视频编码器）",
        }
    }
}

fn expand_path(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return if path.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("ncm")).unwrap_or(false) {
            vec![path.to_path_buf()]
        } else {
            Vec::new()
        };
    }
    if path.is_dir() {
        let mut out = Vec::new();
        collect_dir(path, &mut out);
        return out;
    }
    Vec::new()
}

fn collect_dir(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_dir(&p, out);
        } else if p.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("ncm")).unwrap_or(false) {
            out.push(p);
        }
    }
}

// ---------------------------------------------------------------------------
// eframe App: layout
// ---------------------------------------------------------------------------

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut messages = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            messages.push(msg);
        }
        for msg in messages {
            self.handle_msg(msg);
        }

        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().filter_map(|f| f.path.clone()).collect());
        if !dropped.is_empty() {
            self.add_paths(dropped);
        }

        // 1) Bottom action dock — added before the log panel so it is always the bottom-most bar.
        self.render_action_dock(ctx);

        // 2) Collapsible log panel above the dock.
        if self.show_log {
            self.render_log_panel(ctx);
        }

        // 3) Header: brand + queue title + toolbar buttons.
        self.render_header(ctx);

        // 4) Center: queue + settings.
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(c(COL_BG)).inner_margin(Margin { left: 18, right: 18, top: 4, bottom: 8 }))
            .show(ctx, |ui| {
                let available = ui.available_size();
                let settings_w = 340.0;
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new((available.x - settings_w - 14.0).max(280.0), available.y),
                        Layout::top_down(Align::Min),
                        |ui| self.render_queue(ui),
                    );
                    ui.add_space(2.0);
                    ui.allocate_ui_with_layout(Vec2::new(settings_w, available.y), Layout::top_down(Align::Min), |ui| {
                        self.render_settings(ui);
                    });
                });
            });

        if self.is_busy || self.pending_probes > 0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

impl App {
    fn render_header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("header")
            .frame(egui::Frame::new().fill(c(COL_BG)).inner_margin(Margin { left: 18, right: 18, top: 14, bottom: 8 }))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    // Brand mark: rounded accent tile with a music note.
                    let (tile, _) = ui.allocate_exact_size(Vec2::new(32.0, 32.0), Sense::hover());
                    {
                        let painter = ui.painter();
                        painter.rect_filled(tile, CornerRadius::same(9), c(COL_ACCENT));
                        let cx = tile.center();
                        painter.circle_filled(Pos2::new(cx.x - 4.0, cx.y + 4.8), 3.1, Color32::WHITE);
                        painter.circle_filled(Pos2::new(cx.x + 4.0, cx.y + 2.6), 3.1, Color32::WHITE);
                        painter.line_segment([Pos2::new(cx.x - 1.0, cx.y + 4.8), Pos2::new(cx.x - 1.0, cx.y - 6.0)], Stroke::new(2.0_f32, Color32::WHITE));
                        painter.line_segment([Pos2::new(cx.x + 6.8, cx.y + 2.6), Pos2::new(cx.x + 6.8, cx.y - 8.2)], Stroke::new(2.0_f32, Color32::WHITE));
                        painter.line_segment([Pos2::new(cx.x - 1.0, cx.y - 6.0), Pos2::new(cx.x + 6.8, cx.y - 8.2)], Stroke::new(2.3_f32, Color32::WHITE));
                    }
                    ui.add_space(2.0);
                    ui.label(RichText::new("VividCar").size(18.0).strong().color(c(0xF4F8FD)));
                    ui.label(
                        RichText::new(format!("车载音乐转换器 · v{}", env!("CARGO_PKG_VERSION")))
                            .size(10.5)
                            .color(c(COL_MUTED)),
                    );
                    ui.add_space(10.0);
                    let (rect, _) = ui.allocate_exact_size(Vec2::new(104.0, 24.0), Sense::hover());
                    ui.painter().rect_filled(rect, CornerRadius::same(12), c(0x14213A));
                    ui.painter().rect_stroke(rect, CornerRadius::same(12), Stroke::new(1.0_f32, c(0x24406B)), StrokeKind::Inside);
                    let count_text = format!("已选 {} / {}", self.selected_count(), self.tracks.len());
                    ui.painter().text(rect.center(), Align2::CENTER_CENTER, count_text, FontId::proportional(11.5), c(0x9CC2FF));

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if draw_button(ui, 0.0, 30.0, if self.show_log { "隐藏日志" } else { "运行日志" }, Icon::Log, BtnKind::Secondary, true).clicked() {
                            self.show_log = !self.show_log;
                        }
                        if draw_button(ui, 0.0, 30.0, "打开输出目录", Icon::Folder, BtnKind::Secondary, true).clicked() {
                            self.open_output_dir();
                        }
                    });
                });
            });
    }

    fn render_action_dock(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("action_dock")
            .exact_height(82.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(c(0x0C121E))
                    .stroke(Stroke::new(1.0_f32, c(0x182335)))
                    .inner_margin(Margin { left: 18, right: 18, top: 10, bottom: 10 }),
            )
            .show(ctx, |ui| {
                // right_to_left allocates the action buttons FIRST, so the status column can never
                // push them off-screen regardless of window width (the bug in the previous layout).
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let can_convert = !self.is_busy && self.selected_count() > 0;
                    let convert_label = if self.is_busy { "正在转换…" } else { "开始转换" };
                    if draw_button(ui, 176.0, 46.0, convert_label, Icon::Play, BtnKind::Primary, can_convert).clicked() {
                        self.start_conversion();
                    }
                    if self.is_busy {
                        ui.add_space(8.0);
                        if draw_button(ui, 96.0, 46.0, "取消", Icon::Stop, BtnKind::Danger, true).clicked() {
                            self.cancel.cancel();
                            self.append_log("正在取消…");
                        }
                    }

                    ui.add_space(16.0);
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.vertical(|ui| {
                            let bar_w = (ui.available_width() - 24.0).clamp(140.0, 560.0);
                            ui.add_space(2.0);
                            ui.add(
                                egui::Label::new(RichText::new(fit_text(&self.status_text, 13.0, bar_w)).size(13.0).color(c(COL_TEXT)))
                                    .truncate(),
                            );
                            if !self.warning_text.is_empty() {
                                ui.label(RichText::new(fit_text(&self.warning_text, 11.5, bar_w)).size(11.5).color(c(COL_AMBER)));
                            } else {
                                ui.add_space(2.0);
                                let hint_text = if self.is_busy {
                                    "转换在后台并发执行，可随时点击「取消」；完成后可继续添加新歌"
                                } else if self.tracks.is_empty() {
                                    "先添加 .ncm 文件，或把文件夹直接拖进窗口"
                                } else {
                                    "勾选要转换的歌曲后点击右侧「开始转换」"
                                };
                                ui.label(RichText::new(hint_text).size(11.0).color(c(COL_FAINT)));
                            }
                            ui.add_space(6.0);
                            ui.add(
                                egui::ProgressBar::new((self.progress / 100.0).clamp(0.0, 1.0))
                                    .desired_width(bar_w)
                                    .desired_height(5.0)
                                    .fill(c(COL_ACCENT)),
                            );
                        });
                    });
                });
            });
    }

    fn render_log_panel(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("log_panel")
            .exact_height(120.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(c(COL_BG)).inner_margin(Margin { left: 18, right: 18, top: 2, bottom: 2 }))
            .show(ctx, |ui| {
                panel_card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("运行日志").size(11.5).strong().color(c(COL_MUTED)));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if draw_button(ui, 0.0, 24.0, "复制日志", Icon::None, BtnKind::Ghost, true).clicked() {
                                ctx.copy_text(self.log.join("\n"));
                                self.status_text = "日志已复制到剪贴板".into();
                            }
                        });
                    });
                    ui.add_space(2.0);
                    egui::ScrollArea::vertical()
                        .id_salt("log_scroll")
                        .auto_shrink([false; 2])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if self.log.is_empty() {
                                ui.label(RichText::new("暂无日志").size(11.0).color(c(COL_FAINT)));
                            }
                            for line in &self.log {
                                ui.add(
                                    egui::Label::new(RichText::new(line).family(FontFamily::Monospace).size(10.5).color(c(0x8FA2BC)))
                                        .truncate(),
                                );
                            }
                        });
                });
            });
    }

    fn render_queue(&mut self, ui: &mut egui::Ui) {
        panel_card(ui, |ui| {
            ui.set_min_size(ui.available_size());

            // Toolbar.
            ui.horizontal_wrapped(|ui| {
                if draw_button(ui, 0.0, 30.0, "添加文件", Icon::Plus, BtnKind::Secondary, true).clicked() {
                    self.pick_files();
                }
                if draw_button(ui, 0.0, 30.0, "添加文件夹", Icon::Folder, BtnKind::Secondary, true).clicked() {
                    self.pick_folder();
                }
                ui.add_space(4.0);
                if draw_button(ui, 0.0, 30.0, "全选", Icon::None, BtnKind::Ghost, !self.tracks.is_empty()).clicked() {
                    self.set_all_selected(true);
                }
                if draw_button(ui, 0.0, 30.0, "全不选", Icon::None, BtnKind::Ghost, !self.tracks.is_empty()).clicked() {
                    self.set_all_selected(false);
                }
                if draw_button(ui, 0.0, 30.0, "移除选中", Icon::None, BtnKind::Ghost, self.selected_count() > 0).clicked() {
                    self.remove_selected();
                }
                if draw_button(ui, 0.0, 30.0, "清空", Icon::None, BtnKind::Ghost, !self.tracks.is_empty()).clicked() {
                    self.tracks.clear();
                    self.log.clear();
                    self.status_text = "队列已清空".into();
                    self.progress = 0.0;
                }
            });
            ui.add_space(10.0);

            // List: the frame gets exactly the height left over after the toolbar and the hint
            // line, so the hint can never be pushed outside the card.
            const HINT_HEIGHT: f32 = 22.0;
            let frame_height = (ui.available_height() - HINT_HEIGHT).max(120.0);
            let inner_height = (frame_height - 16.0).max(80.0);
            egui::Frame::new()
                .fill(c(0x0D1421))
                .stroke(Stroke::new(1.0_f32, c(0x182335)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_height(inner_height);
                    ui.set_max_height(inner_height);
                    if self.tracks.is_empty() {
                        self.render_empty_state(ui, inner_height);
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("queue_scroll")
                            .auto_shrink([false; 2])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 6.0;
                                for item in &mut self.tracks {
                                    draw_track_row(ui, item);
                                }
                            });
                    }
                });
            ui.add_space(4.0);
            ui.label(RichText::new("提示：直接把 .ncm 文件或整个文件夹拖进窗口即可加入队列").size(10.5).color(c(COL_FAINT)));
        });
    }

    fn render_empty_state(&mut self, ui: &mut egui::Ui, height: f32) {
        let mut clicked_file = false;
        let mut clicked_dir = false;
        ui.vertical_centered(|ui| {
            ui.add_space((height * 0.14).clamp(10.0, 60.0));
            let (tile, _) = ui.allocate_exact_size(Vec2::new(78.0, 78.0), Sense::hover());
            {
                let painter = ui.painter();
                painter.rect_filled(tile, CornerRadius::same(20), c(0x131E31));
                painter.rect_stroke(tile, CornerRadius::same(20), Stroke::new(1.2_f32, c(0x24365A)), StrokeKind::Inside);
                let tc = tile.center();
                painter.circle_filled(Pos2::new(tc.x - 10.0, tc.y + 12.0), 7.5, c(COL_ACCENT));
                painter.circle_filled(Pos2::new(tc.x + 10.0, tc.y + 6.0), 7.5, c(COL_ACCENT_HI));
                painter.line_segment([Pos2::new(tc.x - 3.5, tc.y + 12.0), Pos2::new(tc.x - 3.5, tc.y - 16.0)], Stroke::new(3.6_f32, c(COL_ACCENT)));
                painter.line_segment([Pos2::new(tc.x + 16.5, tc.y + 6.0), Pos2::new(tc.x + 16.5, tc.y - 22.0)], Stroke::new(3.6_f32, c(COL_ACCENT_HI)));
                painter.line_segment([Pos2::new(tc.x - 3.5, tc.y - 16.0), Pos2::new(tc.x + 16.5, tc.y - 22.0)], Stroke::new(4.4_f32, c(COL_ACCENT_HI)));
            }
            ui.add_space(14.0);
            ui.label(RichText::new("把 .ncm 文件拖到这里").size(15.0).strong().color(c(0xDCE5F2)));
            ui.add_space(4.0);
            ui.label(RichText::new("或点击下方按钮选择文件 / 文件夹，支持批量与整目录拖入").size(11.5).color(c(COL_MUTED)));
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(Vec2::new(268.0, 34.0), Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                clicked_file = draw_button(ui, 128.0, 34.0, "添加文件", Icon::Plus, BtnKind::Primary, true).clicked();
                clicked_dir = draw_button(ui, 128.0, 34.0, "添加文件夹", Icon::Folder, BtnKind::Secondary, true).clicked();
            });
        });
        if clicked_file {
            self.pick_files();
        }
        if clicked_dir {
            self.pick_folder();
        }
    }

    fn render_settings(&mut self, ui: &mut egui::Ui) {
        panel_card(ui, |ui| {
            ui.set_min_size(ui.available_size());
            egui::ScrollArea::vertical().id_salt("settings_scroll").auto_shrink([false; 2]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 6.0;
                ui.label(RichText::new("转换设置").size(13.5).strong().color(c(COL_TEXT)));

                // ---- Output card ----
                ui.add_space(6.0);
                egui::Frame::new()
                    .fill(c(0x0E1522))
                    .stroke(Stroke::new(1.0_f32, c(0x1A2536)))
                    .corner_radius(CornerRadius::same(11))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.label(RichText::new("输出格式").size(11.0).strong().color(c(COL_MUTED)));
                        ui.add_space(4.0);
                        let formats = FormatCatalog::all();
                        let combo_w = ui.available_width();
                        let selected_text = fit_text(&formats[self.selected_format].label, 12.5, combo_w - 44.0);
                        egui::ComboBox::from_id_salt("format_combo")
                            .width(combo_w)
                            .selected_text(selected_text)
                            .show_ui(ui, |ui| {
                                for (i, option) in formats.iter().enumerate() {
                                    ui.selectable_value(&mut self.selected_format, i, option.label.clone());
                                }
                            });

                        ui.add_space(7.0);
                        ui.label(RichText::new("声道输出").size(11.0).strong().color(c(COL_MUTED)));
                        ui.add_space(4.0);
                        let surround_label = |s: SurroundMapping| match s {
                            SurroundMapping::DownmixTo71 => "7.1 声道（8 声道，车载推荐）",
                            SurroundMapping::DownmixToStereo => "立体声（2 声道，兼容性最稳）",
                            SurroundMapping::DownmixTo51 => "5.1 声道（6 声道）",
                            SurroundMapping::Preserve => "保持原声道数",
                        };
                        egui::ComboBox::from_id_salt("surround_combo")
                            .width(ui.available_width())
                            .selected_text(surround_label(self.surround))
                            .show_ui(ui, |ui| {
                                for option in [
                                    SurroundMapping::DownmixTo71,
                                    SurroundMapping::DownmixToStereo,
                                    SurroundMapping::DownmixTo51,
                                    SurroundMapping::Preserve,
                                ] {
                                    ui.selectable_value(&mut self.surround, option, surround_label(option));
                                }
                            });

                        ui.add_space(7.0);
                        ui.columns(2, |cols| {
                            cols[0].label(RichText::new("码率 kbps").size(11.0).strong().color(c(COL_MUTED)));
                            cols[0].add_space(4.0);
                            cols[0].add(egui::DragValue::new(&mut self.bitrate).range(64..=2048).speed(8));
                            cols[1].label(RichText::new("并发任务数").size(11.0).strong().color(c(COL_MUTED)));
                            cols[1].add_space(4.0);
                            egui::ComboBox::from_id_salt("parallel_combo")
                                .width(cols[1].available_width())
                                .selected_text(format!("{}", self.parallelism))
                                .show_ui(&mut cols[1], |ui| {
                                    for n in [1usize, 2, 3, 4, 6, 8, 10, 12] {
                                        ui.selectable_value(&mut self.parallelism, n, format!("{n}"));
                                    }
                                });
                        });

                        ui.add_space(7.0);
                        ui.label(RichText::new("采样率").size(11.0).strong().color(c(COL_MUTED)));
                        ui.add_space(4.0);
                        let rate_label = |r: i32| match r {
                            48_000 => "48000 Hz（环绕格式通用）",
                            44_100 => "44100 Hz（CD 规格）",
                            96_000 => "96000 Hz（高解析）",
                            0 => "保持负载原始采样率",
                            _ => "自定义",
                        };
                        egui::ComboBox::from_id_salt("rate_combo")
                            .width(ui.available_width())
                            .selected_text(rate_label(self.sample_rate))
                            .show_ui(ui, |ui| {
                                for option in [48_000, 44_100, 96_000, 0] {
                                    ui.selectable_value(&mut self.sample_rate, option, rate_label(option));
                                }
                            });
                    });

                // ---- Content card ----
                ui.add_space(7.0);
                egui::Frame::new()
                    .fill(c(0x0E1522))
                    .stroke(Stroke::new(1.0_f32, c(0x1A2536)))
                    .corner_radius(CornerRadius::same(11))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.label(RichText::new("封面来源").size(11.0).strong().color(c(COL_MUTED)));
                        ui.add_space(4.0);
                        let cover_label = |m: CoverMode| match m {
                            CoverMode::OnlineThenEmbedded => "在线优先，失败用内嵌封面",
                            CoverMode::Embedded => "仅用内嵌封面",
                            CoverMode::Online => "仅在线获取（网易云等）",
                            CoverMode::None => "不写入封面",
                        };
                        egui::ComboBox::from_id_salt("cover_combo")
                            .width(ui.available_width())
                            .selected_text(cover_label(self.cover))
                            .show_ui(ui, |ui| {
                                for option in [CoverMode::OnlineThenEmbedded, CoverMode::Embedded, CoverMode::Online, CoverMode::None] {
                                    ui.selectable_value(&mut self.cover, option, cover_label(option));
                                }
                            });

                        ui.add_space(7.0);
                        ui.label(RichText::new("歌词").size(11.0).strong().color(c(COL_MUTED)));
                        ui.add_space(4.0);
                        let lyrics_label = |m: LyricsMode| match m {
                            LyricsMode::Sidecar => "写入内嵌标签 + 同目录 .lrc",
                            LyricsMode::None => "不写入歌词",
                        };
                        egui::ComboBox::from_id_salt("lyrics_combo")
                            .width(ui.available_width())
                            .selected_text(lyrics_label(self.lyrics))
                            .show_ui(ui, |ui| {
                                for option in [LyricsMode::Sidecar, LyricsMode::None] {
                                    ui.selectable_value(&mut self.lyrics, option, lyrics_label(option));
                                }
                            });

                        ui.add_space(7.0);
                        ui.label(RichText::new("输出文件夹").size(11.0).strong().color(c(COL_MUTED)));
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let edit_w = (ui.available_width() - 64.0).max(80.0);
                            ui.add(
                                egui::TextEdit::singleline(&mut self.output_dir)
                                    .hint_text("留空输出到源文件同目录")
                                    .desired_width(edit_w),
                            );
                            if draw_button(ui, 0.0, 28.0, "选择", Icon::None, BtnKind::Secondary, true).clicked() {
                                self.pick_output_dir();
                            }
                        });
                    });

                // ---- Advanced ----
                ui.add_space(7.0);
                egui::CollapsingHeader::new(RichText::new("高级设置").size(12.0).strong().color(c(COL_TEXT_SOFT)))
                    .id_salt("advanced")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.checkbox(&mut self.reencode, RichText::new("强制重新编码").color(c(COL_TEXT_SOFT)).size(12.0));
                        hint(ui, "选择具体编码项（如 AAC）时会自动按该编码转码，不受此开关影响。");

                        if self.reencode {
                            section_title(ui, "硬件加速");
                            egui::ComboBox::from_id_salt("hw_combo")
                                .width(ui.available_width())
                                .selected_text(Self::hardware_label(self.hardware))
                                .show_ui(ui, |ui| {
                                    let modes = self.hardware_modes.clone();
                                    for mode in modes {
                                        ui.selectable_value(&mut self.hardware, mode, Self::hardware_label(mode));
                                    }
                                });
                            hint(ui, &self.hardware_summary);
                        }

                        if self.is_flac_selected() {
                            section_title(ui, "FLAC 压缩级别（0 最快，12 最小）");
                            ui.add(egui::Slider::new(&mut self.flac_level, 0..=12));
                        }

                        ui.add_space(6.0);
                        ui.checkbox(&mut self.extract_es, RichText::new("提取裸基本流（.av3a 等）").size(12.0).color(c(COL_TEXT_SOFT)));
                        ui.checkbox(&mut self.keep_temp, RichText::new("保留临时文件（排查用）").size(12.0).color(c(COL_TEXT_SOFT)));
                    });

                ui.add_space(8.0);
            });
        });
    }
}

/// One modern queue row painted directly: checkbox, title, status pill, size, detail and a thin
/// progress bar.
fn draw_track_row(ui: &mut egui::Ui, item: &mut TrackItem) {
    let width = ui.available_width();
    let height = 76.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let hovered = ui.rect_contains_pointer(rect);

    let (cb_rect, cb_hovered) = {
        let cb_rect = Rect::from_min_size(rect.min + Vec2::new(14.0, 15.0), Vec2::new(18.0, 18.0));
        let cb_response = ui.interact(cb_rect, ui.id().with(("track_cb", &item.path)), Sense::click());
        if cb_response.clicked() {
            item.selected = !item.selected;
        }
        if cb_response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        (cb_rect, cb_response.hovered())
    };

    let painter = ui.painter().with_clip_rect(rect);
    let radius = CornerRadius::same(12);
    painter.rect_filled(rect, radius, if hovered { c(0x15203A) } else { c(COL_CARD) });
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, if item.selected { c(0x2A4068) } else { c(COL_BORDER) }),
        StrokeKind::Inside,
    );
    paint_checkbox(&painter, cb_rect, item.selected, cb_hovered);

    let right_pad = 14.0;
    let text_x = rect.left() + 44.0;
    let right_edge = rect.right() - right_pad;

    // Status pill (top right) and size (below it).
    let (fg, bg, border) = status_colors(&item.status);
    let pill_w = paint_pill(&painter, Pos2::new(right_edge, rect.top() + 12.0), &item.status, c(fg), c(bg), c(border));
    painter.text(
        Pos2::new(right_edge, rect.top() + 42.0),
        Align2::RIGHT_CENTER,
        item.size_display(),
        FontId::proportional(10.5),
        c(COL_FAINT),
    );

    let text_max_w = (right_edge - pill_w - 10.0 - text_x).max(60.0);
    let name = fit_text(&item.file_name, 13.5, text_max_w);
    painter.text(Pos2::new(text_x, rect.top() + 20.0), Align2::LEFT_CENTER, name, FontId::proportional(13.5), c(0xEAF1FB));

    let detail_max_w = (right_edge - 60.0 - text_x).max(60.0);
    let detail = fit_text(&item.detail, 11.5, detail_max_w);
    painter.text(Pos2::new(text_x, rect.top() + 40.0), Align2::LEFT_CENTER, detail, FontId::proportional(11.5), c(COL_MUTED));

    // Thin progress bar along the bottom of the card.
    let bar_rect = Rect::from_min_max(Pos2::new(text_x, rect.bottom() - 12.0), Pos2::new(right_edge, rect.bottom() - 8.0));
    let show_bar = item.progress > 0.0 || item.status == "转换中" || item.status == "完成" || item.status == "失败";
    if show_bar {
        painter.rect_filled(bar_rect, CornerRadius::same(2), c(0x1B2638));
        let frac = (item.progress / 100.0).clamp(0.0, 1.0);
        if frac > 0.0 {
            let fill = if item.status == "完成" {
                c(COL_GREEN)
            } else if item.status == "失败" {
                c(COL_RED)
            } else {
                c(COL_ACCENT)
            };
            let filled = Rect::from_min_size(bar_rect.min, Vec2::new((bar_rect.width() * frac).max(2.0), bar_rect.height()));
            painter.rect_filled(filled, CornerRadius::same(2), fill);
        }
    }
}

// ---------------------------------------------------------------------------
// Fonts & visuals
// ---------------------------------------------------------------------------

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        "C:\\Windows\\Fonts\\msyh.ttc",
        "C:\\Windows\\Fonts\\msyh.ttf",
        "C:\\Windows\\Fonts\\simhei.ttf",
        "C:\\Windows\\Fonts\\simsun.ttc",
        "/System/Library/Fonts/PingFang.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
    ];
    for candidate in candidates {
        if let Ok(bytes) = std::fs::read(candidate) {
            fonts.font_data.insert("cjk".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts.families.entry(FontFamily::Proportional).or_default().insert(0, "cjk".to_owned());
            fonts.families.entry(FontFamily::Monospace).or_default().push("cjk".to_owned());
            break;
        }
    }
    ctx.set_fonts(fonts);
}

fn install_visuals(ctx: &egui::Context) {
    // Pin the theme to dark first: eframe follows the system theme by default, which would
    // replace the custom dark visuals with the light preset on a light-themed Windows.
    ctx.set_theme(egui::ThemePreference::Dark);
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = c(COL_BG);
    visuals.window_fill = c(COL_CARD);
    visuals.extreme_bg_color = c(0x0D1523);
    visuals.faint_bg_color = c(0x121A28);
    visuals.override_text_color = Some(c(COL_TEXT));
    visuals.window_stroke = Stroke::new(1.0_f32, c(COL_BORDER_HI));
    visuals.selection.bg_fill = c(0x2B4A86);
    visuals.selection.stroke = Stroke::new(1.0_f32, c(0xBFD7FF));

    let w = &mut visuals.widgets;
    for widget in [&mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open, &mut w.noninteractive] {
        widget.corner_radius = CornerRadius::same(8);
    }
    w.inactive.bg_fill = c(0x162033);
    w.inactive.weak_bg_fill = c(0x162033);
    w.inactive.bg_stroke = Stroke::new(1.0_f32, c(0x27364D));
    w.inactive.fg_stroke = Stroke::new(1.0_f32, c(COL_TEXT));
    w.hovered.bg_fill = c(0x1E2B42);
    w.hovered.weak_bg_fill = c(0x1E2B42);
    w.hovered.bg_stroke = Stroke::new(1.0_f32, c(0x3B5278));
    w.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    w.active.bg_fill = c(COL_ACCENT_LO);
    w.active.weak_bg_fill = c(COL_ACCENT_LO);
    w.active.bg_stroke = Stroke::new(1.0_f32, c(0x60A5FA));
    w.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    w.noninteractive.bg_fill = c(0x111A29);
    w.noninteractive.weak_bg_fill = c(0x111A29);
    w.noninteractive.bg_stroke = Stroke::new(1.0_f32, c(0x233047));
    w.noninteractive.fg_stroke = Stroke::new(1.0_f32, c(COL_TEXT));
    ctx.set_visuals(visuals);

    ctx.style_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        style.spacing.combo_width = 120.0;
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.floating = true;
        style.spacing.interact_size.y = 26.0;
        use egui::{FontId as F, TextStyle};
        style.text_styles.insert(TextStyle::Body, F::proportional(13.0));
        style.text_styles.insert(TextStyle::Button, F::proportional(12.5));
        style.text_styles.insert(TextStyle::Small, F::proportional(10.5));
        style.text_styles.insert(TextStyle::Monospace, F::monospace(11.0));
        style.text_styles.insert(TextStyle::Heading, F::proportional(20.0));
    });
}

fn main() -> eframe::Result<()> {
    // 128x128 RGBA icon (same artwork as the .ico embedded in the executable).
    let icon = egui::IconData {
        rgba: include_bytes!("../assets/icon_128.rgba").to_vec(),
        width: 128,
        height: 128,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 800.0])
            .with_min_inner_size([960.0, 680.0])
            .with_title("VividCar · 车载音乐转换器")
            .with_icon(icon)
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        "VividCar",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}
