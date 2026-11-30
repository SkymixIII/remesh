//! remesh-gui : interface graphique du remaillage en quads.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")] // pas de console sous Windows

mod theme;
mod viewer;

use eframe::egui::{self, Color32, RichText};
use remesh::mesh::{PolyMesh, Shading};
use remesh::{Options, io};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;
use theme::*;
use viewer::Viewer;

fn main() -> eframe::Result {
    let start_file = std::env::args().nth(1).map(PathBuf::from);
    // On tente d'abord avec l'anticrénelage (MSAA) ; certaines cartes graphiques ne le
    // proposent pas : on relance alors sans.
    let first = run(4, start_file.clone());
    if first.is_err() { run(0, start_file) } else { first }
}

fn run(multisampling: u16, start_file: Option<PathBuf>) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("remesh : quad remesh")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([800.0, 500.0])
            .with_drag_and_drop(true),
        depth_buffer: 24,
        multisampling,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "remesh",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let mut app = App::new(cc.egui_ctx.clone());
            if let Some(p) = start_file {
                app.open(p);
            }
            Ok(Box::new(app))
        }),
    )
}

enum Msg {
    Loaded(PathBuf, PolyMesh, f64),
    Log(String),
    Done(PolyMesh, f64),
    Error(String),
}

#[derive(PartialEq, Clone, Copy)]
enum Show {
    Original,
    Result,
}

struct App {
    ctx: egui::Context,
    opts: Options,
    input_path: Option<PathBuf>,
    input: Option<Arc<PolyMesh>>,
    result: Option<Arc<PolyMesh>>,
    show: Show,
    viewer: Viewer,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    busy: Option<(String, Instant)>,
    progress: f32,
    log: Vec<String>,
    status: (String, Color32),
    last_time: Option<f64>,
    auto_screenshot: Option<(PathBuf, u32)>,
    /// Densité adaptative : activée, et intensité choisie (gardée quand on décoche).
    adaptive_on: bool,
    adaptive_strength: f64,
}

const STEPS: [&str; 7] =
    ["Nettoyage", "Raffinement", "Hiérarchie", "Orientation", "Position", "Extraction", "Textures"];

impl App {
    fn new(ctx: egui::Context) -> Self {
        let (tx, rx) = channel();
        App {
            ctx,
            opts: Options::default(),
            input_path: None,
            input: None,
            result: None,
            show: Show::Original,
            viewer: Viewer::default(),
            tx,
            rx,
            busy: None,
            progress: 0.0,
            log: Vec::new(),
            status: ("Ouvre un scan (.obj, .glb, .fbx) ou glisse-le dans la fenêtre.".into(), TEXT_WEAK),
            last_time: None,
            auto_screenshot: std::env::var_os("REMESH_GUI_SCREENSHOT").map(|p| (PathBuf::from(p), 0)),
            adaptive_on: std::env::var_os("REMESH_GUI_ADAPTIVE").is_some(),
            adaptive_strength: 0.5,
        }
    }

    fn open(&mut self, path: PathBuf) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some((format!("Lecture de {}…", file_name(&path)), Instant::now()));
        self.progress = 0.0;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            let msg = match io::load(&path) {
                Ok(m) => Msg::Loaded(path, m, t.elapsed().as_secs_f64()),
                Err(e) => Msg::Error(format!("{e:#}")),
            };
            tx.send(msg).ok();
            ctx.request_repaint();
        });
    }

    fn open_dialog(&mut self) {
        if let Some(p) = rfd::FileDialog::new()
            .set_title("Ouvrir un scan")
            .add_filter("Maillages 3D", &["obj", "glb", "gltf", "fbx"])
            .pick_file()
        {
            self.open(p);
        }
    }

    fn start_remesh(&mut self) {
        let Some(input) = self.input.clone() else { return };
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(("Remaillage…".into(), Instant::now()));
        self.progress = 0.0;
        self.log.clear();
        self.opts.adaptive = if self.adaptive_on { self.adaptive_strength } else { 0.0 };
        let opts = self.opts.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            let log_tx = tx.clone();
            let log_ctx = ctx.clone();
            let log = move |s: String| {
                log_tx.send(Msg::Log(s)).ok();
                log_ctx.request_repaint();
            };
            let msg = match remesh::remesh(&input, &opts, &log) {
                Ok(m) => Msg::Done(m, t.elapsed().as_secs_f64()),
                Err(e) => Msg::Error(format!("{e:#}")),
            };
            tx.send(msg).ok();
            ctx.request_repaint();
        });
    }

    fn export_dialog(&mut self) {
        let Some(result) = self.result.clone() else { return };
        let stem =
            self.input_path.as_ref().and_then(|p| p.file_stem()).and_then(|s| s.to_str()).unwrap_or("mesh").to_string();
        // Avec textures, le FBX garde les quads et branche tout seul couleur + normales dans Blender.
        let textured = result.look.materials.iter().any(|m| m.texture.is_some());
        let ext = if textured { "fbx" } else { "obj" };
        let mut dlg =
            rfd::FileDialog::new().set_title("Exporter le maillage").set_file_name(format!("{stem}_remesh.{ext}"));
        dlg = if textured {
            dlg.add_filter("FBX (quads + textures, conseillé)", &["fbx"])
                .add_filter("OBJ + MTL (quads, couleur seulement)", &["obj"])
                .add_filter("GLB (textures intégrées, triangles)", &["glb"])
        } else {
            dlg.add_filter("OBJ (conseillé pour Blender)", &["obj"])
                .add_filter("FBX", &["fbx"])
                .add_filter("GLB (triangles)", &["glb"])
        };
        if let Some(dir) = self.input_path.as_ref().and_then(|p| p.parent()) {
            dlg = dlg.set_directory(dir);
        }
        if let Some(mut p) = dlg.save_file() {
            if p.extension().is_none() {
                p.set_extension(ext);
            }
            match io::save(&p, &result) {
                Ok(()) => {
                    let extra = if textured && !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb")) {
                        " (+ textures PNG à côté : garde-les dans le même dossier)"
                    } else {
                        ""
                    };
                    self.status = (format!("Exporté : {}{extra}", p.display()), OK)
                }
                Err(e) => self.status = (format!("Échec de l'export : {e:#}"), ERR),
            }
        }
    }

    fn poll(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Loaded(path, mesh, secs) => {
                    self.status = (
                        format!(
                            "{} chargé : {} sommets, {} faces ({secs:.2} s)",
                            file_name(&path),
                            fmt_int(mesh.positions.len()),
                            fmt_int(mesh.faces.len())
                        ),
                        TEXT_WEAK,
                    );
                    self.input_path = Some(path);
                    self.input = Some(Arc::new(mesh));
                    self.result = None;
                    self.show = Show::Original;
                    self.viewer.set_mesh(self.input.as_deref());
                    self.viewer.wireframe = self.input.as_ref().is_some_and(|m| m.faces.len() < 300_000);
                    self.viewer.reset_camera();
                    self.busy = None;
                    self.last_time = None;
                    if self.auto_screenshot.is_some() {
                        self.start_remesh();
                    }
                }
                Msg::Log(s) => {
                    if let Some(i) = STEPS.iter().position(|st| s.starts_with(st)) {
                        let textured = self.opts.textures && self.input.as_ref().is_some_and(|m| m.look.has_color());
                        let n = if textured { STEPS.len() } else { STEPS.len() - 1 };
                        self.progress = ((i + 1) as f32 / n as f32).min(1.0);
                    }
                    self.log.push(s);
                }
                Msg::Done(mesh, secs) => {
                    let (t, q, o) = mesh.face_stats();
                    self.status = (
                        format!(
                            "Terminé en {secs:.2} s : {} faces ({} quads, {} triangles, {} autres)",
                            fmt_int(mesh.faces.len()),
                            fmt_int(q),
                            fmt_int(t),
                            fmt_int(o)
                        ),
                        OK,
                    );
                    self.result = Some(Arc::new(mesh));
                    self.show = Show::Result;
                    self.viewer.set_mesh(self.result.as_deref());
                    self.viewer.wireframe = true;
                    self.busy = None;
                    self.last_time = Some(secs);
                }
                Msg::Error(e) => {
                    self.status = (format!("Erreur : {e}"), ERR);
                    self.busy = None;
                }
            }
        }
    }

    fn set_show(&mut self, s: Show) {
        if self.show != s {
            self.show = s;
            let m = match s {
                Show::Original => self.input.as_deref(),
                Show::Result => self.result.as_deref(),
            };
            self.viewer.set_mesh(m);
        }
    }

    // ------------------------------------------------------------------ interface

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            logo(ui);
            ui.label(RichText::new("remesh").strong().size(15.0).color(Color32::WHITE));
            ui.add_space(12.0);
            if ui.add(egui::Button::new("Ouvrir…")).on_hover_text("Ctrl+O").clicked() {
                self.open_dialog();
            }
            let can_export = self.result.is_some() && self.busy.is_none();
            if ui.add_enabled(can_export, egui::Button::new("Exporter…")).on_hover_text("Ctrl+E").clicked() {
                self.export_dialog();
            }
            if let Some(p) = &self.input_path {
                ui.add_space(12.0);
                ui.label(RichText::new(file_name(p)).color(TEXT_WEAK)).on_hover_text(p.display().to_string());
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.available_width() > 900.0 {
                ui.label(
                    RichText::new(
                        "Glisser : tourner · Clic droit : déplacer · Molette : zoom · Double-clic : recentrer",
                    )
                    .color(TEXT_WEAK)
                    .small(),
                );
                ui.add_space(16.0);
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                if let Some((what, t0)) = &self.busy {
                    ui.spinner();
                    ui.label(format!("{what} {:.1} s", t0.elapsed().as_secs_f32()));
                    ui.add(egui::ProgressBar::new(self.progress).desired_width(180.0).desired_height(10.0));
                    if let Some(l) = self.log.last() {
                        ui.label(RichText::new(l.split(':').next().unwrap_or("").trim()).color(TEXT_WEAK));
                    }
                } else {
                    // Une seule ligne, coupée si trop longue ; le texte complet s'affiche au survol.
                    ui.add(egui::Label::new(RichText::new(&self.status.0).color(self.status.1)).truncate())
                        .on_hover_text(&self.status.0);
                }
            });
        });
    }

    fn properties(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy.is_some();
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(6.0);
            section(ui, "Fichier", true, |ui| {
                match (&self.input_path, &self.input) {
                    (Some(p), Some(m)) => {
                        ui.label(RichText::new(file_name(p)).strong());
                        stat_row(ui, "Sommets", &fmt_int(m.positions.len()));
                        stat_row(ui, "Faces", &fmt_int(m.faces.len()));
                    }
                    _ => {
                        ui.label(RichText::new("Aucun fichier").color(TEXT_WEAK));
                    }
                }
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Ouvrir un scan…").min_size(egui::vec2(ui.available_width(), 26.0)),
                    )
                    .clicked()
                {
                    self.open_dialog();
                }
            });

            section(ui, "Remaillage", true, |ui| {
                ui.label("Nombre de faces visé");
                ui.add(
                    egui::Slider::new(&mut self.opts.faces, 100..=200_000)
                        .logarithmic(true)
                        .integer()
                        .custom_formatter(|v, _| fmt_int(v as usize)),
                );
                ui.horizontal(|ui| {
                    for n in [1000, 5000, 20000, 50000] {
                        if ui.selectable_label(self.opts.faces == n, RichText::new(short_int(n)).small()).clicked() {
                            self.opts.faces = n;
                        }
                    }
                });
                ui.add_space(4.0);
                ui.label("Type de faces");
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.opts.quad_dominant, false, "100 % quads")
                        .on_hover_text("Que des quadrilatères (idéal pour Blender, subdivision, sculpture)");
                    ui.selectable_value(&mut self.opts.quad_dominant, true, "Quads + triangles")
                        .on_hover_text("Faces plus grandes, quelques triangles");
                });
                ui.add_space(4.0);
                ui.checkbox(&mut self.adaptive_on, "Densité adaptative").on_hover_text(
                    "Petits quads dans les zones anguleuses ou très courbées, grands quads sur les zones plates \
                     (le nombre total de faces reste à peu près le même)",
                );
                ui.add_enabled_ui(self.adaptive_on, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Intensité");
                        ui.add(egui::Slider::new(&mut self.adaptive_strength, 0.1..=1.0).max_decimals(2));
                    });
                });
            });

            section(ui, "Nettoyage du scan", true, |ui| {
                ui.checkbox(&mut self.opts.clean, "Réparer le scan avant")
                    .on_hover_text("Doublons, faces plates, arêtes non-manifold, faces retournées, débris");
                ui.add_enabled_ui(self.opts.clean, |ui| {
                    ui.label("Supprimer les débris plus petits que");
                    let mut pct = self.opts.min_component * 100.0;
                    if ui.add(egui::Slider::new(&mut pct, 0.0..=10.0).suffix(" %").max_decimals(1)).changed() {
                        self.opts.min_component = pct / 100.0;
                    }
                });
            });

            section(ui, "Ombrage", true, |ui| {
                let before = self.opts.shading;
                let auto_angle = match self.opts.shading {
                    Shading::Auto(a) => a,
                    _ => 30.0,
                };
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.opts.shading, Shading::Auto(auto_angle), "Auto")
                        .on_hover_text("Lisse, mais les arêtes vives restent nettes (comme « Shade Auto Smooth »)");
                    ui.selectable_value(&mut self.opts.shading, Shading::Smooth, "Lisse")
                        .on_hover_text("Tout lisse (« Shade Smooth »)");
                    ui.selectable_value(&mut self.opts.shading, Shading::Flat, "Net")
                        .on_hover_text("Facettes visibles (« Shade Flat »)");
                });
                if let Shading::Auto(mut a) = self.opts.shading {
                    ui.horizontal(|ui| {
                        ui.label("Angle");
                        if ui.add(egui::Slider::new(&mut a, 1.0..=180.0).suffix("°").integer()).changed() {
                            self.opts.shading = Shading::Auto(a);
                        }
                    });
                }
                ui.label(
                    RichText::new("Pour lisser la forme elle-même : « Lissage final des quads » dans Avancé.")
                        .small()
                        .color(TEXT_WEAK),
                );
                // Changement immédiat sur le résultat déjà calculé (pas besoin de remailler).
                if self.opts.shading != before
                    && let Some(r) = &self.result
                {
                    let mut m = (**r).clone();
                    m.look.shading = self.opts.shading;
                    self.result = Some(Arc::new(m));
                    if self.show == Show::Result {
                        self.viewer.set_mesh(self.result.as_deref());
                    }
                }
            });

            section(ui, "Textures", true, |ui| {
                let has = self.input.as_ref().map(|m| m.look.has_color());
                match has {
                    None => ui.label(RichText::new("Ouvre un scan pour savoir s'il a une texture.").color(TEXT_WEAK)),
                    Some(true) => ui.label(RichText::new("Couleurs trouvées dans le scan").color(OK)),
                    Some(false) => {
                        ui.label(RichText::new("Ce scan n'a pas de couleur : rien à transférer.").color(TEXT_WEAK))
                    }
                };
                ui.add_enabled_ui(has != Some(false), |ui| {
                    ui.checkbox(&mut self.opts.textures, "Transférer la texture sur le résultat").on_hover_text(
                        "Déplie le nouveau maillage (UV) et y recopie la couleur du scan d'origine (bake)",
                    );
                    ui.add_enabled_ui(self.opts.textures, |ui| {
                        ui.label("Taille de la texture");
                        ui.horizontal(|ui| {
                            for (n, label) in [(1024, "1K"), (2048, "2K"), (4096, "4K")] {
                                ui.selectable_value(&mut self.opts.texture_size, n, label)
                                    .on_hover_text(format!("{n} x {n} pixels"));
                            }
                        });
                        ui.checkbox(&mut self.opts.normal_map, "Carte de normales (détails fins)")
                            .on_hover_text("Garde l'aspect des petits reliefs du scan perdus au remaillage");
                    });
                });
            });

            section(ui, "Avancé", false, |ui| {
                ui.label("Lissage des normales (scans bruités)");
                ui.add(egui::Slider::new(&mut self.opts.normal_smoothing, 0..=10));
                ui.label("Lissage final des quads");
                ui.add(egui::Slider::new(&mut self.opts.relax, 0..=20));
                ui.label("Qualité des champs (itérations)");
                ui.add(egui::Slider::new(&mut self.opts.iterations, 2..=30));
                ui.horizontal(|ui| {
                    ui.label("Variante");
                    ui.add(egui::DragValue::new(&mut self.opts.seed).range(1..=9999));
                });
                if ui.button("Valeurs par défaut").clicked() {
                    self.opts = Options { faces: self.opts.faces, ..Options::default() };
                }
            });

            ui.add_space(10.0);
            let enabled = self.input.is_some() && !busy;
            let w = ui.available_width();
            let btn = egui::Button::new(RichText::new("Remailler").strong().size(14.0).color(Color32::WHITE))
                .fill(if enabled { ACCENT } else { WIDGET })
                .min_size(egui::vec2(w, 34.0));
            if ui.add_enabled(enabled, btn).on_hover_text("Ctrl+Entrée").clicked() {
                self.start_remesh();
            }
            ui.add_space(4.0);
            let can_export = self.result.is_some() && !busy;
            if ui.add_enabled(can_export, egui::Button::new("Exporter…").min_size(egui::vec2(w, 28.0))).clicked() {
                self.export_dialog();
            }

            if let Some(r) = &self.result {
                ui.add_space(10.0);
                section(ui, "Résultat", true, |ui| {
                    let (t, q, o) = r.face_stats();
                    stat_row(ui, "Faces", &fmt_int(r.faces.len()));
                    stat_row(ui, "Quads", &format!("{} %", (100.0 * q as f64 / r.faces.len().max(1) as f64).round()));
                    if t + o > 0 {
                        stat_row(ui, "Triangles / autres", &format!("{} / {}", fmt_int(t), fmt_int(o)));
                    }
                    stat_row(ui, "Sommets", &fmt_int(r.positions.len()));
                    if let Some(s) = self.last_time {
                        stat_row(ui, "Temps", &format!("{s:.2} s"));
                    }
                });
            }
        });
    }

    fn viewport(&mut self, ui: &mut egui::Ui) {
        let rect = ui.available_rect_before_wrap();
        self.viewer.ui(ui, rect);

        // Barre d'outils flottante en haut de la vue.
        let bar =
            egui::Rect::from_min_size(rect.left_top() + egui::vec2(10.0, 10.0), egui::vec2(rect.width() - 20.0, 30.0));
        let mut child =
            ui.new_child(egui::UiBuilder::new().max_rect(bar).layout(egui::Layout::left_to_right(egui::Align::Center)));
        egui::Frame::new()
            .fill(Color32::from_rgba_unmultiplied(0x26, 0x26, 0x29, 0xe6))
            .corner_radius(6)
            .inner_margin(egui::Margin::symmetric(6, 3))
            .show(&mut child, |ui| {
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(self.input.is_some(), |ui| {
                        if ui.selectable_label(self.show == Show::Original, "Original").clicked() {
                            self.set_show(Show::Original);
                        }
                    });
                    ui.add_enabled_ui(self.result.is_some(), |ui| {
                        if ui.selectable_label(self.show == Show::Result, "Résultat").clicked() {
                            self.set_show(Show::Result);
                        }
                    });
                    ui.separator();
                    ui.toggle_value(&mut self.viewer.wireframe, "Fil de fer");
                    ui.add_enabled_ui(self.viewer.has_color(), |ui| {
                        ui.toggle_value(&mut self.viewer.show_color, "Couleurs")
                            .on_hover_text("Afficher la texture / les couleurs du maillage");
                    });
                    if ui.button("Recentrer").clicked() {
                        self.viewer.reset_camera();
                    }
                });
            });

        if self.status.1 == ERR && self.busy.is_none() {
            let w = (rect.width() - 80.0).min(640.0);
            let card =
                egui::Rect::from_center_size(egui::pos2(rect.center().x, rect.top() + 90.0), egui::vec2(w, 10.0));
            let mut child =
                ui.new_child(egui::UiBuilder::new().max_rect(card).layout(egui::Layout::top_down(egui::Align::Min)));
            let mut close = false;
            egui::Frame::new()
                .fill(Color32::from_rgb(0x3a, 0x22, 0x24))
                .stroke(egui::Stroke::new(1.0, ERR))
                .corner_radius(6)
                .inner_margin(egui::Margin::same(10))
                .show(&mut child, |ui| {
                    ui.set_width(w - 20.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Impossible de continuer").strong().color(ERR));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            close = ui.small_button("Fermer").clicked();
                        });
                    });
                    let msg = self.status.0.trim_start_matches("Erreur : ");
                    let mut chars = msg.chars();
                    let msg =
                        chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
                    ui.add(egui::Label::new(msg).wrap());
                });
            if close {
                self.status = (String::new(), TEXT_WEAK);
            }
        }
        if !self.viewer.has_mesh() {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Glisse un fichier .obj, .glb ou .fbx ici\nou clique sur « Ouvrir… »",
                egui::FontId::proportional(18.0),
                Color32::from_rgb(0xa0, 0xa0, 0xa8),
            );
        }
        if let Some(e) = self.viewer.error() {
            ui.painter().text(
                rect.center_bottom() - egui::vec2(0.0, 40.0),
                egui::Align2::CENTER_CENTER,
                format!("Erreur OpenGL : {e}"),
                egui::FontId::proportional(13.0),
                ERR,
            );
        }
    }

    fn shortcuts_and_drops(&mut self, ctx: &egui::Context) {
        let (open, export, run, dropped) = ctx.input(|i| {
            (
                i.modifiers.command && i.key_pressed(egui::Key::O),
                i.modifiers.command && i.key_pressed(egui::Key::E),
                i.modifiers.command && i.key_pressed(egui::Key::Enter),
                i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).find(|p| !p.as_os_str().is_empty()),
            )
        });
        if open {
            self.open_dialog();
        }
        if export {
            self.export_dialog();
        }
        if run {
            self.start_remesh();
        }
        if let Some(p) = dropped {
            self.open(p);
        }
    }

    /// Outil de développement : capture d'écran automatique (variable REMESH_GUI_SCREENSHOT).
    fn auto_screenshot(&mut self, ctx: &egui::Context) {
        let Some((path, frames)) = &mut self.auto_screenshot else { return };
        if (self.result.is_none() && self.status.1 != ERR) || self.busy.is_some() {
            ctx.request_repaint();
            return;
        }
        *frames += 1;
        ctx.request_repaint();
        if *frames == 5 {
            let path = path.clone();
            let ctx2 = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                let mut ppm = format!("P6 {} {} 255\n", img.size[0], img.size[1]).into_bytes();
                for p in &img.pixels {
                    ppm.extend_from_slice(&[p.r(), p.g(), p.b()]);
                }
                std::fs::write(&path, ppm).ok();
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            })));
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        self.shortcuts_and_drops(ctx);
        if self.busy.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        self.auto_screenshot(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::top("barre")
            .exact_size(38.0)
            .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(10, 4)))
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("etat")
            .exact_size(28.0)
            .frame(egui::Frame::new().fill(BG).inner_margin(egui::Margin::symmetric(10, 2)))
            .show(ui, |ui| self.status_bar(ui));
        egui::Panel::right("proprietes")
            .default_size(300.0)
            .size_range(240.0..=480.0)
            .frame(egui::Frame::new().fill(PANEL).inner_margin(egui::Margin::symmetric(10, 4)))
            .show(ui, |ui| self.properties(ui));
        egui::CentralPanel::no_frame().show(ui, |ui| self.viewport(ui));
    }

    fn clear_color(&self, _v: &egui::Visuals) -> [f32; 4] {
        [0.11, 0.11, 0.12, 1.0]
    }
}

// ---------------------------------------------------------------------- petits outils

/// Section repliable façon « panneau » Blender.
fn section(ui: &mut egui::Ui, title: &str, open: bool, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(SECTION).corner_radius(6).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        egui::CollapsingHeader::new(RichText::new(title).strong()).default_open(open).show_unindented(ui, |ui| {
            ui.add_space(2.0);
            add(ui);
        });
    });
    ui.add_space(6.0);
}

/// Petit logo : une grille de 2 x 2 quads.
fn logo(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
    let p = ui.painter();
    let s = 8.0;
    for (i, col) in
        [ACCENT, Color32::from_rgb(0x8f, 0xb4, 0xe8), Color32::from_rgb(0x8f, 0xb4, 0xe8), ACCENT].iter().enumerate()
    {
        let o = rect.min + egui::vec2((i % 2) as f32 * (s + 2.0), (i / 2) as f32 * (s + 2.0));
        p.rect_filled(egui::Rect::from_min_size(o, egui::vec2(s, s)), 2.0, *col);
    }
}

fn stat_row(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(TEXT_WEAK));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(value));
    });
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// 12345 -> "12 345"
fn fmt_int(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

fn short_int(n: usize) -> String {
    if n >= 1000 { format!("{} k", n / 1000) } else { n.to_string() }
}
