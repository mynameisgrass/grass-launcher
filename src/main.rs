#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;
mod models;

use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke, Vec2};
use engine::{launcher, modrinth, node};
use models::{base_data_dir, LauncherConfig, ModSearchResult, NodeManifest, UiEvent};
use reqwest::Client;
use std::collections::VecDeque;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

#[derive(PartialEq, Eq)]
enum CenterTab {
    Mods,
    Settings,
    Console,
}

struct GrassApp {
    rt: Runtime,
    client: Client,
    tx: UnboundedSender<UiEvent>,
    rx: UnboundedReceiver<UiEvent>,

    cfg: LauncherConfig,
    manifest: NodeManifest,
    node_online: bool,

    tab: CenterTab,
    custom_version: String,
    mod_search_query: String,
    mod_search_results: Vec<ModSearchResult>,
    searching_mods: bool,

    busy: bool,
    game_running: bool,
    progress_frac: f32,
    progress_stage: String,
    progress_detail: String,
    logs: VecDeque<String>,
    toast: Option<String>,
}

impl GrassApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_prism_theme(&cc.egui_ctx);

        let rt = Runtime::new().expect("tokio runtime");
        let client = Client::builder()
            .user_agent("GrassLauncher/1.0.0")
            .build()
            .expect("reqwest client");
        let (tx, rx) = mpsc::unbounded_channel();

        let cfg = load_config();
        let manifest = node::fallback_manifest();
        let custom_version = cfg.selected_version.clone();

        let app = Self {
            rt,
            client,
            tx,
            rx,
            cfg,
            manifest,
            node_online: false,
            tab: CenterTab::Mods,
            custom_version,
            mod_search_query: String::new(),
            mod_search_results: Vec::new(),
            searching_mods: false,
            busy: false,
            game_running: false,
            progress_frac: 0.0,
            progress_stage: "Ready to launch".into(),
            progress_detail: "Offline mode • No Mojang login required".into(),
            logs: VecDeque::from(["[GrassLauncher] Initialized. Syncing cloud1 node manifest...".to_string()]),
            toast: None,
        };
        app.refresh_manifest();
        app
    }

    fn push_log(&mut self, line: String) {
        if self.logs.len() >= 500 {
            self.logs.pop_front();
        }
        self.logs.push_back(line);
    }

    fn refresh_manifest(&self) {
        let client = self.client.clone();
        let url = self.cfg.node_url.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let (m, online) = node::fetch_manifest(&client, &url).await;
            let _ = tx.send(UiEvent::ManifestLoaded(m, online));
        });
    }

    fn trigger_launch(&mut self) {
        if self.busy || self.game_running {
            return;
        }
        save_config(&self.cfg);
        self.busy = true;
        self.progress_frac = 0.02;
        self.progress_stage = "Preparing launch...".into();
        self.toast = None;
        self.push_log(format!(
            "[Launch] Starting {} ({}) as '{}'",
            self.cfg.selected_version,
            if self.cfg.use_fabric { "Fabric" } else { "Vanilla" },
            self.cfg.username
        ));

        let client = self.client.clone();
        let cfg = self.cfg.clone();
        let manifest = self.manifest.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            if let Err(err) = launcher::prepare_and_launch(client, cfg, manifest, tx.clone()).await {
                let _ = tx.send(UiEvent::LaunchFailed(err));
            }
        });
    }

    fn trigger_mod_search(&mut self) {
        if self.mod_search_query.trim().is_empty() || self.searching_mods {
            return;
        }
        self.searching_mods = true;
        let client = self.client.clone();
        let query = self.mod_search_query.clone();
        let ver = self.cfg.selected_version.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let res = modrinth::search_mods(&client, &query, &ver).await;
            let _ = tx.send(UiEvent::SearchResults(res));
        });
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        let mut need_repaint = false;
        while let Ok(ev) = self.rx.try_recv() {
            need_repaint = true;
            match ev {
                UiEvent::ManifestLoaded(m, online) => {
                    self.node_online = online;
                    self.manifest = m;
                    self.push_log(if online {
                        "[Node] Synced live manifest from cloud1.".into()
                    } else {
                        "[Node] Cloud1 unreachable; using built-in fallback manifest.".into()
                    });
                }
                UiEvent::Progress { stage, fraction, detail } => {
                    self.progress_stage = stage;
                    self.progress_frac = fraction;
                    self.progress_detail = detail;
                }
                UiEvent::Log(line) => self.push_log(line),
                UiEvent::SearchResults(res) => {
                    self.searching_mods = false;
                    match res {
                        Ok(list) => self.mod_search_results = list,
                        Err(e) => self.toast = Some(e),
                    }
                }
                UiEvent::GameStarted(pid) => {
                    self.busy = false;
                    self.game_running = true;
                    self.progress_frac = 1.0;
                    self.progress_stage = format!("Minecraft running (PID {})", pid);
                    if self.cfg.close_on_launch {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
                UiEvent::GameExited(code) => {
                    self.busy = false;
                    self.game_running = false;
                    self.progress_frac = 0.0;
                    self.progress_stage = "Ready to launch".into();
                    self.push_log(format!("[Game] Exited with code {:?}", code));
                }
                UiEvent::LaunchFailed(err) => {
                    self.busy = false;
                    self.game_running = false;
                    self.progress_frac = 0.0;
                    self.progress_stage = "Launch failed".into();
                    self.toast = Some(err.clone());
                    self.push_log(format!("[ERROR] {}", err));
                    self.tab = CenterTab::Console;
                }
            }
        }
        if self.busy || self.searching_mods || need_repaint {
            ctx.request_repaint();
        }
    }
}

impl eframe::App for GrassApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);

        // Top Prism Toolbar
        egui::TopBottomPanel::top("toolbar")
            .frame(egui::Frame::new().fill(Color32::from_rgb(30, 34, 42)).inner_margin(Margin::symmetric(12, 8)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    draw_grass_icon(ui, 22.0);
                    ui.add_space(4.0);
                    ui.label(RichText::new("Grass Launcher").size(16.0).strong().color(Color32::WHITE));
                    ui.label(
                        RichText::new(if self.node_online { "[Node Online]" } else { "[Offline Fallback]" })
                            .size(11.5)
                            .color(if self.node_online { Color32::from_rgb(34, 197, 94) } else { Color32::from_rgb(245, 158, 11) }),
                    );

                    ui.separator();
                    if ui.button("Sync Node").clicked() {
                        self.refresh_manifest();
                    }
                    if ui.button("Instance Dir").clicked() {
                        let dir = launcher::instance_dir_for(&self.cfg.selected_version, self.cfg.use_fabric);
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = open::that(dir);
                    }
                    if ui.button("Mods Dir").clicked() {
                        let dir = launcher::instance_dir_for(&self.cfg.selected_version, self.cfg.use_fabric).join("mods");
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = open::that(dir);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new("[Offline]").size(11.5).color(Color32::from_rgb(56, 189, 248)));
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.cfg.username)
                                .desired_width(135.0)
                                .hint_text("Username"),
                        );
                        if resp.changed() {
                            save_config(&self.cfg);
                        }
                        ui.label(RichText::new("Player:").color(Color32::LIGHT_GRAY));
                    });
                });
            });

        // Bottom Status & Progress Bar
        egui::TopBottomPanel::bottom("status_bar")
            .frame(egui::Frame::new().fill(Color32::from_rgb(25, 28, 35)).inner_margin(Margin::symmetric(12, 8)))
            .show(ctx, |ui| {
                let mut dismiss = false;
                if let Some(err) = &self.toast {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("! {}", err)).color(Color32::from_rgb(248, 113, 113)));
                        if ui.small_button("Dismiss").clicked() {
                            dismiss = true;
                        }
                    });
                    ui.add_space(4.0);
                }
                if dismiss {
                    self.toast = None;
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&self.progress_stage).size(12.5).color(Color32::WHITE));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(RichText::new(&self.progress_detail).size(11.5).color(Color32::GRAY));
                    });
                });
                ui.add_space(4.0);
                let bar = egui::ProgressBar::new(self.progress_frac)
                    .desired_height(12.0)
                    .fill(Color32::from_rgb(34, 197, 94))
                    .show_percentage();
                ui.add(bar);
            });

        // Right Prism Action Sidebar
        egui::SidePanel::right("prism_sidebar")
            .exact_width(275.0)
            .frame(egui::Frame::new().fill(Color32::from_rgb(28, 32, 40)).inner_margin(Margin::same(12)))
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    draw_grass_icon(ui, 44.0);
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("Minecraft {}", self.cfg.selected_version)).size(15.0).strong().color(Color32::WHITE));
                    ui.label(
                        RichText::new(if self.cfg.use_fabric { "Fabric + Optimization Mods" } else { "Vanilla Client" })
                            .size(11.5)
                            .color(Color32::from_rgb(148, 163, 184)),
                    );
                });
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);

                let launch_label = if self.busy {
                    "Installing..."
                } else if self.game_running {
                    "Running"
                } else {
                    "Launch Offline"
                };

                let btn = egui::Button::new(RichText::new(launch_label).size(15.0).strong().color(Color32::WHITE))
                    .fill(if self.busy || self.game_running {
                        Color32::from_rgb(55, 65, 81)
                    } else {
                        Color32::from_rgb(22, 163, 74)
                    })
                    .min_size(Vec2::new(ui.available_width(), 38.0))
                    .corner_radius(CornerRadius::same(6));
                if ui.add_enabled(!self.busy && !self.game_running, btn).clicked() {
                    self.trigger_launch();
                }

                ui.add_space(10.0);
                ui.checkbox(&mut self.cfg.use_fabric, "Use Fabric Loader + Mods").on_hover_text("Enables Sodium, Lithium & Modrinth mods");
                ui.checkbox(&mut self.cfg.auto_add_servers, "Auto-add Banker SMP server");

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(RichText::new("Server Addresses").strong().size(12.5).color(Color32::WHITE));
                ui.add_space(4.0);

                for srv in &self.manifest.servers {
                    egui::Frame::new()
                        .fill(Color32::from_rgb(21, 24, 30))
                        .corner_radius(CornerRadius::same(4))
                        .inner_margin(Margin::same(7))
                        .show(ui, |ui| {
                            ui.label(RichText::new(&srv.name).size(11.5).strong().color(Color32::from_rgb(56, 189, 248)));
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&srv.ip).size(11.0).color(Color32::LIGHT_GRAY));
                                if ui.small_button("Copy").clicked() {
                                    ctx.copy_text(srv.ip.clone());
                                }
                            });
                            if !srv.bedrock.is_empty() {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(format!("BE: {}", srv.bedrock)).size(10.5).color(Color32::GRAY));
                                    if ui.small_button("Copy").clicked() {
                                        ctx.copy_text(srv.bedrock.clone());
                                    }
                                });
                            }
                        });
                    ui.add_space(4.0);
                }
            });

        // Main Center Workspace
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(Color32::from_rgb(23, 26, 33)).inner_margin(Margin::same(12)))
            .show(ctx, |ui| {
                // Version Cards Strip (Prism-style instance grid)
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Select Version").size(14.0).strong().color(Color32::WHITE));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Use Custom").clicked() && !self.custom_version.trim().is_empty() {
                            self.cfg.selected_version = self.custom_version.trim().to_string();
                            save_config(&self.cfg);
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.custom_version)
                                .desired_width(90.0)
                                .hint_text("e.g. 1.20.4"),
                        );
                        ui.label(RichText::new("Custom:").size(11.5).color(Color32::GRAY));
                    });
                });
                ui.add_space(6.0);

                ui.horizontal_wrapped(|ui| {
                    for ver in &self.manifest.versions {
                        let selected = self.cfg.selected_version == ver.id;
                        let card = egui::Frame::new()
                            .fill(if selected { Color32::from_rgb(33, 52, 42) } else { Color32::from_rgb(31, 35, 44) })
                            .stroke(Stroke::new(
                                if selected { 1.5_f32 } else { 1.0_f32 },
                                if selected { Color32::from_rgb(34, 197, 94) } else { Color32::from_rgb(52, 59, 72) },
                            ))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 7));
                        let resp = card
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    draw_grass_icon(ui, 18.0);
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(&ver.id).strong().color(Color32::WHITE));
                                        ui.label(RichText::new(format!("Java {}", ver.java)).size(10.5).color(Color32::GRAY));
                                    });
                                });
                            })
                            .response
                            .interact(egui::Sense::click());
                        if resp.clicked() {
                            self.cfg.selected_version = ver.id.clone();
                            self.custom_version = ver.id.clone();
                            save_config(&self.cfg);
                        }
                    }
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, CenterTab::Mods, "Optimization Mods (Modrinth)");
                    ui.selectable_value(&mut self.tab, CenterTab::Settings, "Settings & RAM");
                    ui.selectable_value(&mut self.tab, CenterTab::Console, format!("Console ({})", self.logs.len()));
                });
                ui.separator();
                ui.add_space(6.0);

                match self.tab {
                    CenterTab::Mods => self.render_mods_tab(ui),
                    CenterTab::Settings => self.render_settings_tab(ui),
                    CenterTab::Console => self.render_console_tab(ui, ctx),
                }
            });
    }
}

impl GrassApp {
    fn render_mods_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.label(RichText::new("Curated Optimization Pack (Auto-downloaded from Modrinth)").strong().color(Color32::WHITE));
            ui.add_space(4.0);
            let mut changed = false;
            for m in &self.manifest.optimization_mods {
                let mut checked = m.required || self.cfg.enabled_mods.contains(&m.slug);
                ui.horizontal(|ui| {
                    let resp = ui.add_enabled(!m.required, egui::Checkbox::new(&mut checked, RichText::new(&m.name).strong().color(Color32::WHITE)));
                    if resp.changed() {
                        if checked {
                            self.cfg.enabled_mods.insert(m.slug.clone());
                        } else {
                            self.cfg.enabled_mods.remove(&m.slug);
                        }
                        changed = true;
                    }
                    ui.label(RichText::new(format!("— {}", m.description)).size(12.0).color(Color32::GRAY));
                });
            }
            if changed {
                save_config(&self.cfg);
            }

            ui.add_space(10.0);
            ui.separator();
            ui.add_space(6.0);
            ui.label(RichText::new("Add More Mods from Modrinth").strong().color(Color32::WHITE));
            ui.horizontal(|ui| {
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.mod_search_query)
                        .desired_width(240.0)
                        .hint_text("Search e.g. iris, xaero, zoomify..."),
                );
                let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if ui.add_enabled(!self.searching_mods, egui::Button::new("Search Modrinth")).clicked() || enter {
                    self.trigger_mod_search();
                }
            });

            if !self.cfg.extra_mods.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Added:").size(12.0).color(Color32::LIGHT_GRAY));
                    let mut remove_idx = None;
                    for (idx, slug) in self.cfg.extra_mods.iter().enumerate() {
                        if ui.small_button(format!("{} [x]", slug)).clicked() {
                            remove_idx = Some(idx);
                        }
                    }
                    if let Some(i) = remove_idx {
                        self.cfg.extra_mods.remove(i);
                        save_config(&self.cfg);
                    }
                });
            }

            ui.add_space(6.0);
            for hit in &self.mod_search_results {
                egui::Frame::new()
                    .fill(Color32::from_rgb(30, 34, 42))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&hit.title).strong().color(Color32::WHITE));
                            ui.label(RichText::new(format!("({} dl)", hit.downloads)).size(11.0).color(Color32::GRAY));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let added = self.cfg.extra_mods.contains(&hit.slug);
                                if ui.add_enabled(!added, egui::Button::new(if added { "Added" } else { "+ Add" })).clicked() {
                                    self.cfg.extra_mods.push(hit.slug.clone());
                                    save_config(&self.cfg);
                                }
                            });
                        });
                        ui.label(RichText::new(&hit.description).size(11.5).color(Color32::LIGHT_GRAY));
                    });
                ui.add_space(3.0);
            }
        });
    }

    fn render_settings_tab(&mut self, ui: &mut egui::Ui) {
        let mut changed = false;
        ui.label(RichText::new("Memory Allocation (RAM)").strong().color(Color32::WHITE));
        if ui
            .add(egui::Slider::new(&mut self.cfg.ram_mb, 1024..=8192).step_by(256.0).suffix(" MB"))
            .changed()
        {
            changed = true;
        }
        ui.add_space(8.0);
        ui.label(RichText::new("JVM Arguments").strong().color(Color32::WHITE));
        if ui.add(egui::TextEdit::singleline(&mut self.cfg.jvm_args).desired_width(480.0)).changed() {
            changed = true;
        }
        ui.add_space(8.0);
        ui.label(RichText::new("Cloud1 Launcher Node URL").strong().color(Color32::WHITE));
        if ui.add(egui::TextEdit::singleline(&mut self.cfg.node_url).desired_width(480.0)).changed() {
            changed = true;
        }
        ui.add_space(8.0);
        if ui.checkbox(&mut self.cfg.close_on_launch, "Close Grass Launcher after Minecraft starts").changed() {
            changed = true;
        }
        ui.add_space(8.0);
        ui.label(RichText::new(format!("Data Directory: {}", base_data_dir().display())).size(11.5).color(Color32::GRAY));
        if changed {
            save_config(&self.cfg);
        }
    }

    fn render_console_tab(&self, ui: &mut egui::Ui, ctx: &egui::Context) {
        ui.horizontal(|ui| {
            if ui.small_button("Copy All Logs").clicked() {
                let all: String = self.logs.iter().cloned().collect::<Vec<_>>().join("\n");
                ctx.copy_text(all);
            }
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical()
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for line in &self.logs {
                    let color = if line.contains("[ERROR]") || line.contains("[ERR]") {
                        Color32::from_rgb(248, 113, 113)
                    } else if line.contains("[Warn]") {
                        Color32::from_rgb(251, 191, 36)
                    } else {
                        Color32::from_rgb(203, 213, 225)
                    };
                    ui.label(RichText::new(line).monospace().size(11.5).color(color));
                }
            });
    }
}

fn draw_grass_icon(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let p = ui.painter_at(rect);
    let r = rect;
    p.rect_filled(r, CornerRadius::same(3), Color32::from_rgb(107, 68, 35)); // dirt
    let top = egui::Rect::from_min_max(r.min, egui::pos2(r.max.x, r.min.y + r.height() * 0.36));
    p.rect_filled(top, CornerRadius::same(3), Color32::from_rgb(34, 197, 94)); // grass top
    p.rect_stroke(r, CornerRadius::same(3), Stroke::new(1.0_f32, Color32::from_rgb(20, 83, 45)), egui::StrokeKind::Inside);
}

fn apply_prism_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.visuals = egui::Visuals::dark();
    style.visuals.window_fill = Color32::from_rgb(25, 28, 35);
    style.visuals.panel_fill = Color32::from_rgb(25, 28, 35);
    style.visuals.widgets.inactive.bg_fill = Color32::from_rgb(42, 48, 60);
    style.visuals.widgets.hovered.bg_fill = Color32::from_rgb(56, 64, 80);
    style.visuals.selection.bg_fill = Color32::from_rgb(22, 163, 74);
    ctx.set_style(style);
}

fn config_path() -> std::path::PathBuf {
    base_data_dir().join("config.json")
}

fn load_config() -> LauncherConfig {
    let path = config_path();
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(cfg) = serde_json::from_str::<LauncherConfig>(&raw) {
            return cfg;
        }
    }
    LauncherConfig::default()
}

fn save_config(cfg: &LauncherConfig) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(raw) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(path, raw);
    }
}

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 620.0])
            .with_min_inner_size([780.0, 500.0])
            .with_title("Grass Launcher — Banker SMP"),
        ..Default::default()
    };
    eframe::run_native(
        "Grass Launcher",
        options,
        Box::new(|cc| Ok(Box::new(GrassApp::new(cc)))),
    )
}
