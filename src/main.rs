//! LiteMotion — load a shared Alight Motion / Ultra Motion preset and render it
//! on the GPU, at the preset's export resolution.

mod effect;
mod gpu;
mod preset;
mod share;

use effect::{Effect, ParseOutcome};
use gpu::{Gpu, SceneSnapshot, VideoJob, Viewport};
use preset::Scene;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

const EXPORT_FPS: f32 = 60.0;

struct App {
    gpu: Arc<Mutex<Gpu>>,
    effects: Arc<HashMap<String, Arc<Effect>>>,
    scene: Option<Arc<Scene>>,
    scene_path: Option<PathBuf>,
    media: Arc<HashMap<String, Arc<image::RgbaImage>>>,
    url: String,
    time_ms: f32,
    playing: bool,
    status: String,
    selected: Option<usize>,
    pending_png: Option<PathBuf>,
    pending_mp4: Option<PathBuf>,
    exporting: bool,
    auto: Option<AutoTask>,
}

struct AutoTask {
    preset: PathBuf,
    out: PathBuf,
    video: bool,
    started: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let gl = cc.gl.as_ref().expect("glow backend").clone();
        let assets = assets_root();
        let mut gpu = Gpu::new(&gl);
        gpu.set_assets_root(assets.join("effects"));

        let mut effects = HashMap::new();
        let mut encrypted = 0usize;
        let mut skipped = 0usize;
        if let Ok(dir) = std::fs::read_dir(assets.join("effects")) {
            for entry in dir.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("xml") {
                    continue;
                }
                match effect::parse(&path) {
                    ParseOutcome::Ok(e) => {
                        if e.has_vertex {
                            skipped += 1;
                        } else {
                            effects.insert(e.id.clone(), Arc::from(e));
                        }
                    }
                    ParseOutcome::Encrypted => encrypted += 1,
                    ParseOutcome::Invalid(_) => skipped += 1,
                }
            }
        }
        let ready = effects.len();

        Self {
            gpu: Arc::new(Mutex::new(gpu)),
            effects: Arc::new(effects),
            scene: None,
            scene_path: None,
            media: Arc::new(HashMap::new()),
            url: String::new(),
            time_ms: 0.0,
            playing: true,
            status: format!(
                "{ready} efek shader siap, {encrypted} terenkripsi, {skipped} dilewati. Buka preset untuk mulai."
            ),
            selected: None,
            pending_png: None,
            pending_mp4: None,
            exporting: false,
            auto: None,
        }
    }

    fn load_path(&mut self, path: PathBuf) {
        match preset::parse_file(&path) {
            Ok(scene) => self.set_scene(scene, Some(path)),
            Err(e) => self.status = format!("Gagal membaca preset: {e}"),
        }
    }

    fn load_url(&mut self) {
        let url = self.url.trim().to_string();
        if url.is_empty() {
            return;
        }
        if share::is_share_url(&url) {
            match share::fetch(&url) {
                Ok(path) => {
                    self.load_path(path);
                    if self.scene.is_some() {
                        self.status.push_str(" · dari link share");
                    }
                }
                Err(e) => self.status = format!("Gagal memuat link share: {e}"),
            }
            return;
        }
        let tmp = std::env::temp_dir().join("litemotion_preset.xml");
        let out = Command::new("curl")
            .args(["-sL", "--max-time", "60", "-A", "LiteMotion", "-o"])
            .arg(&tmp)
            .arg(&url)
            .output();
        match out {
            Ok(o) if o.status.success() => self.load_path(tmp),
            Ok(o) => self.status = format!("Unduh gagal ({}): {}", o.status, url),
            Err(e) => self.status = format!("curl tidak tersedia: {e}"),
        }
    }

    fn set_scene(&mut self, scene: Scene, path: Option<PathBuf>) {
        let dir = path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());

        let mut media = HashMap::new();
        let mut missing = 0usize;
        for m in &scene.media {
            match load_media(&dir, m) {
                Some(img) => {
                    media.insert(m.uri.clone(), Arc::new(img));
                }
                None => missing += 1,
            }
        }

        let mut used = 0usize;
        let mut unavailable = 0usize;
        let mut seen = std::collections::HashSet::new();
        for layer in &scene.layers {
            for e in &layer.effects {
                if !seen.insert(e.id.clone()) {
                    continue;
                }
                if self.effects.contains_key(&e.id) {
                    used += 1;
                } else {
                    unavailable += 1;
                }
            }
        }

        self.time_ms = 0.0;
        self.selected = None;
        self.status = format!(
            "{} — {}x{} @ {:.0}fps, {:.1}s · {} layer · {} efek dipakai ({} tak tersedia) · media tertemukan {}/{}",
            scene.title,
            scene.export_width,
            scene.export_height,
            scene.fps,
            scene.total_ms / 1000.0,
            scene.layers.len(),
            used,
            unavailable,
            scene.media.len() - missing,
            scene.media.len()
        );
        self.scene = Some(Arc::new(scene));
        self.scene_path = path;
        self.media = Arc::new(media);
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if self.exporting && self.pending_png.is_none() && self.pending_mp4.is_none() {
            self.exporting = false;
            self.status = "Export selesai.".to_string();
        }

        let ctx = ui.ctx().clone();

        if let Some(mut auto) = self.auto.take() {
            if self.scene.is_none() && !auto.started {
                let src = auto.preset.to_string_lossy().to_string();
                if share::is_share_url(&src) {
                    match share::fetch(&src) {
                        Ok(path) => self.load_path(path),
                        Err(e) => self.status = format!("Gagal memuat link share: {e}"),
                    }
                } else {
                    let preset = auto.preset.clone();
                    self.load_path(preset);
                }
                if self.scene.is_none() {
                    eprintln!("litemotion: {}", self.status);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    return;
                }
                eprintln!("litemotion: {}", self.status);
            }
            if !auto.started {
                auto.started = true;
                self.playing = false;
                if auto.video {
                    self.pending_mp4 = Some(auto.out.clone());
                } else {
                    self.pending_png = Some(auto.out.clone());
                }
            } else if self.pending_png.is_none() && self.pending_mp4.is_none() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
            self.auto = Some(auto);
        }

        let dt = ctx.input(|i| i.stable_dt).min(0.1);

        if self.playing {
            if let Some(scene) = &self.scene {
                self.time_ms += dt * 1000.0;
                if self.time_ms > scene.total_ms {
                    self.time_ms = 0.0;
                }
            }
        }

        egui::Panel::top("bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Open preset (.xml)").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("Alight Motion preset", &["xml"])
                        .pick_file()
                    {
                        self.load_path(path);
                    }
                }
                ui.add(
                    egui::TextEdit::singleline(&mut self.url)
                        .hint_text("paste link preset alightcreative…")
                        .desired_width(320.0),
                );
                if ui.button("Load URL").clicked() {
                    self.load_url();
                }
                ui.separator();
                ui.checkbox(&mut self.playing, "play");
            });
        });

        if let Some(scene_arc) = self.scene.clone() {
            let scene = scene_arc.as_ref();
            let total = scene.total_ms.max(1.0);
            let total_s = total / 1000.0;
            let export_w = scene.export_width;
            let export_h = scene.export_height;
            let fps = scene.fps;
            let title = scene.title.clone();

            egui::Panel::top("timeline").show(ui, |ui| {
                ui.horizontal(|ui| {
                    let mut t = self.time_ms / 1000.0;
                    if ui
                        .add(
                            egui::Slider::new(&mut t, 0.0..=total_s)
                                .show_value(true)
                                .text("detik"),
                        )
                        .changed()
                    {
                        self.time_ms = (t * 1000.0).clamp(0.0, total);
                    }
                    ui.label(format!("{:.1}/{:.1}s", self.time_ms / 1000.0, total_s));
                    ui.separator();
                    if ui.button("Export PNG").clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_file_name("litemotion.png")
                            .save_file()
                        {
                            self.pending_png = Some(path);
                            self.exporting = true;
                            self.status = "Mengekspor frame…".into();
                        }
                    }
                    if ui.button("Export MP4 60fps").clicked() {
                        if let Some(path) = rfd::FileDialog::new()
                            .set_file_name("litemotion.mp4")
                            .save_file()
                        {
                            self.pending_mp4 = Some(path);
                            self.exporting = true;
                            self.status = "Merender video… (jendela bisa membeku sementara)".into();
                        }
                    }
                });
            });

            egui::Panel::left("layers")
                .resizable(true)
                .default_size(260.0)
                .show(ui, |ui| {
                    ui.heading("Layer");
                    ui.label(format!("{title}"));
                    ui.separator();
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        for (i, l) in scene.layers.iter().enumerate() {
                            let active = self.time_ms >= l.start_ms && self.time_ms <= l.end_ms;
                            let text = format!(
                                "{}  [{}]  {}",
                                if l.label.is_empty() { &l.id } else { &l.label },
                                if l.is_text { "teks" } else { "bentuk" },
                                if active { "•" } else { "" }
                            );
                            if ui
                                .selectable_label(self.selected == Some(i), text)
                                .clicked()
                            {
                                self.selected = Some(i);
                            }
                        }
                    });
                });

            egui::Panel::right("info")
                .resizable(true)
                .default_size(300.0)
                .show(ui, |ui| {
                    ui.heading("Scene");
                    ui.label(format!(
                        "{export_w}x{export_h} · {:.0}fps · {:.1}s",
                        fps, total_s
                    ));
                    ui.label(format!(
                        "media: {} dimuat, {} hilang",
                        self.media.len(),
                        scene.media.len().saturating_sub(self.media.len())
                    ));
                    ui.separator();
                    if let Some(i) = self.selected {
                        if let Some(l) = scene.layers.get(i) {
                            ui.heading(if l.label.is_empty() { &l.id } else { &l.label });
                            ui.label(format!(
                                "{:.2}–{:.2}s",
                                l.start_ms / 1000.0,
                                l.end_ms / 1000.0
                            ));
                            if l.is_text {
                                ui.colored_label(
                                    egui::Color32::YELLOW,
                                    "Layer teks belum dirender (font menyusul).",
                                );
                            }
                            ui.separator();
                            for e in &l.effects {
                                let ok = self.effects.contains_key(&e.id);
                                let name = self
                                    .effects
                                    .get(&e.id)
                                    .map(|d| d.name.clone())
                                    .unwrap_or_else(|| e.id.rsplit('.').next().unwrap_or(&e.id).to_string());
                                ui.label(format!(
                                    "{} {name}",
                                    if ok { "✓" } else { "✕" }
                                ));
                            }
                        }
                    }
                    ui.separator();
                    ui.label(&self.status);
                });

            egui::CentralPanel::default().show(ui, |ui| {
                let avail = ui.available_size();
                let (rect, _) = ui.allocate_exact_size(avail, egui::Sense::hover());
                let scale = (rect.width() / export_w as f32)
                    .min(rect.height() / export_h as f32)
                    .max(0.01);
                let draw = egui::Rect::from_center_size(
                    rect.center(),
                    egui::vec2(export_w as f32 * scale, export_h as f32 * scale),
                );

                let frame = scene.frame_at(self.time_ms, &self.effects);
                let mp4 = self.pending_mp4.take().map(|path| VideoJob {
                    scene: scene_arc.clone(),
                    effects: self.effects.clone(),
                    path,
                    fps: EXPORT_FPS,
                    frames: ((total_s * EXPORT_FPS).round() as usize).max(1),
                });
                let snapshot = SceneSnapshot {
                    frame,
                    effects: self.effects.clone(),
                    media: self.media.clone(),
                    export_png: self.pending_png.take(),
                    export_mp4: mp4,
                };

                let gpu = self.gpu.clone();
                let callback = egui_glow::CallbackFn::new(move |info, painter| {
                    let vp = info.viewport_in_pixels();
                    if let Ok(mut g) = gpu.lock() {
                        g.paint_scene(
                            painter.gl(),
                            &snapshot,
                            Viewport {
                                x: vp.left_px,
                                y: vp.from_bottom_px,
                                w: vp.width_px,
                                h: vp.height_px,
                            },
                        );
                    }
                });
                ui.painter().add(egui::PaintCallback {
                    rect: draw,
                    callback: Arc::new(callback),
                });
            });
        } else {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(80.0);
                    ui.heading("LiteMotion");
                    ui.label("Buka file preset .xml atau tempel link preset, lalu tekan Load URL.");
                    ui.label("Render memakai GPU (OpenGL) di resolusi export preset.");
                    ui.separator();
                    ui.label(&self.status);
                });
            });
        }
    }
}

fn load_media(dir: &Path, m: &preset::Media) -> Option<image::RgbaImage> {
    let mut names = Vec::new();
    if !m.filename.is_empty() {
        names.push(m.filename.clone());
        names.push(m.filename.to_lowercase());
    }
    if !m.sig.is_empty() {
        let ext = Path::new(&m.filename)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("png");
        names.push(format!("{}.{}", m.sig, ext));
        names.push(format!("{}.{}", m.sig, ext.to_lowercase()));
    }
    if let Some(tail) = m.uri.rsplit(['/', ':']).next() {
        names.push(tail.to_string());
        names.push(tail.to_lowercase());
    }
    let mut candidates: Vec<PathBuf> = names.iter().map(|n| dir.join(n)).collect();
    // Extracted share packages may differ in case from the XML reference.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let p = e.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if names.iter().any(|n| n.eq_ignore_ascii_case(name)) {
                candidates.push(p);
            }
        }
    }
    candidates
        .into_iter()
        .find_map(|p| read_media(&p).map(|img| img))
}

fn read_media(path: &Path) -> Option<image::RgbaImage> {
    if let Ok(img) = image::open(path) {
        return Some(img.to_rgba8());
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if matches!(ext.as_str(), "mp4" | "mov" | "m4v" | "webm") {
        // shortcut: video shows its first frame; presets that animate video need
        // per-frame decoding.
        return video_first_frame(path);
    }
    None
}

fn video_first_frame(path: &Path) -> Option<image::RgbaImage> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", "0", "-i"])
        .arg(path)
        .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
        .output()
        .ok()?;
    if !out.status.success() || out.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&out.stdout).ok().map(|i| i.to_rgba8())
}

fn assets_root() -> PathBuf {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("assets"));
            candidates.push(dir.join("../../../assets"));
        }
    }
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets"));
    candidates
        .into_iter()
        .find(|p| p.join("effects").is_dir())
        .unwrap_or_else(|| PathBuf::from("assets"))
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    let auto = if args.len() >= 4 && (args[1] == "--render" || args[1] == "--video") {
        Some(AutoTask {
            preset: PathBuf::from(&args[2]),
            out: PathBuf::from(&args[3]),
            video: args[1] == "--video",
            started: false,
        })
    } else {
        None
    };
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 880.0])
            .with_title("LiteMotion"),
        ..Default::default()
    };
    eframe::run_native(
        "LiteMotion",
        options,
        Box::new(move |cc| {
            let mut app = App::new(cc);
            app.auto = auto;
            Ok(Box::new(app))
        }),
    )
}
