#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod engine;
mod models;
mod textures;

use crate::engine::{accounts, importers, launcher, modrinth, node, shared_cache, unsup};
use crate::models::{
    base_data_dir, AccountKind, AccountsStore, InstanceConfig, InstalledAsset, InstalledMod,
    LauncherConfig, MinecraftAccount, ModLoader, ModSearchResult, ModrinthProjectType,
    NodeManifest, ScreenshotEntry, ServerEntry, UiEvent, UnsupPackMeta, WorldEntry,
};
use crate::textures::{LocalImageSource, TextureCache};
use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Layout, Margin, RichText, Sense, Stroke,
    TextureId, Vec2,
};
use reqwest::Client;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;

fn main() -> eframe::Result<()> {
    let icon = build_app_icon();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Grass Launcher 2.2")
            .with_inner_size([1120.0, 720.0])
            .with_min_inner_size([900.0, 580.0])
            .with_icon(Arc::new(icon)),
        ..Default::default()
    };
    eframe::run_native(
        "Grass Launcher",
        options,
        Box::new(|cc| Ok(Box::new(GrassApp::new(cc)))),
    )
}

fn build_app_icon() -> egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let border = x < 2 || x >= size - 2 || y < 2 || y >= size - 2;
            let (r, g, b) = if border {
                (26, 48, 28)
            } else if y < 11 {
                if (x + y) % 5 == 0 {
                    (92, 198, 86)
                } else {
                    (66, 168, 68)
                }
            } else if y < 14 && ((x / 4) % 2 == 0) {
                (54, 140, 58)
            } else if (x * 3 + y * 5) % 7 == 0 {
                (108, 74, 48)
            } else {
                (126, 86, 56)
            };
            rgba[idx] = r;
            rgba[idx + 1] = g;
            rgba[idx + 2] = b;
            rgba[idx + 3] = 255;
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkspaceView {
    Home,
    Instances,
    ModrinthBrowser,
    EditInstance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditTab {
    Mods,
    ResourcePacks,
    Shaders,
    Screenshots,
    Worlds,
    Settings,
    Console,
}

#[derive(Default)]
struct NewInstanceDraft {
    open: bool,
    name: String,
    group: String,
    mc_version: String,
    loader: ModLoader,
    unsup_url: String,
    notes: String,
}

#[derive(Default)]
struct MsaLoginState {
    in_progress: bool,
    user_code: String,
    verification_uri: String,
    message: String,
}

struct RunningState {
    instance_id: String,
    pid: u32,
    kill_tx: Option<oneshot::Sender<()>>,
}

struct GrassApp {
    rt: tokio::runtime::Runtime,
    client: Client,
    tx: UnboundedSender<UiEvent>,
    rx: UnboundedReceiver<UiEvent>,
    textures: TextureCache,

    config: LauncherConfig,
    accounts: AccountsStore,
    manifest: NodeManifest,
    manifest_online: bool,

    instances: Vec<InstanceConfig>,
    selected_instance_id: Option<String>,
    selected_group_filter: String,
    instance_search: String,

    view: WorkspaceView,
    edit_tab: EditTab,

    // Active edit/details cache for selected instance
    detail_instance_id: Option<String>,
    installed_mods: Vec<InstalledMod>,
    installed_resourcepacks: Vec<InstalledAsset>,
    installed_shaders: Vec<InstalledAsset>,
    screenshots: Vec<ScreenshotEntry>,
    worlds: Vec<WorldEntry>,
    inst_servers: Vec<ServerEntry>,

    // Modrinth Browser state
    browser_type: ModrinthProjectType,
    browser_query: String,
    browser_mc_filter: String,
    browser_loader_filter: Option<ModLoader>,
    browser_loading: bool,
    browser_results: Vec<ModSearchResult>,
    browser_error: Option<String>,

    // Modals & status
    new_draft: NewInstanceDraft,
    show_accounts_modal: bool,
    new_offline_username: String,
    msa_state: MsaLoginState,
    show_settings_modal: bool,
    confirm_delete_id: Option<String>,
    show_console_drawer: bool,
    busy_pack_op: bool,
    unsup_meta_cache: HashMap<String, UnsupPackMeta>,
    unsup_meta_loading: HashSet<String>,
    unsup_meta_errors: HashMap<String, String>,

    running: Option<RunningState>,
    progress_stage: String,
    progress_fraction: f32,
    progress_detail: String,
    logs: Vec<String>,
    banner_error: Option<String>,
    banner_info: Option<String>,
}

impl GrassApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_prism_theme(&cc.egui_ctx);

        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        let client = Client::builder()
            .user_agent("GrassLauncher/2.0 (https://github.com/mynameisgrass/grass-launcher)")
            .build()
            .expect("reqwest client");
        let (tx, rx) = unbounded_channel();

        let data_dir = base_data_dir();
        let instances_root = data_dir.join("instances");
        let _ = std::fs::create_dir_all(&instances_root);

        let config = load_config(&data_dir);
        shared_cache::set_enabled(config.reuse_other_launchers);
        let accounts = accounts::load_accounts(&data_dir, &config.username);
        let fallback = node::fallback_manifest();
        let instances = launcher::ensure_default_smp_instance(&instances_root, &fallback);
        let selected_instance_id = config
            .selected_instance_id
            .clone()
            .filter(|id| instances.iter().any(|i| &i.id == id))
            .or_else(|| {
                instances
                    .iter()
                    .find(|i| i.id == "grass-aero-unsup")
                    .map(|i| i.id.clone())
            })
            .or_else(|| instances.first().map(|i| i.id.clone()));

        let start_view = match std::env::args().collect::<Vec<_>>().windows(2).find(|w| w[0] == "--view").map(|w| w[1].as_str()) {
            Some("instances") => WorkspaceView::Instances,
            Some("modrinth") => WorkspaceView::ModrinthBrowser,
            Some("edit") => WorkspaceView::EditInstance,
            _ => WorkspaceView::Home,
        };

        let mut app = Self {
            rt,
            client,
            tx,
            rx,
            textures: TextureCache::default(),
            manifest: fallback,
            manifest_online: false,
            config,
            accounts,
            instances,
            selected_instance_id,
            selected_group_filter: "All".to_string(),
            instance_search: String::new(),
            view: start_view,
            edit_tab: EditTab::Mods,
            detail_instance_id: None,
            installed_mods: Vec::new(),
            installed_resourcepacks: Vec::new(),
            installed_shaders: Vec::new(),
            screenshots: Vec::new(),
            worlds: Vec::new(),
            inst_servers: Vec::new(),
            browser_type: ModrinthProjectType::Mod,
            browser_query: String::new(),
            browser_mc_filter: "1.21.4".to_string(),
            browser_loader_filter: Some(ModLoader::Fabric),
            browser_loading: false,
            browser_results: Vec::new(),
            browser_error: None,
            new_draft: NewInstanceDraft {
                open: false,
                name: String::new(),
                group: "Custom".to_string(),
                mc_version: "1.21.1".to_string(),
                loader: ModLoader::NeoForge,
                unsup_url: String::new(),
                notes: String::new(),
            },
            show_accounts_modal: false,
            new_offline_username: String::new(),
            msa_state: MsaLoginState::default(),
            show_settings_modal: false,
            confirm_delete_id: None,
            show_console_drawer: false,
            busy_pack_op: false,
            unsup_meta_cache: HashMap::new(),
            unsup_meta_loading: HashSet::new(),
            unsup_meta_errors: HashMap::new(),
            running: None,
            progress_stage: "Ready".to_string(),
            progress_fraction: 0.0,
            progress_detail: "Select an instance, customize unsup flavors, or browse Modrinth".to_string(),
            logs: {
                let detected = shared_cache::detected_launchers();
                let mut l = vec!["[Grass Launcher 2.2] Initialized Prism + unsup + Shared Cache engine.".to_string()];
                if detected.is_empty() {
                    l.push("[Shared Cache] No external launcher caches detected.".to_string());
                } else {
                    let names: Vec<&str> = detected.iter().map(|d| d.name).collect();
                    l.push(format!(
                        "[Shared Cache] Detected {} launcher(s): {} (hardlinking assets, libraries & Java).",
                        detected.len(),
                        names.join(", ")
                    ));
                }
                l
            },
            banner_error: None,
            banner_info: None,
        };

        app.refresh_node_manifest();
        app.refresh_selected_instance_details();
        app.refresh_selected_unsup_meta();
        app.trigger_modrinth_search();
        app
    }

    fn instances_root(&self) -> PathBuf {
        base_data_dir().join("instances")
    }

    fn save_cfg(&self) {
        let _ = save_config(&base_data_dir(), &self.config);
    }

    fn active_account(&self) -> MinecraftAccount {
        if let Some(id) = &self.accounts.active_account_id {
            if let Some(acc) = self.accounts.accounts.iter().find(|a| &a.id == id) {
                return acc.clone();
            }
        }
        self.accounts
            .accounts
            .first()
            .cloned()
            .unwrap_or_else(|| accounts::new_offline_account(&self.config.username))
    }

    fn selected_instance(&self) -> Option<&InstanceConfig> {
        let id = self.selected_instance_id.as_ref()?;
        self.instances.iter().find(|i| &i.id == id)
    }

    fn reload_instances(&mut self) {
        self.instances = importers::load_all_instances(&self.instances_root());
        if self.selected_instance().is_none() {
            self.selected_instance_id = self.instances.first().map(|i| i.id.clone());
        }
        self.config.selected_instance_id = self.selected_instance_id.clone();
        self.save_cfg();
        self.refresh_selected_instance_details();
        self.refresh_selected_unsup_meta();
    }

    fn refresh_selected_unsup_meta(&mut self) {
        let Some(inst) = self.selected_instance().cloned() else {
            return;
        };
        let Some(url) = inst.unsup_url.clone().filter(|s| !s.trim().is_empty()) else {
            return;
        };
        if self.unsup_meta_loading.contains(&inst.id) {
            return;
        }
        self.unsup_meta_loading.insert(inst.id.clone());
        self.unsup_meta_errors.remove(&inst.id);
        let client = self.client.clone();
        let tx = self.tx.clone();
        let inst_id = inst.id.clone();
        self.rt.spawn(async move {
            let res = unsup::fetch_pack_meta(&client, &url).await;
            let _ = tx.send(UiEvent::UnsupMetaLoaded {
                instance_id: inst_id,
                res,
            });
        });
    }

    fn trigger_unsup_sync(&mut self, inst: InstanceConfig) {
        let Some(url) = inst.unsup_url.clone().filter(|s| !s.trim().is_empty()) else {
            self.banner_error = Some("No unsup URL configured on this instance.".to_string());
            return;
        };
        if self.busy_pack_op || self.running.is_some() {
            return;
        }
        self.busy_pack_op = true;
        self.banner_error = None;
        self.banner_info = None;
        self.progress_stage = format!("Syncing {}...", inst.name);
        self.progress_fraction = 0.05;
        let client = self.client.clone();
        let mc_dir = inst.minecraft_dir(&self.instances_root());
        let tx = self.tx.clone();
        let inst_id = inst.id.clone();
        let flavors = inst.unsup_flavors.clone();
        self.rt.spawn(async move {
            let res = unsup::sync_instance(&client, &mc_dir, &url, &flavors, &tx).await;
            let _ = tx.send(UiEvent::UnsupSyncFinished {
                instance_id: inst_id,
                res,
            });
        });
    }

    fn refresh_selected_instance_details(&mut self) {
        let Some(inst) = self.selected_instance().cloned() else {
            self.detail_instance_id = None;
            return;
        };
        let root = self.instances_root();
        let tx = self.tx.clone();
        let servers = self.manifest.servers.clone();
        self.rt.spawn_blocking(move || {
            let (mods, resourcepacks, shaders, screenshots, worlds) =
                launcher::scan_instance_contents(&inst, &root);
            let _ = tx.send(UiEvent::InstanceDetailLoaded {
                instance_id: inst.id,
                mods,
                resourcepacks,
                shaders,
                screenshots,
                worlds,
                servers,
            });
        });
    }

    fn refresh_node_manifest(&self) {
        let client = self.client.clone();
        let url = self.config.node_url.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let (manifest, online) = node::fetch_manifest(&client, &url).await;
            let _ = tx.send(UiEvent::NodeManifestLoaded(manifest, online));
        });
    }

    fn trigger_modrinth_search(&mut self) {
        self.browser_loading = true;
        self.browser_error = None;
        let client = self.client.clone();
        let query = self.browser_query.clone();
        let mc = self.browser_mc_filter.clone();
        let loader = self.browser_loader_filter;
        let ptype = self.browser_type;
        let tx = self.tx.clone();

        self.rt.spawn(async move {
            let results = modrinth::search_projects(&client, &query, &mc, loader, ptype).await;
            let _ = tx.send(UiEvent::ModrinthSearchResults {
                project_type: ptype,
                results,
            });
        });
    }

    fn launch_selected(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some(inst) = self.selected_instance().cloned() else {
            return;
        };
        self.banner_error = None;
        self.banner_info = None;
        self.progress_stage = format!("Preparing {}...", inst.name);
        self.progress_fraction = 0.05;
        self.progress_detail = "Checking Java runtime, game files, and mod loader...".to_string();

        let (kill_tx, kill_rx) = oneshot::channel();
        self.running = Some(RunningState {
            instance_id: inst.id.clone(),
            pid: 0,
            kill_tx: Some(kill_tx),
        });

        let client = self.client.clone();
        let cfg = self.config.clone();
        let acc = self.active_account();
        let manifest = self.manifest.clone();
        let tx = self.tx.clone();
        let inst_id = inst.id.clone();

        self.rt.spawn(async move {
            let res = launcher::launch_instance(client, cfg, inst, acc, manifest, kill_rx, tx.clone()).await;
            let (played_secs, err_res) = match res {
                Ok(secs) => (secs, Ok(())),
                Err(e) => (0, Err(e)),
            };
            let _ = tx.send(UiEvent::LaunchFinished {
                instance_id: inst_id,
                played_secs,
                res: err_res,
            });
        });
    }

    fn kill_running_game(&mut self) {
        if let Some(ref mut r) = self.running {
            if let Some(tx) = r.kill_tx.take() {
                let _ = tx.send(());
            }
        }
    }

    fn pick_and_import_pack(&mut self) {
        if self.busy_pack_op {
            return;
        }
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Modpacks (.mrpack, .zip)", &["mrpack", "zip"])
            .pick_file()
        else {
            return;
        };
        self.busy_pack_op = true;
        self.banner_error = None;
        self.progress_stage = "Importing modpack...".to_string();
        self.progress_fraction = 0.08;
        self.progress_detail = path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();

        let client = self.client.clone();
        let root = self.instances_root();
        let cf_key = self.config.curseforge_api_key.clone();
        let tx = self.tx.clone();

        self.rt.spawn(async move {
            let res = engine::importers::import_pack_from_file(
                &client,
                &path,
                &root,
                &cf_key,
                None,
                None,
                &tx,
            )
            .await;
            let _ = tx.send(UiEvent::PackImportFinished(res));
        });
    }

    fn export_selected_mrpack(&mut self) {
        let Some(inst) = self.selected_instance().cloned() else {
            return;
        };
        let default_name = format!("{}.mrpack", inst.id);
        let Some(dest) = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .add_filter("Modrinth Pack (.mrpack)", &["mrpack"])
            .save_file()
        else {
            return;
        };
        let root = self.instances_root();
        let tx = self.tx.clone();
        self.busy_pack_op = true;
        self.rt.spawn_blocking(move || {
            let res = importers::export_instance_mrpack(&inst, &root, &dest);
            let _ = tx.send(UiEvent::PackExportFinished(res));
        });
    }

    fn add_local_jar_mod(&mut self) {
        let Some(inst) = self.selected_instance().cloned() else {
            return;
        };
        let files = rfd::FileDialog::new()
            .add_filter("Minecraft Mods (.jar)", &["jar"])
            .pick_files();
        let Some(paths) = files else {
            return;
        };
        let mods_dir = inst.minecraft_dir(&self.instances_root()).join("mods");
        let _ = std::fs::create_dir_all(&mods_dir);
        let mut count = 0usize;
        for src in paths {
            if let Some(name) = src.file_name() {
                if std::fs::copy(&src, mods_dir.join(name)).is_ok() {
                    count += 1;
                }
            }
        }
        self.banner_info = Some(format!("Added {} local mod jar(s) to '{}'.", count, inst.name));
        self.refresh_selected_instance_details();
    }

    fn duplicate_selected_instance(&mut self, inst: &InstanceConfig) {
        match launcher::duplicate_instance(&self.instances_root(), inst) {
            Ok(cloned) => {
                self.selected_instance_id = Some(cloned.id);
                self.reload_instances();
                self.banner_info = Some(format!("Duplicated instance as '{}'.", cloned.name));
            }
            Err(e) => self.banner_error = Some(e),
        }
    }

    fn pick_custom_instance_icon(&mut self, mut inst: InstanceConfig) {
        let Some(src) = rfd::FileDialog::new()
            .add_filter("Images (.png, .jpg, .webp)", &["png", "jpg", "jpeg", "webp"])
            .pick_file()
        else {
            return;
        };
        match launcher::set_instance_icon(&self.instances_root(), &mut inst, &src) {
            Ok(()) => {
                self.reload_instances();
                self.banner_info = Some(format!("Updated icon for '{}'.", inst.name));
            }
            Err(e) => self.banner_error = Some(e),
        }
    }

    fn install_modrinth_hit(&mut self, hit: ModSearchResult) {
        if self.busy_pack_op {
            return;
        }
        self.banner_error = None;
        self.banner_info = None;

        if self.browser_type == ModrinthProjectType::Modpack {
            self.busy_pack_op = true;
            self.progress_stage = format!("Installing Modpack '{}'...", hit.title);
            self.progress_fraction = 0.05;
            let client = self.client.clone();
            let root = self.instances_root();
            let cf_key = self.config.curseforge_api_key.clone();
            let tx = self.tx.clone();
            self.rt.spawn(async move {
                let res = modrinth::install_modrinth_modpack(&client, &hit, &root, &cf_key, &tx).await;
                let _ = tx.send(UiEvent::PackImportFinished(res));
            });
            return;
        }

        let Some(inst) = self.selected_instance().cloned() else {
            self.banner_error = Some("Select or create an instance first to install mods/packs.".to_string());
            return;
        };

        self.busy_pack_op = true;
        self.progress_stage = format!("Installing '{}' into {}...", hit.title, inst.name);
        self.progress_fraction = 0.4;
        let client = self.client.clone();
        let mc_dir = inst.minecraft_dir(&self.instances_root());
        let ptype = self.browser_type;
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let res = modrinth::install_browse_project(
                &client,
                &hit,
                ptype,
                &mc_dir,
                &inst.mc_version,
                inst.loader,
                &tx,
            )
            .await;
            let _ = tx.send(UiEvent::ModInstallFinished(res));
        });
    }

    fn start_msa_login(&mut self) {
        if self.msa_state.in_progress {
            return;
        }
        self.msa_state = MsaLoginState {
            in_progress: true,
            user_code: String::new(),
            verification_uri: String::new(),
            message: "Contacting Microsoft OAuth2...".to_string(),
        };
        let client = self.client.clone();
        let cid = self.config.msa_client_id.clone();
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            let res = accounts::login_microsoft_device_code(&client, &cid, &tx).await;
            let _ = tx.send(UiEvent::MsaLoginFinished(res));
        });
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::NodeManifestLoaded(m, online) => {
                    self.manifest = m;
                    self.manifest_online = online;
                }
                UiEvent::InstanceDetailLoaded {
                    instance_id,
                    mods,
                    resourcepacks,
                    shaders,
                    screenshots,
                    worlds,
                    servers,
                } => {
                    if self.selected_instance_id.as_deref() == Some(&instance_id) {
                        self.detail_instance_id = Some(instance_id);
                        self.installed_mods = mods;
                        self.installed_resourcepacks = resourcepacks;
                        self.installed_shaders = shaders;
                        self.screenshots = screenshots;
                        self.worlds = worlds;
                        self.inst_servers = servers;
                    }
                }
                UiEvent::ModrinthSearchResults { project_type, results } => {
                    if project_type == self.browser_type {
                        self.browser_loading = false;
                        match results {
                            Ok(list) => {
                                self.browser_results = list;
                                self.browser_error = None;
                            }
                            Err(e) => self.browser_error = Some(e),
                        }
                    }
                }
                UiEvent::Progress { stage, fraction, detail } => {
                    self.progress_stage = stage;
                    self.progress_fraction = fraction.clamp(0.0, 1.0);
                    self.progress_detail = detail;
                }
                UiEvent::Log(line) => {
                    self.logs.push(line);
                    if self.logs.len() > 800 {
                        let excess = self.logs.len() - 800;
                        self.logs.drain(0..excess);
                    }
                }
                UiEvent::GameStarted { instance_id, pid } => {
                    if let Some(ref mut r) = self.running {
                        if r.instance_id == instance_id {
                            r.pid = pid;
                        }
                    }
                }
                UiEvent::LaunchFinished { instance_id, played_secs, res } => {
                    self.running = None;
                    match res {
                        Ok(()) => {
                            self.progress_stage = "Ready".to_string();
                            self.progress_fraction = 0.0;
                            self.progress_detail = format!("Session ended ({}s played)", played_secs);
                            self.reload_instances();
                        }
                        Err(e) => {
                            self.progress_stage = "Launch failed".to_string();
                            self.progress_fraction = 0.0;
                            self.banner_error = Some(format!("{} (instance: {})", e, instance_id));
                        }
                    }
                }
                UiEvent::MsaDeviceCode { user_code, verification_uri, expires_in: _, message } => {
                    self.msa_state.user_code = user_code;
                    self.msa_state.verification_uri = verification_uri;
                    self.msa_state.message = message;
                }
                UiEvent::MsaLoginFinished(res) => {
                    self.msa_state.in_progress = false;
                    match res {
                        Ok(acc) => {
                            self.accounts.accounts.retain(|a| a.id != acc.id);
                            self.accounts.active_account_id = Some(acc.id.clone());
                            self.accounts.accounts.push(acc.clone());
                            let _ = accounts::save_accounts(&base_data_dir(), &self.accounts);
                            self.banner_info = Some(format!("Signed in via Microsoft as '{}'.", acc.username));
                        }
                        Err(e) => {
                            self.msa_state.message = e.clone();
                            self.banner_error = Some(e);
                        }
                    }
                }
                UiEvent::PackImportFinished(res) => {
                    self.busy_pack_op = false;
                    self.progress_fraction = 0.0;
                    match res {
                        Ok(inst) => {
                            self.progress_stage = "Ready".to_string();
                            self.selected_instance_id = Some(inst.id.clone());
                            self.reload_instances();
                            self.view = WorkspaceView::Instances;
                            self.banner_info = Some(format!(
                                "Imported '{}' ({} {}).",
                                inst.name,
                                inst.loader.display_name(),
                                inst.mc_version
                            ));
                        }
                        Err(e) => {
                            self.progress_stage = "Import failed".to_string();
                            self.banner_error = Some(e);
                        }
                    }
                }
                UiEvent::PackExportFinished(res) => {
                    self.busy_pack_op = false;
                    match res {
                        Ok(path) => {
                            self.banner_info = Some(format!("Exported modpack to {}", path.display()));
                        }
                        Err(e) => self.banner_error = Some(e),
                    }
                }
                UiEvent::ModInstallFinished(res) => {
                    self.busy_pack_op = false;
                    self.progress_fraction = 0.0;
                    self.progress_stage = "Ready".to_string();
                    match res {
                        Ok(msg) => {
                            self.banner_info = Some(msg);
                            self.refresh_selected_instance_details();
                        }
                        Err(e) => self.banner_error = Some(e),
                    }
                }
                UiEvent::TextureReady { key, width, height, rgba } => {
                    self.textures.on_ready(ctx, key, width, height, rgba);
                }
                UiEvent::TextureFailed(key) => {
                    self.textures.on_failed(key);
                }
                UiEvent::UnsupMetaLoaded { instance_id, res } => {
                    self.unsup_meta_loading.remove(&instance_id);
                    match res {
                        Ok(meta) => {
                            self.unsup_meta_errors.remove(&instance_id);
                            self.unsup_meta_cache.insert(instance_id, meta);
                        }
                        Err(e) => {
                            self.unsup_meta_errors.insert(instance_id, e);
                        }
                    }
                }
                UiEvent::UnsupSyncFinished { instance_id, res } => {
                    self.busy_pack_op = false;
                    self.progress_fraction = 0.0;
                    self.progress_stage = "Ready".to_string();
                    match res {
                        Ok(sync_res) => {
                            self.banner_info = Some(format!(
                                "unsup synced '{}' v{}: {} updated, {} skipped, {} removed.",
                                sync_res.meta.name,
                                sync_res.meta.version,
                                sync_res.updated_files,
                                sync_res.skipped_files,
                                sync_res.removed_files
                            ));
                            self.unsup_meta_cache.insert(instance_id, sync_res.meta);
                            self.refresh_selected_instance_details();
                        }
                        Err(e) => {
                            self.banner_error = Some(e);
                        }
                    }
                }
            }
        }
    }
}

impl eframe::App for GrassApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);
        if self.running.is_some()
            || self.busy_pack_op
            || self.browser_loading
            || self.msa_state.in_progress
            || !self.manifest_online
            || !self.unsup_meta_loading.is_empty()
            || self.textures.has_pending()
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(60));
        }

        self.render_top_toolbar(ctx);
        self.render_bottom_statusbar(ctx);
        self.render_right_inspector(ctx);

        egui::CentralPanel::default()
            .frame(Frame::central_panel(&ctx.style()).fill(Color32::from_rgb(20, 23, 29)))
            .show(ctx, |ui| {
                self.render_banners(ui);
                match self.view {
                    WorkspaceView::Home => self.render_home_workspace(ui),
                    WorkspaceView::Instances => self.render_instances_workspace(ui),
                    WorkspaceView::ModrinthBrowser => self.render_modrinth_browser(ui),
                    WorkspaceView::EditInstance => self.render_edit_instance(ui),
                }
            });

        self.render_modals(ctx);
    }
}

impl GrassApp {
    fn render_top_toolbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("prism_toolbar")
            .exact_height(46.0)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(28, 32, 40))
                    .inner_margin(Margin::symmetric(12, 6))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 50, 62))),
            )
            .show(ctx, |ui| {
                let acc = self.active_account();
                let skin_tex = self.skin_avatar_tex(ctx, &acc);
                let badge = match acc.kind {
                    AccountKind::Microsoft => "[MS]",
                    AccountKind::Offline => "[Offline]",
                };
                let cur_view = self.view;
                let acc_open = self.show_accounts_modal;
                let set_open = self.show_settings_modal;

                let mut click_home = false;
                let mut click_instances = false;
                let mut click_add = false;
                let mut click_import = false;
                let mut click_modrinth = false;
                let mut click_accounts = false;
                let mut click_pill_accounts = false;
                let mut click_settings = false;

                egui::Sides::new().show(
                    ui,
                    |ui| {
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::hover());
                        paint_grass_block_icon(ui.painter(), rect);
                        ui.label(
                            RichText::new("Grass Launcher")
                                .strong()
                                .size(15.0)
                                .color(Color32::from_rgb(225, 240, 225)),
                        );
                        ui.label(RichText::new("v2.2").size(11.0).color(Color32::from_rgb(120, 175, 125)));

                        ui.separator();

                        if toolbar_tab(ui, "Start Menu", cur_view == WorkspaceView::Home).clicked() {
                            click_home = true;
                        }
                        if toolbar_tab(ui, "Instances", cur_view == WorkspaceView::Instances).clicked() {
                            click_instances = true;
                        }
                        if toolbar_tab(ui, "+ Add", false).clicked() {
                            click_add = true;
                        }
                        if toolbar_tab(ui, "Import", false).clicked() {
                            click_import = true;
                        }
                        if toolbar_tab(ui, "Modrinth", cur_view == WorkspaceView::ModrinthBrowser).clicked() {
                            click_modrinth = true;
                        }
                        if toolbar_tab(ui, "Accounts", acc_open).clicked() {
                            click_accounts = true;
                        }
                        if toolbar_tab(ui, "Settings", set_open).clicked() {
                            click_settings = true;
                        }
                    },
                    |ui| {
                        let pill = Frame::new()
                            .fill(Color32::from_rgb(38, 44, 56))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(65, 76, 94)))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if let Some(tid) = skin_tex {
                                        ui.add(
                                            egui::Image::new((tid, Vec2::splat(20.0)))
                                                .corner_radius(CornerRadius::same(4)),
                                        );
                                    } else {
                                        let (r, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                                        paint_grass_block_icon(ui.painter(), r);
                                    }
                                    ui.label(RichText::new(&acc.username).strong().size(12.5).color(Color32::WHITE));
                                    ui.label(
                                        RichText::new(badge).size(11.0).color(match acc.kind {
                                            AccountKind::Microsoft => Color32::from_rgb(100, 210, 255),
                                            AccountKind::Offline => Color32::from_rgb(160, 175, 195),
                                        }),
                                    );
                                });
                            });
                        if pill.response.interact(Sense::click()).clicked() {
                            click_pill_accounts = true;
                        }
                    },
                );

                if click_home {
                    self.view = WorkspaceView::Home;
                    self.refresh_selected_unsup_meta();
                }
                if click_instances {
                    self.view = WorkspaceView::Instances;
                }
                if click_add {
                    self.new_draft = NewInstanceDraft {
                        open: true,
                        name: String::new(),
                        group: "Custom".to_string(),
                        mc_version: "1.21.1".to_string(),
                        loader: ModLoader::NeoForge,
                        unsup_url: String::new(),
                        notes: String::new(),
                    };
                }
                if click_import {
                    self.pick_and_import_pack();
                }
                if click_modrinth {
                    if let Some(inst) = self.selected_instance().cloned() {
                        self.browser_mc_filter = inst.mc_version;
                        self.browser_loader_filter = Some(inst.loader);
                    }
                    self.view = WorkspaceView::ModrinthBrowser;
                    if self.browser_results.is_empty() && !self.browser_loading {
                        self.trigger_modrinth_search();
                    }
                }
                if click_accounts || click_pill_accounts {
                    self.show_accounts_modal = true;
                }
                if click_settings {
                    self.show_settings_modal = true;
                }
            });
    }

    fn render_bottom_statusbar(&mut self, ctx: &egui::Context) {
        if self.show_console_drawer {
            egui::TopBottomPanel::bottom("console_drawer")
                .resizable(true)
                .default_height(155.0)
                .frame(
                    Frame::new()
                        .fill(Color32::from_rgb(14, 16, 20))
                        .inner_margin(Margin::same(8))
                        .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 50, 62))),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Launcher & Game Console").strong().size(12.0));
                        if ui.small_button("Clear").clicked() {
                            self.logs.clear();
                        }
                        if ui.small_button("Hide").clicked() {
                            self.show_console_drawer = false;
                        }
                    });
                    egui::ScrollArea::vertical()
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            for line in &self.logs {
                                let col = if line.contains("[ERR]") || line.contains("failed") {
                                    Color32::from_rgb(240, 120, 120)
                                } else {
                                    Color32::from_rgb(190, 200, 212)
                                };
                                ui.label(RichText::new(line).monospace().size(11.0).color(col));
                            }
                        });
                });
        }

        egui::TopBottomPanel::bottom("prism_statusbar")
            .exact_height(34.0)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(26, 30, 38))
                    .inner_margin(Margin::symmetric(12, 5))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 50, 62))),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    if let Some(ref r) = self.running {
                        ui.label(
                            RichText::new(format!("RUNNING '{}' (PID {})", r.instance_id, r.pid))
                                .strong()
                                .color(Color32::from_rgb(100, 220, 120)),
                        );
                    } else {
                        ui.label(RichText::new(&self.progress_stage).strong().size(12.0));
                    }

                    if self.progress_fraction > 0.0 {
                        ui.add(
                            egui::ProgressBar::new(self.progress_fraction)
                                .desired_width(210.0)
                                .show_percentage(),
                        );
                    }
                    ui.label(
                        RichText::new(&self.progress_detail)
                            .size(11.5)
                            .color(Color32::from_rgb(150, 160, 175)),
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let lbl = if self.show_console_drawer { "Console [v]" } else { "Console [^]" };
                        if ui.small_button(lbl).clicked() {
                            self.show_console_drawer = !self.show_console_drawer;
                        }
                        let (node_lbl, node_col) = if self.manifest_online {
                            ("cloud1 online", Color32::from_rgb(95, 200, 115))
                        } else {
                            ("offline cache", Color32::from_rgb(200, 165, 95))
                        };
                        ui.label(RichText::new(node_lbl).size(11.0).color(node_col));
                    });
                });
            });
    }

    fn render_right_inspector(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("prism_inspector")
            .exact_width(250.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(24, 28, 35))
                    .inner_margin(Margin::same(14))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(44, 50, 62))),
            )
            .show(ctx, |ui| {
                let Some(inst) = self.selected_instance().cloned() else {
                    ui.centered_and_justified(|ui| {
                        ui.label("No instance selected.\nClick + Add Instance or Import.");
                    });
                    return;
                };

                ui.vertical_centered(|ui| {
                    self.draw_instance_icon(ui, &inst, 60.0);
                    ui.add_space(8.0);
                    ui.label(RichText::new(&inst.name).strong().size(16.0).color(Color32::WHITE));
                    ui.label(
                        RichText::new(format!("{} {}", inst.loader.display_name(), inst.mc_version))
                            .size(12.5)
                            .color(loader_color(inst.loader)),
                    );
                    if inst.unsup_url.is_some() || inst.is_managed_smp {
                        let sync_lbl = if inst.unsup_url.is_some() {
                            "unsup Auto-Synced"
                        } else {
                            "SMP Auto-Synced"
                        };
                        Frame::new()
                            .fill(Color32::from_rgb(38, 72, 46))
                            .corner_radius(CornerRadius::same(4))
                            .inner_margin(Margin::symmetric(6, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(sync_lbl)
                                        .size(10.5)
                                        .color(Color32::from_rgb(155, 240, 165)),
                                );
                            });
                    }
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Play time: {}", format_duration(inst.play_time_secs)))
                            .size(11.5)
                            .color(Color32::from_rgb(145, 155, 170)),
                    );
                });

                ui.add_space(12.0);
                if self.running.is_some() {
                    let kill_btn = egui::Button::new(RichText::new("Kill Game Process").strong().color(Color32::WHITE))
                        .fill(Color32::from_rgb(185, 58, 58))
                        .min_size(Vec2::new(ui.available_width(), 36.0));
                    if ui.add(kill_btn).clicked() {
                        self.kill_running_game();
                    }
                } else {
                    let acc = self.active_account();
                    let label = match acc.kind {
                        AccountKind::Microsoft => "Launch (Microsoft)",
                        AccountKind::Offline => "Launch (Offline)",
                    };
                    let launch_btn = egui::Button::new(RichText::new(label).strong().size(14.0).color(Color32::WHITE))
                        .fill(Color32::from_rgb(46, 152, 74))
                        .min_size(Vec2::new(ui.available_width(), 38.0));
                    if ui.add(launch_btn).clicked() {
                        self.launch_selected();
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                if inspector_button(ui, "Edit Instance & Mods") {
                    self.view = WorkspaceView::EditInstance;
                    self.refresh_selected_instance_details();
                }
                if inspector_button(ui, "Download Mods / Shaders") {
                    self.browser_mc_filter = inst.mc_version.clone();
                    self.browser_loader_filter = Some(inst.loader);
                    self.browser_type = ModrinthProjectType::Mod;
                    self.view = WorkspaceView::ModrinthBrowser;
                    self.trigger_modrinth_search();
                }
                if inspector_button(ui, "Duplicate Instance") {
                    self.duplicate_selected_instance(&inst);
                }
                if inspector_button(ui, "Change Icon...") {
                    self.pick_custom_instance_icon(inst.clone());
                }
                if inspector_button(ui, "Export .mrpack") {
                    self.export_selected_mrpack();
                }
                if inspector_button(ui, "Open .minecraft Folder") {
                    let dir = inst.minecraft_dir(&self.instances_root());
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = open::that(dir);
                }

                ui.add_space(8.0);
                if self.confirm_delete_id.as_deref() == Some(&inst.id) {
                    Frame::new()
                        .fill(Color32::from_rgb(64, 28, 30))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(8))
                        .show(ui, |ui| {
                            ui.label(RichText::new("Delete this instance permanently?").size(11.5).color(Color32::WHITE));
                            ui.horizontal(|ui| {
                                if ui.button("Confirm Delete").clicked() {
                                    let _ = launcher::delete_instance(&self.instances_root(), &inst.id);
                                    self.confirm_delete_id = None;
                                    self.reload_instances();
                                    self.view = WorkspaceView::Instances;
                                }
                                if ui.button("Cancel").clicked() {
                                    self.confirm_delete_id = None;
                                }
                            });
                        });
                } else {
                    let del_btn = egui::Button::new(RichText::new("Delete Instance").color(Color32::from_rgb(235, 130, 130)))
                        .fill(Color32::from_rgb(44, 30, 34))
                        .min_size(Vec2::new(ui.available_width(), 28.0));
                    if ui.add(del_btn).clicked() {
                        self.confirm_delete_id = Some(inst.id.clone());
                    }
                }

                ui.add_space(10.0);
                ui.separator();
                ui.label(RichText::new("Quick Info").strong().size(12.0));
                if self.detail_instance_id.as_deref() == Some(&inst.id) {
                    ui.label(
                        RichText::new(format!(
                            "Mods: {} | Packs: {} | Shaders: {}\nScreenshots: {} | Worlds: {}",
                            self.installed_mods.len(),
                            self.installed_resourcepacks.len(),
                            self.installed_shaders.len(),
                            self.screenshots.len(),
                            self.worlds.len()
                        ))
                        .size(11.0)
                        .color(Color32::from_rgb(155, 165, 180)),
                    );
                }
                if inst.is_managed_smp && !self.manifest.servers.is_empty() {
                    ui.add_space(6.0);
                    ui.label(RichText::new("Server Addresses").strong().size(11.5));
                    for srv in &self.manifest.servers {
                        ui.label(RichText::new(&srv.name).size(10.5).color(Color32::from_rgb(135, 210, 145)));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&srv.ip).monospace().size(10.5));
                            if ui.small_button("Copy").clicked() {
                                ui.ctx().copy_text(srv.ip.clone());
                                self.banner_info = Some(format!("Copied {}", srv.ip));
                            }
                        });
                    }
                }
            });
    }

    fn render_banners(&mut self, ui: &mut egui::Ui) {
        if let Some(err) = self.banner_error.clone() {
            Frame::new()
                .fill(Color32::from_rgb(76, 28, 32))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(190, 70, 75)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("[Error] {}", err)).color(Color32::WHITE));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("Dismiss").clicked() {
                                self.banner_error = None;
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        }
        if let Some(info) = self.banner_info.clone() {
            Frame::new()
                .fill(Color32::from_rgb(28, 62, 40))
                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(70, 165, 95)))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(info).color(Color32::from_rgb(215, 250, 220)));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.small_button("OK").clicked() {
                                self.banner_info = None;
                            }
                        });
                    });
                });
            ui.add_space(6.0);
        }
    }

    fn render_home_workspace(&mut self, ui: &mut egui::Ui) {
        let mut active_inst = self
            .selected_instance()
            .cloned()
            .or_else(|| {
                self.instances
                    .iter()
                    .find(|i| i.unsup_url.is_some())
                    .cloned()
            })
            .or_else(|| self.instances.first().cloned());

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            // 1. Featured Starting Menu Hero Card
            Frame::new()
                .fill(Color32::from_rgb(20, 32, 26))
                .stroke(Stroke::new(1.5_f32, Color32::from_rgb(56, 155, 88)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::same(18))
                .show(ui, |ui| {
                    let meta = active_inst
                        .as_ref()
                        .and_then(|i| self.unsup_meta_cache.get(&i.id))
                        .cloned();

                    ui.horizontal(|ui| {
                        let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                        paint_grass_block_icon(ui.painter(), icon_rect);
                        ui.add_space(10.0);

                        ui.vertical(|ui| {
                            let title = active_inst
                                .as_ref()
                                .map(|i| i.name.as_str())
                                .unwrap_or("Grass Aero SMP");
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(title)
                                        .strong()
                                        .size(21.0)
                                        .color(Color32::from_rgb(236, 253, 245)),
                                );
                                ui.add_space(6.0);
                                let ver_badge = meta
                                    .as_ref()
                                    .map(|m| format!("unsup v{} ({} mods)", m.version, m.mod_count))
                                    .unwrap_or_else(|| "unsup auto-sync".to_string());
                                Frame::new()
                                    .fill(Color32::from_rgb(28, 72, 45))
                                    .corner_radius(CornerRadius::same(5))
                                    .inner_margin(Margin::symmetric(8, 2))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(ver_badge)
                                                .size(11.0)
                                                .strong()
                                                .color(Color32::from_rgb(134, 239, 172)),
                                        );
                                    });
                            });

                            if let Some(ref inst) = active_inst {
                                let loader_txt = format!(
                                    "{} {} • {} • Creative Aero SMP",
                                    inst.loader.display_name(),
                                    inst.mc_version,
                                    inst.loader_version.as_deref().unwrap_or("auto")
                                );
                                ui.label(
                                    RichText::new(loader_txt)
                                        .size(12.5)
                                        .color(Color32::from_rgb(167, 243, 208)),
                                );
                            }
                            ui.label(
                                RichText::new("Server: cheerleader-griffin.tun.ply.gg  |  Create Aeronautics + Gyroscopes + Big Cannons + Radars + HBS Satellites")
                                    .size(11.5)
                                    .color(Color32::from_rgb(156, 175, 165)),
                            );
                        });
                    });

                    ui.add_space(12.0);
                    ui.horizontal_wrapped(|ui| {
                        let is_running = self.running.is_some();
                        let launch_lbl = if self.busy_pack_op {
                            "Syncing..."
                        } else if is_running {
                            "Game Running..."
                        } else {
                            "Auto-Sync & Play"
                        };
                        let play_btn = egui::Button::new(
                            RichText::new(launch_lbl)
                                .strong()
                                .size(14.0)
                                .color(Color32::WHITE),
                        )
                        .fill(if is_running || self.busy_pack_op {
                            Color32::from_rgb(55, 65, 75)
                        } else {
                            Color32::from_rgb(34, 150, 74)
                        })
                        .min_size(Vec2::new(165.0, 34.0));

                        if ui
                            .add_enabled(!is_running && !self.busy_pack_op && active_inst.is_some(), play_btn)
                            .clicked()
                        {
                            if let Some(ref inst) = active_inst {
                                self.selected_instance_id = Some(inst.id.clone());
                            }
                            self.launch_selected();
                        }

                        if let Some(ref inst) = active_inst {
                            if inst.unsup_url.is_some()
                                && ui
                                    .add_enabled(
                                        !self.busy_pack_op && !is_running,
                                        egui::Button::new("Sync Mods Now").min_size(Vec2::new(115.0, 34.0)),
                                    )
                                    .clicked()
                            {
                                self.trigger_unsup_sync(inst.clone());
                            }
                        }

                        if ui
                            .add(egui::Button::new("Copy Java IP").min_size(Vec2::new(100.0, 34.0)))
                            .clicked()
                        {
                            ui.ctx().copy_text("cheerleader-griffin.tun.ply.gg".to_string());
                            self.banner_info = Some("Copied server IP: cheerleader-griffin.tun.ply.gg".to_string());
                        }

                        if let Some(ref inst) = active_inst {
                            if ui
                                .add(egui::Button::new("Open Instance").min_size(Vec2::new(108.0, 34.0)))
                                .clicked()
                            {
                                self.selected_instance_id = Some(inst.id.clone());
                                self.refresh_selected_instance_details();
                                self.view = WorkspaceView::EditInstance;
                            }
                        }
                    });
                });

            ui.add_space(12.0);

            // 2. Two-column panel: Left = Client-Side Customization (unsup flavors), Right = Addons & Quick Actions
            ui.columns(2, |cols| {
                // LEFT: Client-side unsup flavor customizer
                Frame::new()
                    .fill(Color32::from_rgb(26, 30, 38))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 56, 70)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(14))
                    .show(&mut cols[0], |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Client-Side Mods (unsup Flavors)")
                                    .strong()
                                    .size(14.5)
                                    .color(Color32::from_rgb(225, 240, 230)),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Refresh").clicked() {
                                    self.refresh_selected_unsup_meta();
                                }
                            });
                        });
                        ui.label(
                            RichText::new("Toggle optional client-only mods — automatically installed or removed before launch:")
                                .size(11.5)
                                .color(Color32::from_rgb(148, 160, 175)),
                        );
                        ui.add_space(8.0);

                        if let Some(ref mut inst) = active_inst {
                            let meta_opt = self.unsup_meta_cache.get(&inst.id).cloned();
                            let err_opt = self.unsup_meta_errors.get(&inst.id).cloned();
                            let is_loading = self.unsup_meta_loading.contains(&inst.id);

                            if inst.unsup_url.is_none() {
                                ui.label(
                                    RichText::new("Select Grass Aero SMP or link an unsup.ini / pack.toml URL in Instance Settings.")
                                        .size(12.0)
                                        .color(Color32::from_rgb(160, 170, 180)),
                                );
                            } else if let Some(meta) = meta_opt {
                                if meta.flavor_groups.is_empty() {
                                    ui.label("This pack has no optional flavor toggles.");
                                } else {
                                    let mut changed = false;
                                    for fg in &meta.flavor_groups {
                                        let cur = inst
                                            .unsup_flavors
                                            .get(&fg.id)
                                            .cloned()
                                            .or_else(|| fg.default_choice.clone())
                                            .unwrap_or_default();

                                        Frame::new()
                                            .fill(Color32::from_rgb(32, 37, 47))
                                            .corner_radius(CornerRadius::same(6))
                                            .inner_margin(Margin::same(9))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.label(RichText::new(&fg.name).strong().size(12.5).color(Color32::WHITE));
                                                    if fg.choices.len() == 2 {
                                                        let on_choice = fg.choices.iter().find(|c| c.id.ends_with("_on") || c.name.eq_ignore_ascii_case("Enabled"));
                                                        let off_choice = fg.choices.iter().find(|c| c.id.ends_with("_off") || c.name.to_lowercase().starts_with("disabled"));
                                                        if let (Some(on_c), Some(off_c)) = (on_choice, off_choice) {
                                                            let enabled = cur == on_c.id;
                                                            let (pill_txt, pill_bg, pill_fg) = if enabled {
                                                                ("ON", Color32::from_rgb(34, 145, 72), Color32::WHITE)
                                                            } else {
                                                                ("OFF", Color32::from_rgb(55, 62, 74), Color32::from_rgb(195, 205, 218))
                                                            };
                                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                                let toggle = egui::Button::new(RichText::new(pill_txt).strong().size(11.0).color(pill_fg))
                                                                    .fill(pill_bg)
                                                                    .min_size(Vec2::new(42.0, 22.0));
                                                                if ui.add(toggle).clicked() {
                                                                    let next = if !enabled { on_c.id.clone() } else { off_c.id.clone() };
                                                                    inst.unsup_flavors.insert(fg.id.clone(), next);
                                                                    changed = true;
                                                                }
                                                            });
                                                        }
                                                    }
                                                });
                                                if !fg.description.is_empty() {
                                                    ui.label(
                                                        RichText::new(&fg.description)
                                                            .size(11.0)
                                                            .color(Color32::from_rgb(155, 168, 182)),
                                                    );
                                                }
                                                if fg.choices.len() > 2 {
                                                    ui.horizontal_wrapped(|ui| {
                                                        for ch in &fg.choices {
                                                            if ui.selectable_label(cur == ch.id, &ch.name).clicked() {
                                                                inst.unsup_flavors.insert(fg.id.clone(), ch.id.clone());
                                                                changed = true;
                                                            }
                                                        }
                                                    });
                                                }
                                            });
                                        ui.add_space(5.0);
                                    }
                                    if changed {
                                        let _ = importers::save_instance_config(&self.instances_root(), inst);
                                        let mc_dir = inst.minecraft_dir(&self.instances_root());
                                        if let Some(ref u) = inst.unsup_url {
                                            let _ = unsup::write_unsup_ini_flavors(&mc_dir, u, &inst.unsup_flavors);
                                        }
                                        if let Some(slot) = self.instances.iter_mut().find(|x| x.id == inst.id) {
                                            *slot = inst.clone();
                                        }
                                        self.banner_info = Some("Saved flavor preferences! Click 'Apply & Sync' or 'Auto-Sync & Play'.".to_string());
                                    }
                                    ui.add_space(4.0);
                                    if ui
                                        .add_enabled(
                                            !self.busy_pack_op && self.running.is_none(),
                                            egui::Button::new("Apply & Sync Selection").min_size(Vec2::new(165.0, 28.0)),
                                        )
                                        .clicked()
                                    {
                                        self.trigger_unsup_sync(inst.clone());
                                    }
                                }
                            } else if is_loading {
                                ui.label(RichText::new("Fetching unsup.toml flavors from cloud1...").color(Color32::from_rgb(120, 200, 150)));
                            } else if let Some(err) = err_opt {
                                ui.label(RichText::new(format!("Could not reach unsup host: {}", err)).size(11.5).color(Color32::from_rgb(235, 145, 120)));
                            }
                        }
                    });

                // RIGHT: Pack highlights + Quick launcher actions
                Frame::new()
                    .fill(Color32::from_rgb(26, 30, 38))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(48, 56, 70)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(14))
                    .show(&mut cols[1], |ui| {
                        ui.label(
                            RichText::new("What's Inside Grass Aero SMP")
                                .strong()
                                .size(14.5)
                                .color(Color32::from_rgb(225, 240, 230)),
                        );
                        ui.add_space(6.0);
                        let highlights = [
                            ("Physics & Flight", "Create Aeronautics 1.3.3, Sable 2.0.6, SableBeyond, Encased Fluid Pipes, Toolgun, Transmission & Linkage"),
                            ("Gyroscopes & Controls", "Create Aeronautics: Gyroscope Stabilizers 1.2.2 + Create: Aeroworks 1.5.0 (gyroscopes & flight blocks)"),
                            ("Combat & Space", "Create Big Cannons, CBC Going Ballistic, Create Radars, Aero Radar, HBS Satellites"),
                            ("Performance & Building", "Sodium 0.8.13 (Veil 4.3.2 compatible), Lithium, FerriteCore, ModernFix, Create Deco, Copycats+, Chisels & Bits"),
                        ];
                        for (head, desc) in highlights {
                            Frame::new()
                                .fill(Color32::from_rgb(32, 37, 47))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(9))
                                .show(ui, |ui| {
                                    ui.label(RichText::new(head).strong().size(12.0).color(Color32::from_rgb(134, 239, 172)));
                                    ui.label(RichText::new(desc).size(11.0).color(Color32::from_rgb(175, 186, 198)));
                                });
                            ui.add_space(5.0);
                        }

                        ui.add_space(6.0);
                        ui.label(RichText::new("Quick Actions").strong().size(13.0));
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("All Instances").clicked() {
                                self.view = WorkspaceView::Instances;
                            }
                            if ui.button("+ Import Zip / .mrpack").clicked() {
                                self.pick_and_import_pack();
                            }
                            if ui.button("+ New / Link unsup").clicked() {
                                self.new_draft = NewInstanceDraft {
                                    open: true,
                                    name: String::new(),
                                    group: "Auto-Updating (unsup)".to_string(),
                                    mc_version: "1.21.1".to_string(),
                                    loader: ModLoader::NeoForge,
                                    unsup_url: String::new(),
                                    notes: String::new(),
                                };
                            }
                            if ui.button("Switch Account").clicked() {
                                self.show_accounts_modal = true;
                            }
                        });
                    });
            });
        });
    }

    fn render_instances_workspace(&mut self, ui: &mut egui::Ui) {
        // Filter + group header bar
        let mut groups: Vec<String> = vec!["All".to_string()];
        let mut seen = HashSet::new();
        for inst in &self.instances {
            if seen.insert(inst.group.clone()) {
                groups.push(inst.group.clone());
            }
        }

        ui.horizontal(|ui| {
            ui.label(RichText::new("Instances").strong().size(17.0));
            ui.add_space(12.0);
            for g in &groups {
                let selected = &self.selected_group_filter == g;
                if ui.selectable_label(selected, g).clicked() {
                    self.selected_group_filter = g.clone();
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.instance_search)
                        .hint_text("Filter instances...")
                        .desired_width(190.0),
                );
            });
        });
        ui.add_space(8.0);

        let search_q = self.instance_search.to_lowercase();
        let filtered: Vec<InstanceConfig> = self
            .instances
            .iter()
            .filter(|i| {
                (self.selected_group_filter == "All" || i.group == self.selected_group_filter)
                    && (search_q.is_empty()
                        || i.name.to_lowercase().contains(&search_q)
                        || i.mc_version.to_lowercase().contains(&search_q))
            })
            .cloned()
            .collect();

        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let card_w = 215.0;
            let avail_w = ui.available_width();
            let cols = ((avail_w / (card_w + 12.0)).floor() as usize).max(1);

            for chunk in filtered.chunks(cols) {
                ui.horizontal(|ui| {
                    for inst in chunk {
                        let is_sel = self.selected_instance_id.as_deref() == Some(&inst.id);
                        let bg = if is_sel {
                            Color32::from_rgb(36, 48, 64)
                        } else {
                            Color32::from_rgb(28, 32, 40)
                        };
                        let border = if is_sel {
                            Color32::from_rgb(84, 194, 102)
                        } else {
                            Color32::from_rgb(48, 55, 68)
                        };

                        let resp = Frame::new()
                            .fill(bg)
                            .stroke(Stroke::new(if is_sel { 1.8_f32 } else { 1.0_f32 }, border))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_width(card_w - 26.0);
                                ui.set_height(145.0);
                                ui.vertical_centered(|ui| {
                                    self.draw_instance_icon(ui, inst, 54.0);
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new(&inst.name)
                                            .strong()
                                            .size(14.0)
                                            .color(Color32::WHITE),
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "{} {}",
                                            inst.loader.display_name(),
                                            inst.mc_version
                                        ))
                                        .size(11.5)
                                        .color(loader_color(inst.loader)),
                                    );
                                    ui.label(
                                        RichText::new(&inst.group)
                                            .size(10.5)
                                            .color(Color32::from_rgb(135, 145, 160)),
                                    );
                                    if inst.play_time_secs > 0 {
                                        ui.label(
                                            RichText::new(format_duration(inst.play_time_secs))
                                                .size(10.5)
                                                .color(Color32::from_rgb(115, 185, 130)),
                                        );
                                    }
                                });
                            })
                            .response
                            .interact(Sense::click());

                        if resp.clicked() {
                            self.selected_instance_id = Some(inst.id.clone());
                            self.config.selected_instance_id = Some(inst.id.clone());
                            self.save_cfg();
                            self.refresh_selected_instance_details();
                            self.refresh_selected_unsup_meta();
                        }
                        if resp.double_clicked() {
                            self.selected_instance_id = Some(inst.id.clone());
                            self.launch_selected();
                        }
                        let card_inst = inst.clone();
                        resp.context_menu(|ui| {
                            if ui.button("Launch").clicked() {
                                self.selected_instance_id = Some(card_inst.id.clone());
                                self.launch_selected();
                                ui.close_menu();
                            }
                            if ui.button("Edit Instance & Mods").clicked() {
                                self.selected_instance_id = Some(card_inst.id.clone());
                                self.view = WorkspaceView::EditInstance;
                                self.refresh_selected_instance_details();
                                ui.close_menu();
                            }
                            if ui.button("Duplicate Instance").clicked() {
                                self.duplicate_selected_instance(&card_inst);
                                ui.close_menu();
                            }
                            if ui.button("Change Icon...").clicked() {
                                self.pick_custom_instance_icon(card_inst.clone());
                                ui.close_menu();
                            }
                            if ui.button("Export .mrpack").clicked() {
                                self.selected_instance_id = Some(card_inst.id.clone());
                                self.export_selected_mrpack();
                                ui.close_menu();
                            }
                            if ui.button("Open .minecraft Folder").clicked() {
                                let d = card_inst.minecraft_dir(&self.instances_root());
                                let _ = std::fs::create_dir_all(&d);
                                let _ = open::that(d);
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("Delete Instance").clicked() {
                                self.selected_instance_id = Some(card_inst.id.clone());
                                self.confirm_delete_id = Some(card_inst.id.clone());
                                ui.close_menu();
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
                ui.add_space(8.0);
            }
        });
    }

    fn render_modrinth_browser(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("<- Back").clicked() {
                self.view = WorkspaceView::Instances;
            }
            ui.label(RichText::new("Modrinth Browser").strong().size(17.0));
            ui.add_space(8.0);
            for ptype in ModrinthProjectType::all() {
                let selected = self.browser_type == *ptype;
                if ui.selectable_label(selected, ptype.display_name()).clicked() {
                    self.browser_type = *ptype;
                    self.trigger_modrinth_search();
                }
            }
        });
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            let enter = ui
                .add(
                    egui::TextEdit::singleline(&mut self.browser_query)
                        .hint_text("Search mods, modpacks, shaders, resource packs...")
                        .desired_width(300.0),
                )
                .lost_focus()
                && ui.input(|i| i.key_pressed(egui::Key::Enter));

            ui.label("MC:");
            ui.add(egui::TextEdit::singleline(&mut self.browser_mc_filter).desired_width(72.0));

            if matches!(self.browser_type, ModrinthProjectType::Mod | ModrinthProjectType::Modpack) {
                let cur_label = self
                    .browser_loader_filter
                    .map(|l| l.display_name())
                    .unwrap_or("Any");
                egui::ComboBox::from_id_salt("mr_loader_combo")
                    .selected_text(format!("Loader: {}", cur_label))
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(self.browser_loader_filter.is_none(), "Any").clicked() {
                            self.browser_loader_filter = None;
                        }
                        for &l in ModLoader::all() {
                            if l == ModLoader::Vanilla {
                                continue;
                            }
                            if ui
                                .selectable_label(self.browser_loader_filter == Some(l), l.display_name())
                                .clicked()
                            {
                                self.browser_loader_filter = Some(l);
                            }
                        }
                    });
            }

            if ui.button("Search").clicked() || enter {
                self.trigger_modrinth_search();
            }

            if self.browser_type != ModrinthProjectType::Modpack && !self.instances.is_empty() {
                let target_name = self
                    .selected_instance()
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| "Select Instance".to_string());
                let inst_list = self.instances.clone();
                egui::ComboBox::from_id_salt("mr_target_inst_combo")
                    .selected_text(format!("Target: {}", target_name))
                    .show_ui(ui, |ui| {
                        for cand in inst_list {
                            let is_sel = self.selected_instance_id.as_deref() == Some(&cand.id);
                            if ui.selectable_label(is_sel, format!("{} ({})", cand.name, cand.mc_version)).clicked() {
                                self.selected_instance_id = Some(cand.id);
                                self.browser_mc_filter = cand.mc_version;
                                self.browser_loader_filter = Some(cand.loader);
                            }
                        }
                    });
            }
        });
        ui.add_space(8.0);

        if self.browser_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Fetching Modrinth catalog & icons...");
            });
            return;
        }
        if let Some(err) = &self.browser_error {
            ui.label(RichText::new(err).color(Color32::from_rgb(240, 115, 115)));
            return;
        }

        let hits = self.browser_results.clone();
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for hit in hits {
                Frame::new()
                    .fill(Color32::from_rgb(28, 32, 40))
                    .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 52, 64)))
                    .corner_radius(CornerRadius::same(7))
                    .inner_margin(Margin::same(10))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            // Real Mod / Modpack Logo!
                            let tex = hit.icon_url.as_deref().and_then(|u| {
                                self.textures
                                    .get_url(ui.ctx(), &self.client, self.rt.handle(), &self.tx, u, 96)
                            });
                            if let Some(tid) = tex {
                                ui.add(
                                    egui::Image::new((tid, Vec2::splat(52.0)))
                                        .corner_radius(CornerRadius::same(6)),
                                );
                            } else {
                                let (r, _) = ui.allocate_exact_size(Vec2::splat(52.0), Sense::hover());
                                paint_mod_placeholder_icon(ui.painter(), r, &hit.title);
                            }

                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.set_width((ui.available_width() - 120.0).max(200.0));
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(&hit.title).strong().size(14.5).color(Color32::WHITE));
                                    ui.label(
                                        RichText::new(format!("by {}", hit.author))
                                            .size(11.5)
                                            .color(Color32::from_rgb(140, 155, 175)),
                                    );
                                    ui.label(
                                        RichText::new(format!("{} downloads", format_downloads(hit.downloads)))
                                            .size(11.0)
                                            .color(Color32::from_rgb(115, 200, 130)),
                                    );
                                });
                                ui.label(
                                    RichText::new(&hit.description)
                                        .size(12.0)
                                        .color(Color32::from_rgb(190, 198, 210)),
                                );
                                if !hit.categories.is_empty() {
                                    ui.horizontal_wrapped(|ui| {
                                        for cat in hit.categories.iter().take(5) {
                                            Frame::new()
                                                .fill(Color32::from_rgb(38, 44, 56))
                                                .corner_radius(CornerRadius::same(4))
                                                .inner_margin(Margin::symmetric(5, 1))
                                                .show(ui, |ui| {
                                                    ui.label(RichText::new(cat).size(10.0).color(Color32::from_rgb(165, 180, 200)));
                                                });
                                        }
                                    });
                                }
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let btn_lbl = if self.browser_type == ModrinthProjectType::Modpack {
                                    "Install Pack"
                                } else {
                                    "Install"
                                };
                                let btn = egui::Button::new(RichText::new(btn_lbl).strong().color(Color32::WHITE))
                                    .fill(Color32::from_rgb(44, 138, 86))
                                    .min_size(Vec2::new(92.0, 32.0));
                                if ui.add_enabled(!self.busy_pack_op, btn).clicked() {
                                    self.install_modrinth_hit(hit.clone());
                                }
                            });
                        });
                    });
                ui.add_space(6.0);
            }
        });
    }

    fn render_edit_instance(&mut self, ui: &mut egui::Ui) {
        let Some(mut inst) = self.selected_instance().cloned() else {
            self.view = WorkspaceView::Instances;
            return;
        };

        ui.horizontal(|ui| {
            if ui.button("<- Back to Instances").clicked() {
                self.view = WorkspaceView::Instances;
            }
            ui.label(RichText::new(format!("Edit: {}", inst.name)).strong().size(17.0));
            ui.add_space(10.0);
            for (tab, label) in [
                (EditTab::Mods, "Mods"),
                (EditTab::ResourcePacks, "Resource Packs"),
                (EditTab::Shaders, "Shaders"),
                (EditTab::Screenshots, "Screenshots"),
                (EditTab::Worlds, "Worlds"),
                (EditTab::Settings, "Settings"),
                (EditTab::Console, "Logs"),
            ] {
                if ui.selectable_label(self.edit_tab == tab, label).clicked() {
                    self.edit_tab = tab;
                }
            }
        });
        ui.separator();

        match self.edit_tab {
            EditTab::Mods => {
                ui.horizontal(|ui| {
                    if ui.button("+ Add Local .jar").clicked() {
                        self.add_local_jar_mod();
                    }
                    if ui.button("Download from Modrinth").clicked() {
                        self.browser_mc_filter = inst.mc_version.clone();
                        self.browser_loader_filter = Some(inst.loader);
                        self.browser_type = ModrinthProjectType::Mod;
                        self.view = WorkspaceView::ModrinthBrowser;
                        self.trigger_modrinth_search();
                    }
                    if ui.button("Refresh").clicked() {
                        self.refresh_selected_instance_details();
                    }
                    ui.label(
                        RichText::new(format!("{} mod(s) installed", self.installed_mods.len()))
                            .color(Color32::from_rgb(155, 165, 180)),
                    );
                });
                ui.add_space(6.0);

                let mods = self.installed_mods.clone();
                let mut changed = false;
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    for m in &mods {
                        Frame::new()
                            .fill(Color32::from_rgb(28, 32, 40))
                            .stroke(Stroke::new(1.0_f32, Color32::from_rgb(46, 52, 64)))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let mut enabled = m.enabled;
                                    if ui.checkbox(&mut enabled, "").changed() {
                                        if launcher::toggle_disabled_file(&m.path).is_ok() {
                                            changed = true;
                                        }
                                    }

                                    let key = format!("modjar:{}", m.path.display());
                                    let tex = m.icon_bytes.as_ref().and_then(|bytes| {
                                        self.textures.get_local(
                                            ui.ctx(),
                                            self.rt.handle(),
                                            &self.tx,
                                            &key,
                                            LocalImageSource::Bytes(bytes.clone()),
                                            64,
                                        )
                                    });
                                    if let Some(tid) = tex {
                                        ui.add(
                                            egui::Image::new((tid, Vec2::splat(32.0)))
                                                .corner_radius(CornerRadius::same(5)),
                                        );
                                    } else {
                                        let (r, _) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::hover());
                                        paint_mod_placeholder_icon(ui.painter(), r, &m.mod_name);
                                    }

                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            let name_col = if m.enabled {
                                                Color32::WHITE
                                            } else {
                                                Color32::from_rgb(130, 138, 150)
                                            };
                                            ui.label(RichText::new(&m.mod_name).strong().size(13.5).color(name_col));
                                            if !m.version.is_empty() {
                                                ui.label(RichText::new(&m.version).size(11.5).color(Color32::from_rgb(130, 195, 145)));
                                            }
                                            ui.label(
                                                RichText::new(format!("({})", format_bytes(m.size_bytes)))
                                                    .size(11.0)
                                                    .color(Color32::from_rgb(135, 145, 160)),
                                            );
                                        });
                                        let sub = if !m.description.is_empty() {
                                            m.description.lines().next().unwrap_or("").to_string()
                                        } else {
                                            m.file_name.clone()
                                        };
                                        ui.label(RichText::new(sub).size(11.0).color(Color32::from_rgb(160, 170, 185)));
                                    });

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.small_button("Delete").clicked() {
                                            let _ = std::fs::remove_file(&m.path);
                                            changed = true;
                                        }
                                    });
                                });
                            });
                        ui.add_space(4.0);
                    }
                });
                if changed {
                    self.refresh_selected_instance_details();
                }
            }
            EditTab::ResourcePacks | EditTab::Shaders => {
                let is_shader = self.edit_tab == EditTab::Shaders;
                ui.horizontal(|ui| {
                    if ui.button("Download from Modrinth").clicked() {
                        self.browser_mc_filter = inst.mc_version.clone();
                        self.browser_type = if is_shader {
                            ModrinthProjectType::Shader
                        } else {
                            ModrinthProjectType::ResourcePack
                        };
                        self.view = WorkspaceView::ModrinthBrowser;
                        self.trigger_modrinth_search();
                    }
                    if ui.button("Open Folder").clicked() {
                        let sub = if is_shader { "shaderpacks" } else { "resourcepacks" };
                        let p = inst.minecraft_dir(&self.instances_root()).join(sub);
                        let _ = std::fs::create_dir_all(&p);
                        let _ = open::that(p);
                    }
                });
                ui.add_space(6.0);
                let items = if is_shader {
                    self.installed_shaders.clone()
                } else {
                    self.installed_resourcepacks.clone()
                };
                let mut changed = false;
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    if items.is_empty() {
                        ui.label("No packs installed yet.");
                    }
                    for item in &items {
                        ui.horizontal(|ui| {
                            let mut enabled = item.enabled;
                            if ui.checkbox(&mut enabled, "").changed() && launcher::toggle_disabled_file(&item.path).is_ok() {
                                changed = true;
                            }
                            ui.label(&item.file_name);
                            ui.label(RichText::new(format_bytes(item.size_bytes)).size(11.0).color(Color32::GRAY));
                            if ui.small_button("Delete").clicked() {
                                if item.path.is_dir() {
                                    let _ = std::fs::remove_dir_all(&item.path);
                                } else {
                                    let _ = std::fs::remove_file(&item.path);
                                }
                                changed = true;
                            }
                        });
                    }
                });
                if changed {
                    self.refresh_selected_instance_details();
                }
            }
            EditTab::Screenshots => {
                ui.horizontal(|ui| {
                    if ui.button("Open Screenshots Folder").clicked() {
                        let p = inst.minecraft_dir(&self.instances_root()).join("screenshots");
                        let _ = std::fs::create_dir_all(&p);
                        let _ = open::that(p);
                    }
                    ui.label(format!("{} screenshot(s)", self.screenshots.len()));
                });
                ui.add_space(8.0);
                let shots = self.screenshots.clone();
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    if shots.is_empty() {
                        ui.label("No screenshots taken in this instance yet.");
                        return;
                    }
                    ui.horizontal_wrapped(|ui| {
                        for shot in &shots {
                            Frame::new()
                                .fill(Color32::from_rgb(28, 32, 40))
                                .stroke(Stroke::new(1.0_f32, Color32::from_rgb(50, 56, 68)))
                                .corner_radius(CornerRadius::same(6))
                                .inner_margin(Margin::same(6))
                                .show(ui, |ui| {
                                    ui.set_width(220.0);
                                    ui.vertical_centered(|ui| {
                                        let key = format!("shot:{}", shot.path.display());
                                        let tex = self.textures.get_local(
                                            ui.ctx(),
                                            self.rt.handle(),
                                            &self.tx,
                                            &key,
                                            LocalImageSource::File(shot.path.clone()),
                                            320,
                                        );
                                        if let Some(tid) = tex {
                                            if ui.add(egui::ImageButton::new((tid, Vec2::new(208.0, 117.0)))).clicked() {
                                                let _ = open::that(&shot.path);
                                            }
                                        } else {
                                            ui.allocate_exact_size(Vec2::new(208.0, 117.0), Sense::hover());
                                        }
                                        ui.label(
                                            RichText::new(format!("{} ({})", shot.file_name, format_bytes(shot.size_bytes)))
                                                .size(10.5),
                                        );
                                    });
                                });
                        }
                    });
                });
            }
            EditTab::Worlds => {
                let worlds = self.worlds.clone();
                if worlds.is_empty() {
                    ui.label("No singleplayer saves in this instance yet.");
                } else {
                    for w in worlds {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&w.folder_name).strong());
                            ui.label(format_bytes(w.size_bytes));
                            if ui.small_button("Open Folder").clicked() {
                                let _ = open::that(&w.path);
                            }
                            if ui.small_button("Backup (.zip)").clicked() {
                                if let Some(dest) = rfd::FileDialog::new()
                                    .set_file_name(&format!("{}-backup.zip", w.folder_name))
                                    .add_filter("Zip Archive (.zip)", &["zip"])
                                    .save_file()
                                {
                                    match importers::backup_world_zip(&w.path, &dest) {
                                        Ok(p) => {
                                            self.banner_info = Some(format!("Backed up world '{}' to {}", w.folder_name, p.display()));
                                        }
                                        Err(e) => self.banner_error = Some(e),
                                    }
                                }
                            }
                        });
                    }
                }
            }
            EditTab::Settings => {
                let mut save_needed = false;
                ui.label("Instance Name:");
                if ui.text_edit_singleline(&mut inst.name).changed() {
                    save_needed = true;
                }
                ui.label("Group:");
                if ui.text_edit_singleline(&mut inst.group).changed() {
                    save_needed = true;
                }
                ui.horizontal(|ui| {
                    ui.label("Minecraft Version:");
                    if ui.add(egui::TextEdit::singleline(&mut inst.mc_version).desired_width(100.0)).changed() {
                        save_needed = true;
                    }
                    egui::ComboBox::from_id_salt("edit_loader_combo")
                        .selected_text(inst.loader.display_name())
                        .show_ui(ui, |ui| {
                            for &l in ModLoader::all() {
                                if ui.selectable_label(inst.loader == l, l.display_name()).clicked() {
                                    inst.loader = l;
                                    save_needed = true;
                                }
                            }
                        });
                });
                let mut ram_str = inst.ram_mb_override.map(|v| v.to_string()).unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label("RAM Override (MB, blank = global):");
                    if ui.add(egui::TextEdit::singleline(&mut ram_str).desired_width(90.0)).changed() {
                        inst.ram_mb_override = ram_str.trim().parse::<u32>().ok();
                        save_needed = true;
                    }
                });
                let mut jvm_str = inst.jvm_args_override.clone().unwrap_or_default();
                ui.label("JVM Args Override (blank = global):");
                if ui.text_edit_singleline(&mut jvm_str).changed() {
                    inst.jvm_args_override = if jvm_str.trim().is_empty() { None } else { Some(jvm_str) };
                    save_needed = true;
                }
                ui.label("unsup URL (unsup.ini or pack.toml for auto-sync):");
                let mut u_str = inst.unsup_url.clone().unwrap_or_default();
                ui.horizontal(|ui| {
                    if ui.add(egui::TextEdit::singleline(&mut u_str).desired_width(360.0)).changed() {
                        inst.unsup_url = if u_str.trim().is_empty() {
                            None
                        } else {
                            Some(u_str.trim().to_string())
                        };
                        save_needed = true;
                    }
                    if inst.unsup_url.is_some()
                        && ui
                            .add_enabled(!self.busy_pack_op && self.running.is_none(), egui::Button::new("Sync Now"))
                            .clicked()
                    {
                        self.trigger_unsup_sync(inst.clone());
                    }
                });
                ui.label("Notes:");
                if ui.text_edit_multiline(&mut inst.notes).changed() {
                    save_needed = true;
                }
                if save_needed {
                    let _ = importers::save_instance_config(&self.instances_root(), &inst);
                    if let Some(slot) = self.instances.iter_mut().find(|i| i.id == inst.id) {
                        *slot = inst;
                    }
                }
            }
            EditTab::Console => {
                egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                    for l in &self.logs {
                        ui.label(RichText::new(l).monospace().size(11.5));
                    }
                });
            }
        }
    }

    fn render_modals(&mut self, ctx: &egui::Context) {
        // 1. New Instance Modal
        if self.new_draft.open {
            let mut open = self.new_draft.open;
            egui::Window::new("Create New Instance")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size([420.0, 320.0])
                .show(ctx, |ui| {
                    ui.label("Instance Name:");
                    ui.text_edit_singleline(&mut self.new_draft.name);
                    ui.add_space(4.0);
                    ui.label("Group:");
                    ui.text_edit_singleline(&mut self.new_draft.group);
                    ui.add_space(4.0);
                    ui.label("Minecraft Version:");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut self.new_draft.mc_version).desired_width(110.0));
                        for v in ["1.21.4", "1.21.1", "1.20.4", "26.2"] {
                            if ui.small_button(v).clicked() {
                                self.new_draft.mc_version = v.to_string();
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.label("Mod Loader:");
                    ui.horizontal_wrapped(|ui| {
                        for &l in ModLoader::all() {
                            if ui.selectable_label(self.new_draft.loader == l, l.display_name()).clicked() {
                                self.new_draft.loader = l;
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.label("Optional unsup URL (unsup.ini or pack.toml):");
                    ui.text_edit_singleline(&mut self.new_draft.unsup_url);
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        if ui.button("Create Instance").clicked() {
                            match launcher::create_new_instance(
                                &self.instances_root(),
                                &self.new_draft.name,
                                &self.new_draft.mc_version,
                                self.new_draft.loader,
                                &self.new_draft.group,
                                &self.new_draft.notes,
                            ) {
                                Ok(mut inst) => {
                                    let u = self.new_draft.unsup_url.trim().to_string();
                                    if !u.is_empty() {
                                        inst.unsup_url = Some(u);
                                        let _ = importers::save_instance_config(&self.instances_root(), &inst);
                                    }
                                    self.selected_instance_id = Some(inst.id);
                                    self.reload_instances();
                                    self.new_draft.open = false;
                                }
                                Err(e) => self.banner_error = Some(e),
                            }
                        }
                        if ui.button("Cancel").clicked() {
                            self.new_draft.open = false;
                        }
                    });
                });
            self.new_draft.open &= open;
        }

        // 2. Accounts Manager Modal
        if self.show_accounts_modal {
            let mut open = self.show_accounts_modal;
            egui::Window::new("Accounts Manager")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size([480.0, 420.0])
                .show(ctx, |ui| {
                    ui.label(RichText::new("Saved Accounts").strong());
                    ui.add_space(4.0);
                    let list = self.accounts.accounts.clone();
                    let active_id = self.accounts.active_account_id.clone();
                    let mut remove_id = None;
                    let mut activate_id = None;

                    for acc in &list {
                        let is_act = active_id.as_deref() == Some(&acc.id);
                        Frame::new()
                            .fill(if is_act {
                                Color32::from_rgb(34, 52, 42)
                            } else {
                                Color32::from_rgb(30, 34, 42)
                            })
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if let Some(tid) = self.skin_avatar_tex(ui.ctx(), acc) {
                                        ui.add(
                                            egui::Image::new((tid, Vec2::splat(26.0)))
                                                .corner_radius(CornerRadius::same(4)),
                                        );
                                    }
                                    ui.label(RichText::new(&acc.username).strong());
                                    ui.label(match acc.kind {
                                        AccountKind::Microsoft => "[Microsoft]",
                                        AccountKind::Offline => "[Offline]",
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if list.len() > 1 && ui.small_button("Remove").clicked() {
                                            remove_id = Some(acc.id.clone());
                                        }
                                        if !is_act && ui.small_button("Use").clicked() {
                                            activate_id = Some(acc.id.clone());
                                        } else if is_act {
                                            ui.label(RichText::new("Active").color(Color32::from_rgb(120, 230, 140)));
                                        }
                                    });
                                });
                            });
                        ui.add_space(3.0);
                    }

                    if let Some(id) = activate_id {
                        self.accounts.active_account_id = Some(id);
                        let _ = accounts::save_accounts(&base_data_dir(), &self.accounts);
                    }
                    if let Some(id) = remove_id {
                        self.accounts.accounts.retain(|a| a.id != id);
                        if self.accounts.active_account_id.as_deref() == Some(&id) {
                            self.accounts.active_account_id = self.accounts.accounts.first().map(|a| a.id.clone());
                        }
                        let _ = accounts::save_accounts(&base_data_dir(), &self.accounts);
                    }

                    ui.separator();
                    ui.label(RichText::new("Add Offline Account").strong());
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_offline_username)
                                .hint_text("Username (1-16 chars)")
                                .desired_width(220.0),
                        );
                        if ui.button("Add Offline").clicked() {
                            let acc = accounts::new_offline_account(&self.new_offline_username);
                            self.accounts.accounts.retain(|a| a.id != acc.id);
                            self.accounts.active_account_id = Some(acc.id.clone());
                            self.accounts.accounts.push(acc);
                            let _ = accounts::save_accounts(&base_data_dir(), &self.accounts);
                            self.new_offline_username.clear();
                        }
                    });

                    ui.separator();
                    ui.label(RichText::new("Add Microsoft Account (Device Code)").strong());
                    if self.config.msa_client_id.trim().is_empty() {
                        ui.label(
                            RichText::new("Configure your Minecraft-approved Azure Client ID in Settings to enable Microsoft sign-in.")
                                .size(11.5)
                                .color(Color32::from_rgb(225, 185, 105)),
                        );
                    }
                    if self.msa_state.in_progress {
                        ui.label(&self.msa_state.message);
                        if !self.msa_state.user_code.is_empty() {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&self.msa_state.user_code).strong().size(18.0));
                                if ui.button("Copy Code & Open Browser").clicked() {
                                    ui.ctx().copy_text(self.msa_state.user_code.clone());
                                    let _ = open::that(&self.msa_state.verification_uri);
                                }
                            });
                        }
                    } else if ui.button("Sign In with Microsoft").clicked() {
                        self.start_msa_login();
                    }
                });
            self.show_accounts_modal &= open;
        }

        // 3. Global Settings Modal
        if self.show_settings_modal {
            let mut open = self.show_settings_modal;
            egui::Window::new("Launcher Settings")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size([520.0, 475.0])
                .show(ctx, |ui| {
                    let mut changed = false;
                    ui.label(format!("Default Memory Allocation: {} MB", self.config.ram_mb));
                    if ui.add(egui::Slider::new(&mut self.config.ram_mb, 1024..=16384).step_by(512.0)).changed() {
                        changed = true;
                    }
                    ui.label("Default JVM Arguments:");
                    if ui.text_edit_singleline(&mut self.config.jvm_args).changed() {
                        changed = true;
                    }
                    ui.label("Java Binary Override (optional, blank = auto Adoptium / Shared JRE):");
                    if ui.text_edit_singleline(&mut self.config.java_path_override).changed() {
                        changed = true;
                    }
                    ui.add_space(6.0);
                    if ui.checkbox(
                        &mut self.config.reuse_other_launchers,
                        "Share assets, libraries & Java with other launchers (zero-space hardlinks)",
                    ).changed() {
                        shared_cache::set_enabled(self.config.reuse_other_launchers);
                        changed = true;
                    }
                    let detected = shared_cache::detected_launchers();
                    let (reused_cnt, saved_bytes) = shared_cache::session_stats();
                    let cache_txt = if detected.is_empty() {
                        "Detected launchers: none found on this PC yet".to_string()
                    } else {
                        let names: Vec<&str> = detected.iter().map(|d| d.name).collect();
                        format!(
                            "Detected ({}): {} | Saved this session: {} files ({:.1} MB)",
                            detected.len(),
                            names.join(", "),
                            reused_cnt,
                            saved_bytes as f64 / (1024.0 * 1024.0)
                        )
                    };
                    ui.label(
                        RichText::new(cache_txt)
                            .size(11.0)
                            .color(Color32::from_rgb(134, 239, 172)),
                    );
                    ui.add_space(4.0);
                    ui.label("Microsoft Azure Client ID (for MSA Login):");
                    if ui.text_edit_singleline(&mut self.config.msa_client_id).changed() {
                        changed = true;
                    }
                    ui.label("CurseForge API Key (optional, for auto-downloading CF modpack files):");
                    if ui.add(egui::TextEdit::singleline(&mut self.config.curseforge_api_key).password(true)).changed() {
                        changed = true;
                    }
                    ui.label("Banker SMP Node Manifest URL:");
                    ui.horizontal(|ui| {
                        if ui.add(egui::TextEdit::singleline(&mut self.config.node_url).desired_width(370.0)).changed() {
                            changed = true;
                        }
                        if ui.button("Sync").clicked() {
                            self.refresh_node_manifest();
                        }
                    });
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("Data directory: {}", base_data_dir().display()))
                            .size(11.0)
                            .color(Color32::GRAY),
                    );
                    if changed {
                        self.save_cfg();
                    }
                });
            self.show_settings_modal &= open;
        }
    }

    fn skin_avatar_tex(&mut self, ctx: &egui::Context, acc: &MinecraftAccount) -> Option<TextureId> {
        let url = format!("https://mc-heads.net/avatar/{}/48", acc.username);
        self.textures
            .get_url(ctx, &self.client, self.rt.handle(), &self.tx, &url, 48)
    }

    fn draw_instance_icon(&mut self, ui: &mut egui::Ui, inst: &InstanceConfig, size: f32) {
        if let Some(rel) = inst.icon_key.strip_prefix("custom:") {
            let p = inst.instance_dir(&self.instances_root()).join(rel);
            let key = format!("customicon:{}", p.display());
            if let Some(tid) = self.textures.get_local(
                ui.ctx(),
                self.rt.handle(),
                &self.tx,
                &key,
                LocalImageSource::File(p),
                128,
            ) {
                ui.add(
                    egui::Image::new((tid, Vec2::splat(size)))
                        .corner_radius(CornerRadius::same(6)),
                );
                return;
            }
        }
        if let Some(url) = inst.icon_url.as_deref() {
            if let Some(tid) = self.textures.get_url(ui.ctx(), &self.client, self.rt.handle(), &self.tx, url, 128) {
                ui.add(
                    egui::Image::new((tid, Vec2::splat(size)))
                        .corner_radius(CornerRadius::same(6)),
                );
                return;
            }
        }
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
        match inst.icon_key.as_str() {
            "banker" | "grass" => paint_grass_block_icon(ui.painter(), rect),
            _ => paint_loader_badge_icon(ui.painter(), rect, inst.loader, &inst.name),
        }
    }
}

fn toolbar_tab(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let fill = if active {
        Color32::from_rgb(48, 86, 56)
    } else {
        Color32::from_rgb(38, 44, 54)
    };
    let stroke = if active {
        Stroke::new(1.0_f32, Color32::from_rgb(92, 198, 108))
    } else {
        Stroke::new(1.0_f32, Color32::from_rgb(54, 62, 76))
    };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.5).color(Color32::WHITE))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(5)),
    )
}

fn inspector_button(ui: &mut egui::Ui, label: &str) -> bool {
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(Color32::from_rgb(225, 232, 240)))
        .fill(Color32::from_rgb(35, 40, 50))
        .min_size(Vec2::new(ui.available_width(), 29.0));
    ui.add(btn).clicked()
}

fn loader_color(loader: ModLoader) -> Color32 {
    match loader {
        ModLoader::Vanilla => Color32::from_rgb(165, 215, 120),
        ModLoader::Fabric => Color32::from_rgb(218, 195, 145),
        ModLoader::Quilt => Color32::from_rgb(198, 138, 240),
        ModLoader::NeoForge => Color32::from_rgb(235, 152, 92),
        ModLoader::Forge => Color32::from_rgb(120, 165, 235),
    }
}

fn paint_grass_block_icon(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_filled(rect, CornerRadius::same(6), Color32::from_rgb(112, 74, 46));
    let top = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(rect.max.x, rect.min.y + rect.height() * 0.38),
    );
    painter.rect_filled(top, CornerRadius::same(5), Color32::from_rgb(76, 178, 72));
    painter.rect_stroke(rect, CornerRadius::same(6), Stroke::new(1.2_f32, Color32::from_rgb(36, 52, 34)), egui::StrokeKind::Inside);
}

fn paint_loader_badge_icon(painter: &egui::Painter, rect: egui::Rect, loader: ModLoader, name: &str) {
    let col = loader_color(loader);
    painter.rect_filled(rect, CornerRadius::same(8), Color32::from_rgb(36, 42, 54));
    painter.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.5_f32, col), egui::StrokeKind::Inside);
    let initials: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let txt = if initials.is_empty() { "MC".to_string() } else { initials };
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        txt,
        FontId::proportional((rect.height() * 0.36).max(12.0)),
        col,
    );
}

fn paint_mod_placeholder_icon(painter: &egui::Painter, rect: egui::Rect, title: &str) {
    painter.rect_filled(rect, CornerRadius::same(6), Color32::from_rgb(40, 48, 60));
    let ch = title.chars().next().unwrap_or('M').to_ascii_uppercase();
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        ch.to_string(),
        FontId::proportional((rect.height() * 0.45).max(12.0)),
        Color32::from_rgb(150, 210, 165),
    );
}

fn apply_prism_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(24, 28, 35);
    visuals.panel_fill = Color32::from_rgb(20, 23, 29);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(36, 42, 52);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(48, 56, 70);
    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 128, 72);
    visuals.selection.bg_fill = Color32::from_rgb(48, 128, 72);
    ctx.set_visuals(visuals);
}

fn load_config(data_dir: &PathBuf) -> LauncherConfig {
    let p = data_dir.join("config.json");
    std::fs::read_to_string(&p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(data_dir: &PathBuf, cfg: &LauncherConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let s = serde_json::to_string_pretty(cfg)?;
    std::fs::write(data_dir.join("config.json"), s)
}

fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{}s", secs)
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    }
}

fn format_downloads(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

fn format_bytes(b: u64) -> String {
    if b >= 1_048_576 {
        format!("{:.1} MB", b as f64 / 1_048_576.0)
    } else if b >= 1024 {
        format!("{:.0} KB", b as f64 / 1024.0)
    } else {
        format!("{} B", b)
    }
}
