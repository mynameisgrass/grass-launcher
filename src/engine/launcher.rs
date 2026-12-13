use crate::engine::{accounts, importers, java, loaders, modrinth, mojang, servers_dat, unsup};
use crate::models::{
    base_data_dir, AccountKind, InstanceConfig, InstalledAsset, InstalledMod, LauncherConfig,
    MinecraftAccount, ModLoader, NodeManifest, ScreenshotEntry, UiEvent, WorldEntry,
    DEFAULT_AERO_UNSUP_URL,
};
use reqwest::Client;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use zip::ZipArchive;

#[derive(Deserialize)]
struct FabricModJson {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<serde_json::Value>,
}

fn default_aero_flavors() -> HashMap<String, String> {
    HashMap::from([
        ("fancymenu".to_string(), "fancymenu_on".to_string()),
        ("figura".to_string(), "figura_on".to_string()),
        ("skinlayers3d".to_string(), "skinlayers3d_on".to_string()),
        ("not_enough_animations".to_string(), "nea_on".to_string()),
        ("essential".to_string(), "essential_off".to_string()),
    ])
}

pub fn ensure_default_smp_instance(instances_root: &Path, manifest: &NodeManifest) -> Vec<InstanceConfig> {
    let existing = importers::load_all_instances(instances_root);
    let seed_marker = instances_root
        .parent()
        .unwrap_or(instances_root)
        .join(".seeded_aero_unsup_v21");

    if !seed_marker.is_file() && !existing.iter().any(|i| i.id == "grass-aero-unsup") {
        let aero = InstanceConfig {
            id: "grass-aero-unsup".to_string(),
            name: "Grass Aero SMP".to_string(),
            group: "Featured SMP".to_string(),
            mc_version: "1.21.1".to_string(),
            loader: ModLoader::NeoForge,
            loader_version: Some("21.1.268".to_string()),
            icon_key: "neoforge".to_string(),
            icon_url: None,
            java_override: None,
            ram_mb_override: Some(4096),
            jvm_args_override: None,
            play_time_secs: 0,
            last_played_at: None,
            modrinth_project_id: None,
            notes: "Creative NeoForge 1.21.1 • Create Aeronautics + Gyroscopes + Big Cannons + Radars + Satellites (unsup auto-sync)".to_string(),
            is_managed_smp: true,
            unsup_url: Some(DEFAULT_AERO_UNSUP_URL.to_string()),
            unsup_flavors: default_aero_flavors(),
        };
        if importers::save_instance_config(instances_root, &aero).is_ok() {
            let mc_dir = aero.minecraft_dir(instances_root);
            let _ = servers_dat::ensure_servers_dat(&mc_dir, &manifest.servers);
            let _ = std::fs::write(&seed_marker, "seeded");
        }
    }

    if !existing.is_empty() {
        return importers::load_all_instances(instances_root);
    }

    let inst = InstanceConfig {
        id: "banker-smp".to_string(),
        name: "Banker SMP".to_string(),
        group: "Featured SMP".to_string(),
        mc_version: manifest.recommended_version.clone(),
        loader: ModLoader::Fabric,
        loader_version: None,
        icon_key: "banker".to_string(),
        icon_url: None,
        java_override: None,
        ram_mb_override: None,
        jvm_args_override: None,
        play_time_secs: 0,
        last_played_at: None,
        modrinth_project_id: None,
        notes: manifest.motd.clone(),
        is_managed_smp: true,
        unsup_url: None,
        unsup_flavors: HashMap::new(),
    };

    if importers::save_instance_config(instances_root, &inst).is_ok() {
        let mc_dir = inst.minecraft_dir(instances_root);
        let _ = servers_dat::ensure_servers_dat(&mc_dir, &manifest.servers);
    }
    importers::load_all_instances(instances_root)
}

pub fn create_new_instance(
    instances_root: &Path,
    name: &str,
    mc_version: &str,
    loader: ModLoader,
    group: &str,
    notes: &str,
) -> Result<InstanceConfig, String> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err("Instance name cannot be empty.".to_string());
    }
    let id = importers::unique_instance_id(instances_root, clean_name);
    let inst = InstanceConfig {
        id,
        name: clean_name.to_string(),
        group: if group.trim().is_empty() {
            "Ungrouped".to_string()
        } else {
            group.trim().to_string()
        },
        mc_version: mc_version.trim().to_string(),
        loader,
        loader_version: None,
        icon_key: loader.display_name().to_lowercase(),
        icon_url: None,
        java_override: None,
        ram_mb_override: None,
        jvm_args_override: None,
        play_time_secs: 0,
        last_played_at: None,
        modrinth_project_id: None,
        notes: notes.to_string(),
        is_managed_smp: false,
        unsup_url: None,
        unsup_flavors: HashMap::new(),
    };
    importers::save_instance_config(instances_root, &inst)?;
    Ok(inst)
}

pub fn delete_instance(instances_root: &Path, id: &str) -> Result<(), String> {
    let dir = instances_root.join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("Failed removing instance: {}", e))?;
    }
    Ok(())
}

pub fn duplicate_instance(instances_root: &Path, src: &InstanceConfig) -> Result<InstanceConfig, String> {
    let new_name = format!("{} (Copy)", src.name);
    let new_id = importers::unique_instance_id(instances_root, &new_name);
    let mut cloned = src.clone();
    cloned.id = new_id;
    cloned.name = new_name;
    cloned.is_managed_smp = false;
    cloned.play_time_secs = 0;
    cloned.last_played_at = None;

    importers::save_instance_config(instances_root, &cloned)?;
    let src_mc = src.minecraft_dir(instances_root);
    let dst_mc = cloned.minecraft_dir(instances_root);
    if src_mc.is_dir() {
        copy_dir_recursive(&src_mc, &dst_mc)?;
    }
    Ok(cloned)
}

pub fn set_instance_icon(
    instances_root: &Path,
    inst: &mut InstanceConfig,
    icon_src: &Path,
) -> Result<(), String> {
    let dest = inst.instance_dir(instances_root).join("custom_icon.png");
    std::fs::copy(icon_src, &dest).map_err(|e| format!("Failed copying icon: {}", e))?;
    inst.icon_key = "custom:custom_icon.png".to_string();
    importers::save_instance_config(instances_root, inst)?;
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in std::fs::read_dir(src).map_err(|e| e.to_string())?.flatten() {
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir_recursive(&p, &target)?;
        } else if p.is_file() {
            std::fs::copy(&p, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn toggle_disabled_file(path: &Path) -> Result<PathBuf, String> {
    let s = path.to_string_lossy().to_string();
    let new_path = if let Some(stripped) = s.strip_suffix(".disabled") {
        PathBuf::from(stripped)
    } else {
        PathBuf::from(format!("{}.disabled", s))
    };
    std::fs::rename(path, &new_path).map_err(|e| format!("Rename failed: {}", e))?;
    Ok(new_path)
}

pub fn scan_instance_contents(
    instance: &InstanceConfig,
    instances_root: &Path,
) -> (
    Vec<InstalledMod>,
    Vec<InstalledAsset>,
    Vec<InstalledAsset>,
    Vec<ScreenshotEntry>,
    Vec<WorldEntry>,
) {
    let mc_dir = instance.minecraft_dir(instances_root);
    let mods = scan_mods_dir(&mc_dir.join("mods"));
    let resourcepacks = scan_assets_dir(&mc_dir.join("resourcepacks"));
    let shaders = scan_assets_dir(&mc_dir.join("shaderpacks"));
    let screenshots = scan_screenshots_dir(&mc_dir.join("screenshots"));
    let worlds = scan_worlds_dir(&mc_dir.join("saves"));
    (mods, resourcepacks, shaders, screenshots, worlds)
}

fn scan_mods_dir(dir: &Path) -> Vec<InstalledMod> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        let enabled = fname.ends_with(".jar");
        let disabled = fname.ends_with(".jar.disabled");
        if !enabled && !disabled {
            continue;
        }
        let size_bytes = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let (mod_name, version, description, icon_bytes) = read_jar_metadata(&p, &fname);
        out.push(InstalledMod {
            file_name: fname,
            path: p,
            enabled,
            size_bytes,
            mod_name,
            version,
            description,
            icon_bytes,
        });
    }
    out.sort_by(|a, b| a.mod_name.to_lowercase().cmp(&b.mod_name.to_lowercase()));
    out
}

fn read_jar_metadata(
    path: &Path,
    fallback_name: &str,
) -> (String, String, String, Option<Vec<u8>>) {
    let fallback_clean = fallback_name
        .trim_end_matches(".disabled")
        .trim_end_matches(".jar")
        .to_string();

    let Ok(file) = std::fs::File::open(path) else {
        return (fallback_clean, String::new(), String::new(), None);
    };
    let Ok(mut zip) = ZipArchive::new(file) else {
        return (fallback_clean, String::new(), String::new(), None);
    };

    // 1. Try fabric.mod.json
    let fmj_text = zip.by_name("fabric.mod.json").ok().and_then(|mut f| {
        let mut s = String::new();
        f.read_to_string(&mut s).ok().map(|_| s)
    });
    if let Some(raw) = fmj_text {
        if let Ok(meta) = serde_json::from_str::<FabricModJson>(&raw) {
            let icon_rel = meta.icon.and_then(|v| match v {
                serde_json::Value::String(s) => Some(s),
                serde_json::Value::Object(map) => map
                    .values()
                    .next()
                    .and_then(|val| val.as_str().map(String::from)),
                _ => None,
            });
            let icon_bytes = icon_rel.and_then(|rel| read_zip_bytes(&mut zip, rel.trim_start_matches('/')));
            return (
                meta.name.filter(|s| !s.is_empty()).unwrap_or(fallback_clean),
                meta.version.unwrap_or_default(),
                meta.description.unwrap_or_default(),
                icon_bytes,
            );
        }
    }

    // 2. Try META-INF/neoforge.mods.toml or META-INF/mods.toml
    for toml_path in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        let toml_text = zip.by_name(toml_path).ok().and_then(|mut f| {
            let mut s = String::new();
            f.read_to_string(&mut s).ok().map(|_| s)
        });
        if let Some(raw) = toml_text {
            let mut name = None;
            let mut ver = None;
            let mut logo = None;
            for line in raw.lines() {
                let t = line.trim();
                if let Some((k, v)) = t.split_once('=') {
                    let key = k.trim();
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_string();
                    match key {
                        "displayName" if name.is_none() => name = Some(val),
                        "version" if ver.is_none() => ver = Some(val),
                        "logoFile" if logo.is_none() => logo = Some(val),
                        _ => {}
                    }
                }
            }
            let icon_bytes = logo.and_then(|rel| read_zip_bytes(&mut zip, rel.trim_start_matches('/')));
            return (
                name.unwrap_or(fallback_clean),
                ver.unwrap_or_default(),
                String::new(),
                icon_bytes,
            );
        }
    }

    (fallback_clean, String::new(), String::new(), None)
}

fn read_zip_bytes(zip: &mut ZipArchive<std::fs::File>, inner_path: &str) -> Option<Vec<u8>> {
    let mut f = zip.by_name(inner_path).ok()?;
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_ok() && !buf.is_empty() && buf.len() <= 2 * 1024 * 1024 {
        Some(buf)
    } else {
        None
    }
}

fn scan_assets_dir(dir: &Path) -> Vec<InstalledAsset> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with('.') {
            continue;
        }
        let enabled = !fname.ends_with(".disabled");
        let size_bytes = if p.is_file() {
            entry.metadata().map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        out.push(InstalledAsset {
            file_name: fname,
            path: p,
            enabled,
            size_bytes,
        });
    }
    out.sort_by(|a, b| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()));
    out
}

fn scan_screenshots_dir(dir: &Path) -> Vec<ScreenshotEntry> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = entry.file_name().to_string_lossy().to_string();
        let lower = fname.to_lowercase();
        if !lower.ends_with(".png") && !lower.ends_with(".jpg") && !lower.ends_with(".jpeg") {
            continue;
        }
        let meta = entry.metadata().ok();
        let modified_secs = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let size_bytes = meta.map(|m| m.len()).unwrap_or(0);
        out.push(ScreenshotEntry {
            file_name: fname,
            path: p,
            modified_secs,
            size_bytes,
        });
    }
    out.sort_by(|a, b| b.modified_secs.cmp(&a.modified_secs));
    out
}

fn scan_worlds_dir(dir: &Path) -> Vec<WorldEntry> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let folder_name = entry.file_name().to_string_lossy().to_string();
        let size_bytes = dir_size_shallow(&p);
        out.push(WorldEntry {
            folder_name,
            path: p,
            size_bytes,
        });
    }
    out.sort_by(|a, b| a.folder_name.to_lowercase().cmp(&b.folder_name.to_lowercase()));
    out
}

fn dir_size_shallow(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_file() {
                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            } else if p.is_dir() {
                total += dir_size_shallow(&p);
            }
        }
    }
    total
}

pub async fn launch_instance(
    client: Client,
    cfg: LauncherConfig,
    instance: InstanceConfig,
    account: MinecraftAccount,
    manifest: NodeManifest,
    mut kill_rx: oneshot::Receiver<()>,
    tx: UnboundedSender<UiEvent>,
) -> Result<u64, String> {
    let active_account = match account.kind {
        AccountKind::Offline => account,
        AccountKind::Microsoft => {
            accounts::refresh_microsoft_account_if_needed(&client, &account, &cfg.msa_client_id, &tx)
                .await?
        }
    };

    let root = base_data_dir();
    let mc_shared_dir = root.join("minecraft");
    let runtimes_dir = root.join("runtimes");
    let instances_root = root.join("instances");
    let inst_mc_dir = instance.minecraft_dir(&instances_root);

    tokio::fs::create_dir_all(&mc_shared_dir).await.map_err(|e| e.to_string())?;
    tokio::fs::create_dir_all(&inst_mc_dir).await.map_err(|e| e.to_string())?;

    // 1. Resolve Java Runtime
    let java_bin = if let Some(ov) = instance.java_override.as_deref().filter(|s| !s.trim().is_empty()) {
        PathBuf::from(ov.trim())
    } else if !cfg.java_path_override.trim().is_empty() {
        PathBuf::from(cfg.java_path_override.trim())
    } else {
        let major = java::required_java_major(&instance.mc_version);
        java::ensure_java(&client, &runtimes_dir, major, &tx).await?
    };

    // 2. Mojang Minecraft + Libraries + Assets (shared under base_data_dir()/minecraft)
    let mc_install = mojang::install_minecraft(&client, &mc_shared_dir, &instance.mc_version, &tx).await?;

    // 3. Mod Loader (Vanilla / Fabric / Quilt / NeoForge / Forge)
    let loader_res = loaders::install_loader(
        &client,
        &mc_shared_dir,
        &instance.mc_version,
        instance.loader,
        instance.loader_version.as_deref(),
        &java_bin,
        &tx,
    )
    .await?;

    let main_class = loader_res
        .main_class
        .unwrap_or_else(|| mc_install.version_detail.main_class.clone());
    let classpath_jars = build_classpath(
        &main_class,
        loader_res.extra_jars,
        mc_install.library_jars,
        &mc_install.client_jar,
    );

    // 4. unsup auto-sync OR managed vanilla optimization mods
    if let Some(unsup_url) = instance
        .unsup_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        unsup::sync_instance(&client, &inst_mc_dir, unsup_url, &instance.unsup_flavors, &tx).await?;
        let _ = servers_dat::ensure_servers_dat(&inst_mc_dir, &manifest.servers);
    } else if instance.is_managed_smp {
        let _ = servers_dat::ensure_servers_dat(&inst_mc_dir, &manifest.servers);
        let mods_dir = inst_mc_dir.join("mods");
        let has_any_mod = std::fs::read_dir(&mods_dir)
            .map(|mut rd| rd.next().is_some())
            .unwrap_or(false);
        if !has_any_mod && instance.loader != ModLoader::Vanilla {
            let mut mod_slugs: Vec<String> = manifest
                .optimization_mods
                .iter()
                .filter(|m| m.required || m.default || cfg.selected_mods.contains(&m.slug))
                .map(|m| m.slug.clone())
                .collect();
            if mod_slugs.is_empty() {
                mod_slugs = cfg.selected_mods.clone();
            }
            if !mod_slugs.is_empty() {
                modrinth::install_modrinth_mods(
                    &client,
                    &mods_dir,
                    &instance.mc_version,
                    instance.loader,
                    &mod_slugs,
                    &tx,
                )
                .await?;
            }
        }
    }

    // 5. Launch Java Minecraft process
    let _ = tx.send(UiEvent::Progress {
        stage: format!("Launching '{}' ({}) as {}...", instance.name, instance.mc_version, active_account.username),
        fraction: 1.0,
        detail: main_class.clone(),
    });

    let sep = if cfg!(windows) { ";" } else { ":" };
    let cp = classpath_jars
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    let ram_mb = instance.ram_mb_override.unwrap_or(cfg.ram_mb).max(1024);
    let jvm_extra = instance
        .jvm_args_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&cfg.jvm_args);

    let mut cmd = Command::new(&java_bin);
    cmd.current_dir(&inst_mc_dir);
    cmd.arg("-Xms512M");
    cmd.arg(format!("-Xmx{}M", ram_mb));
    for arg in jvm_extra.split_whitespace() {
        cmd.arg(arg);
    }
    for arg in &loader_res.extra_jvm_args {
        cmd.arg(arg);
    }
    cmd.arg(format!("-Djava.library.path={}", mc_install.natives_dir.display()));
    cmd.arg("-Dminecraft.launcher.brand=GrassLauncher");
    cmd.arg("-Dminecraft.launcher.version=2.1.1");
    cmd.arg("-cp").arg(cp);
    cmd.arg(&main_class);
    cmd.arg("--username").arg(&active_account.username);
    cmd.arg("--version").arg(&instance.mc_version);
    cmd.arg("--gameDir").arg(&inst_mc_dir);
    cmd.arg("--assetsDir").arg(&mc_install.assets_dir);
    cmd.arg("--assetIndex").arg(&mc_install.version_detail.asset_index.id);
    cmd.arg("--uuid").arg(&active_account.uuid);
    cmd.arg("--accessToken")
        .arg(active_account.mc_access_token.as_deref().unwrap_or("0"));
    cmd.arg("--userType").arg(match active_account.kind {
        AccountKind::Microsoft => "msa",
        AccountKind::Offline => "legacy",
    });
    cmd.arg("--versionType").arg("Grass Launcher 2.1.1");
    for arg in &loader_res.extra_game_args {
        cmd.arg(arg);
    }

    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("Failed spawning Java: {}", e))?;
    let pid = child.id().unwrap_or(0);
    let started_at = Instant::now();

    let _ = tx.send(UiEvent::GameStarted {
        instance_id: instance.id.clone(),
        pid,
    });
    let _ = tx.send(UiEvent::Log(format!(
        "[Launch] '{}' started (PID {}, {}) as '{}' ({})",
        instance.name,
        pid,
        instance.loader.display_name(),
        active_account.username,
        match active_account.kind {
            AccountKind::Microsoft => "Microsoft",
            AccountKind::Offline => "Offline",
        }
    )));

    if let Some(stdout) = child.stdout.take() {
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx_out.send(UiEvent::Log(line));
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        let tx_err = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx_err.send(UiEvent::Log(format!("[ERR] {}", line)));
            }
        });
    }

    tokio::select! {
        status_res = child.wait() => {
            if let Ok(status) = status_res {
                let _ = tx.send(UiEvent::Log(format!("[Exit] Instance '{}' exited with {:?}", instance.name, status.code())));
            }
        }
        _ = &mut kill_rx => {
            let _ = child.kill().await;
            let _ = tx.send(UiEvent::Log(format!("[Kill] Terminated '{}'", instance.name)));
        }
    }

    let elapsed = started_at.elapsed().as_secs();
    let mut updated = instance.clone();
    if updated.loader_version.is_none() {
        updated.loader_version = loader_res.loader_version;
    }
    updated.play_time_secs = updated.play_time_secs.saturating_add(elapsed);
    updated.last_played_at = SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs());
    let _ = importers::save_instance_config(&instances_root, &updated);

    Ok(elapsed)
}

/// Builds the JVM classpath while preventing raw Mojang `client_jar` (`_1._21._1`)
/// from colliding with BootstrapLauncher/NeoForge/Forge JPMS patched modules.
pub fn build_classpath(
    main_class: &str,
    extra_jars: Vec<PathBuf>,
    library_jars: Vec<PathBuf>,
    client_jar: &Path,
) -> Vec<PathBuf> {
    let mut classpath_jars: Vec<PathBuf> = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut seen_artifacts: HashSet<String> = HashSet::new();

    let artifact_key = |p: &Path| -> Option<String> {
        let components: Vec<String> = p
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        let libs_pos = components.iter().position(|c| c == "libraries")?;
        if components.len() >= libs_pos + 4 {
            let group_and_artifact = components[libs_pos + 1..components.len() - 2].join("/");
            return Some(group_and_artifact);
        }
        None
    };

    for j in extra_jars {
        if let Some(name) = j.file_name().map(|s| s.to_string_lossy().to_string()) {
            seen_names.insert(name);
        }
        if let Some(ak) = artifact_key(&j) {
            seen_artifacts.insert(ak);
        }
        classpath_jars.push(j);
    }

    for j in library_jars {
        let name = j
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let dup_artifact = artifact_key(&j)
            .map(|ak| seen_artifacts.contains(&ak))
            .unwrap_or(false);
        if !seen_names.contains(&name) && !dup_artifact {
            seen_names.insert(name);
            classpath_jars.push(j);
        }
    }

    let uses_bootstraplauncher = main_class.contains("bootstraplauncher");
    if !uses_bootstraplauncher {
        classpath_jars.push(client_jar.to_path_buf());
    }

    classpath_jars
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::accounts::offline_uuid_hex;

    #[test]
    fn offline_uuid_matches_mojang_v3() {
        let uuid = offline_uuid_hex("Notch");
        assert_eq!(uuid.len(), 32);
        assert_eq!(&uuid[12..13], "3");
    }

    #[test]
    fn java_version_routing() {
        assert_eq!(java::required_java_major("1.21.4"), 21);
        assert_eq!(java::required_java_major("26.2"), 25);
        assert_eq!(java::required_java_major("1.20.1"), 17);
    }

    #[test]
    fn maven_coord_resolves() {
        assert_eq!(
            mojang::maven_coord_to_rel_path("net.fabricmc:fabric-loader:0.16.10").as_deref(),
            Some("net/fabricmc/fabric-loader/0.16.10/fabric-loader-0.16.10.jar")
        );
    }

    #[test]
    fn writes_servers_dat_nbt() {
        let tmp = std::env::temp_dir().join("grass_launcher_test_nbt");
        let _ = std::fs::remove_dir_all(&tmp);
        let servers = vec![crate::models::ServerEntry {
            name: "Banker SMP".into(),
            ip: "cheerleader-griffin.tun.ply.gg".into(),
            bedrock: "cheerleader-swoop.tun.ply.gg:5930".into(),
        }];
        servers_dat::ensure_servers_dat(&tmp, &servers).unwrap();
        let bytes = std::fs::read(tmp.join("servers.dat")).unwrap();
        assert_eq!(bytes[0], 10);
        assert!(bytes
            .windows(b"cheerleader-griffin.tun.ply.gg".len())
            .any(|w| w == b"cheerleader-griffin.tun.ply.gg"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn create_and_load_instance_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("grass_inst_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let inst = create_new_instance(&tmp, "Create Sky", "1.21.1", ModLoader::NeoForge, "Tech", "Test").unwrap();
        let all = importers::load_all_instances(&tmp);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].id, inst.id);
        assert_eq!(all[0].loader, ModLoader::NeoForge);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn duplicate_instance_clones_config_and_files() {
        let tmp = std::env::temp_dir().join(format!("grass_dup_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let inst = create_new_instance(&tmp, "Original", "1.21.4", ModLoader::Fabric, "Custom", "Hi").unwrap();
        let mods_dir = inst.minecraft_dir(&tmp).join("mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        std::fs::write(mods_dir.join("dummy.jar"), b"abc").unwrap();

        let copy = duplicate_instance(&tmp, &inst).unwrap();
        assert_eq!(copy.name, "Original (Copy)");
        assert!(copy.minecraft_dir(&tmp).join("mods/dummy.jar").is_file());
        let all = importers::load_all_instances(&tmp);
        assert_eq!(all.len(), 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn bootstraplauncher_classpath_excludes_raw_client_jar() {
        let client_jar = PathBuf::from("/mc/versions/1.21.1/1.21.1.jar");
        let extra = vec![PathBuf::from(
            "/mc/libraries/org/ow2/asm/asm/9.10.1/asm-9.10.1.jar",
        )];
        let vanilla_libs = vec![
            PathBuf::from("/mc/libraries/org/ow2/asm/asm/9.6/asm-9.6.jar"),
            PathBuf::from("/mc/libraries/com/google/guava/guava/32.1.2-jre/guava-32.1.2-jre.jar"),
        ];

        let nf_cp = build_classpath(
            "cpw.mods.bootstraplauncher.BootstrapLauncher",
            extra.clone(),
            vanilla_libs.clone(),
            &client_jar,
        );
        assert!(!nf_cp.contains(&client_jar));
        assert!(!nf_cp.iter().any(|p| p.ends_with("asm-9.6.jar")));
        assert!(nf_cp.iter().any(|p| p.ends_with("asm-9.10.1.jar")));
        assert!(nf_cp.iter().any(|p| p.ends_with("guava-32.1.2-jre.jar")));

        let fabric_cp = build_classpath(
            "net.fabricmc.loader.impl.launch.knot.KnotClient",
            extra,
            vanilla_libs,
            &client_jar,
        );
        assert!(fabric_cp.contains(&client_jar));
    }
}
