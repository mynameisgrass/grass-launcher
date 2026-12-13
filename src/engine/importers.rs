use crate::engine::mojang::download_verified;
use crate::models::{slugify_id, InstanceConfig, ModLoader, UiEvent};
use futures::stream::{self, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha1::{Digest as Sha1Digest, Sha1};
use sha2::Sha512;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MrpackIndex {
    #[serde(default = "default_fmt_ver")]
    pub format_version: u32,
    #[serde(default = "default_game")]
    pub game: String,
    #[serde(default)]
    pub version_id: String,
    pub name: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub files: Vec<MrpackFile>,
    #[serde(default)]
    pub dependencies: HashMap<String, String>,
}

fn default_fmt_ver() -> u32 {
    1
}

fn default_game() -> String {
    "minecraft".to_string()
}

#[derive(Debug, Deserialize, Serialize)]
pub struct MrpackFile {
    pub path: String,
    #[serde(default)]
    pub hashes: HashMap<String, String>,
    #[serde(default)]
    pub env: Option<MrpackEnv>,
    #[serde(default)]
    pub downloads: Vec<String>,
    #[serde(default)]
    pub file_size: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct MrpackEnv {
    #[serde(default)]
    pub client: String,
    #[serde(default)]
    pub server: String,
}

#[derive(Debug, Deserialize)]
pub struct PrismMmcPack {
    #[serde(default)]
    pub components: Vec<PrismComponent>,
}

#[derive(Debug, Deserialize)]
pub struct PrismComponent {
    pub uid: String,
    #[serde(default)]
    pub version: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurseForgeManifest {
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    pub minecraft: CurseForgeMinecraft,
    #[serde(default)]
    pub files: Vec<CurseForgeFileRef>,
    #[serde(default = "default_cf_overrides")]
    pub overrides: String,
}

fn default_cf_overrides() -> String {
    "overrides".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurseForgeMinecraft {
    pub version: String,
    #[serde(default)]
    pub mod_loaders: Vec<CurseForgeLoader>,
}

#[derive(Debug, Deserialize)]
pub struct CurseForgeLoader {
    pub id: String,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CurseForgeFileRef {
    #[serde(rename = "projectID")]
    pub project_id: u64,
    #[serde(rename = "fileID")]
    pub file_id: u64,
    #[serde(default = "default_true")]
    #[allow(dead_code)]
    pub required: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct CfFileApiResp {
    data: CfFileApiData,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CfFileApiData {
    file_name: String,
    download_url: Option<String>,
}

pub fn sanitize_rel_path(raw: &str) -> Option<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let mut out = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(p) => out.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

pub fn unique_instance_id(instances_root: &Path, desired_name: &str) -> String {
    let base = slugify_id(desired_name);
    if !instances_root.join(&base).exists() {
        return base;
    }
    for n in 2..999 {
        let candidate = format!("{}-{}", base, n);
        if !instances_root.join(&candidate).exists() {
            return candidate;
        }
    }
    format!("{}-{}", base, std::process::id())
}

pub fn parse_loader_from_dependencies(deps: &HashMap<String, String>) -> (String, ModLoader, Option<String>) {
    let mc = deps
        .get("minecraft")
        .cloned()
        .unwrap_or_else(|| "1.21.4".to_string());
    if let Some(v) = deps.get("fabric-loader") {
        return (mc, ModLoader::Fabric, Some(v.clone()));
    }
    if let Some(v) = deps.get("quilt-loader") {
        return (mc, ModLoader::Quilt, Some(v.clone()));
    }
    if let Some(v) = deps.get("neoforge") {
        return (mc, ModLoader::NeoForge, Some(v.clone()));
    }
    if let Some(v) = deps.get("forge") {
        return (mc, ModLoader::Forge, Some(v.clone()));
    }
    (mc, ModLoader::Vanilla, None)
}

pub fn parse_cf_loader_id(id: &str) -> (ModLoader, Option<String>) {
    if let Some(ver) = id.strip_prefix("fabric-") {
        (ModLoader::Fabric, Some(ver.to_string()))
    } else if let Some(ver) = id.strip_prefix("quilt-") {
        (ModLoader::Quilt, Some(ver.to_string()))
    } else if let Some(ver) = id.strip_prefix("neoforge-") {
        (ModLoader::NeoForge, Some(ver.to_string()))
    } else if let Some(ver) = id.strip_prefix("forge-") {
        (ModLoader::Forge, Some(ver.to_string()))
    } else {
        (ModLoader::Vanilla, None)
    }
}

pub fn parse_prism_pack(mmc: &PrismMmcPack) -> (String, ModLoader, Option<String>) {
    let mut mc = "1.21.4".to_string();
    let mut loader = ModLoader::Vanilla;
    let mut loader_ver = None;

    for comp in &mmc.components {
        match comp.uid.as_str() {
            "net.minecraft" => mc = comp.version.clone(),
            "net.fabricmc.fabric-loader" => {
                loader = ModLoader::Fabric;
                loader_ver = Some(comp.version.clone());
            }
            "org.quiltmc.quilt-loader" => {
                loader = ModLoader::Quilt;
                loader_ver = Some(comp.version.clone());
            }
            "net.neoforged" => {
                loader = ModLoader::NeoForge;
                loader_ver = Some(comp.version.clone());
            }
            "net.minecraftforge" => {
                loader = ModLoader::Forge;
                loader_ver = Some(comp.version.clone());
            }
            _ => {}
        }
    }
    (mc, loader, loader_ver)
}

pub fn parse_instance_cfg(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

pub fn save_instance_config(instances_root: &Path, cfg: &InstanceConfig) -> Result<(), String> {
    let inst_dir = cfg.instance_dir(instances_root);
    std::fs::create_dir_all(cfg.minecraft_dir(instances_root)).map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    std::fs::write(inst_dir.join("instance.json"), json).map_err(|e| e.to_string())
}

pub fn load_all_instances(instances_root: &Path) -> Vec<InstanceConfig> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(instances_root) else {
        return out;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let cfg_path = p.join("instance.json");
        if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
            if let Ok(cfg) = serde_json::from_str::<InstanceConfig>(&raw) {
                out.push(cfg);
            }
        }
    }
    out.sort_by(|a, b| {
        b.is_managed_smp
            .cmp(&a.is_managed_smp)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

pub async fn import_pack_from_file(
    client: &Client,
    archive_path: &Path,
    instances_root: &Path,
    cf_api_key: &str,
    icon_url_override: Option<String>,
    modrinth_project_id: Option<String>,
    tx: &UnboundedSender<UiEvent>,
) -> Result<InstanceConfig, String> {
    let archive_bytes = tokio::fs::read(archive_path)
        .await
        .map_err(|e| format!("Failed reading pack {}: {}", archive_path.display(), e))?;

    let format = detect_pack_format(&archive_bytes)?;
    match format {
        PackKind::Mrpack => {
            import_mrpack_bytes(
                client,
                &archive_bytes,
                instances_root,
                icon_url_override,
                modrinth_project_id,
                tx,
            )
            .await
        }
        PackKind::Prism => {
            let fallback_name = archive_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Imported Pack")
                .to_string();
            import_prism_bytes(&archive_bytes, instances_root, &fallback_name, tx)
        }
        PackKind::CurseForge => {
            import_curseforge_bytes(client, &archive_bytes, instances_root, cf_api_key, tx).await
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackKind {
    Mrpack,
    Prism,
    CurseForge,
}

pub fn detect_pack_format(bytes: &[u8]) -> Result<PackKind, String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut zip = ZipArchive::new(cursor).map_err(|e| format!("Invalid zip/mrpack archive: {}", e))?;
    let mut has_mmc = false;
    let mut has_instance_cfg = false;

    for i in 0..zip.len() {
        let file = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = file.name().trim_start_matches("./");
        if name == "modrinth.index.json" {
            return Ok(PackKind::Mrpack);
        }
        if name == "manifest.json" {
            return Ok(PackKind::CurseForge);
        }
        if name == "mmc-pack.json" || name.ends_with("/mmc-pack.json") {
            has_mmc = true;
        }
        if name == "instance.cfg" || name.ends_with("/instance.cfg") {
            has_instance_cfg = true;
        }
    }

    if has_mmc || has_instance_cfg {
        Ok(PackKind::Prism)
    } else {
        Err("Unrecognized archive: expected modrinth.index.json (.mrpack), manifest.json (CurseForge), or mmc-pack.json/instance.cfg (Prism/MultiMC).".to_string())
    }
}

async fn import_mrpack_bytes(
    client: &Client,
    bytes: &[u8],
    instances_root: &Path,
    icon_url: Option<String>,
    modrinth_project_id: Option<String>,
    tx: &UnboundedSender<UiEvent>,
) -> Result<InstanceConfig, String> {
    let (index, override_entries) = {
        let cursor = std::io::Cursor::new(bytes);
        let mut zip = ZipArchive::new(cursor).map_err(|e| format!("Bad .mrpack: {}", e))?;
        let mut idx_str = String::new();
        zip.by_name("modrinth.index.json")
            .map_err(|_| "Missing modrinth.index.json in .mrpack".to_string())?
            .read_to_string(&mut idx_str)
            .map_err(|e| format!("Failed reading modrinth.index.json: {}", e))?;
        let index: MrpackIndex =
            serde_json::from_str(&idx_str).map_err(|e| format!("Bad modrinth.index.json: {}", e))?;

        let mut extracted: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
            if f.is_dir() {
                continue;
            }
            let name = f.name().to_string();
            let rel_opt = name
                .strip_prefix("overrides/")
                .or_else(|| name.strip_prefix("client-overrides/"))
                .and_then(sanitize_rel_path);
            if let Some(rel) = rel_opt {
                let mut buf = Vec::new();
                f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                extracted.push((rel, buf));
            }
        }
        (index, extracted)
    };

    let (mc_version, loader, loader_version) = parse_loader_from_dependencies(&index.dependencies);
    let id = unique_instance_id(instances_root, &index.name);
    let cfg = InstanceConfig {
        id: id.clone(),
        name: index.name.clone(),
        group: "Modpacks".to_string(),
        mc_version,
        loader,
        loader_version,
        icon_key: loader.display_name().to_lowercase(),
        icon_url,
        java_override: None,
        ram_mb_override: None,
        jvm_args_override: None,
        play_time_secs: 0,
        last_played_at: None,
        modrinth_project_id,
        notes: index.summary.unwrap_or_default(),
        is_managed_smp: false,
        unsup_url: None,
        unsup_flavors: HashMap::new(),
    };

    let mc_dir = cfg.minecraft_dir(instances_root);
    save_instance_config(instances_root, &cfg)?;

    let client_files: Vec<MrpackFile> = index
        .files
        .into_iter()
        .filter(|f| f.env.as_ref().map(|e| e.client != "unsupported").unwrap_or(true))
        .collect();

    let total = client_files.len().max(1);
    let done_cnt = Arc::new(AtomicUsize::new(0));
    let pack_name = cfg.name.clone();

    let dl_results: Vec<Result<(), String>> = stream::iter(client_files)
        .map(|file| {
            let client = client.clone();
            let mc_dir = mc_dir.clone();
            let done_cnt = done_cnt.clone();
            let tx = tx.clone();
            let pack_name = pack_name.clone();
            async move {
                let Some(rel) = sanitize_rel_path(&file.path) else {
                    return Ok(());
                };
                let dest = mc_dir.join(&rel);
                let sha1 = file.hashes.get("sha1").map(|s| s.as_str());
                let sha512 = file.hashes.get("sha512").map(|s| s.as_str());

                let mut downloaded = false;
                let mut last_err = String::new();
                for url in &file.downloads {
                    match download_verified_with_sha512(&client, url, &dest, sha1, sha512).await {
                        Ok(()) => {
                            downloaded = true;
                            break;
                        }
                        Err(e) => last_err = e,
                    }
                }
                if !downloaded && !file.downloads.is_empty() {
                    return Err(format!("Failed downloading {}: {}", file.path, last_err));
                }
                let c = done_cnt.fetch_add(1, Ordering::Relaxed) + 1;
                let _ = tx.send(UiEvent::Progress {
                    stage: format!("Importing {}...", pack_name),
                    fraction: c as f32 / total as f32,
                    detail: format!("File {}/{}: {}", c, total, rel.display()),
                });
                Ok(())
            }
        })
        .buffer_unordered(8)
        .collect()
        .await;

    for r in dl_results {
        r?;
    }

    for (rel, data) in override_entries {
        let dest = mc_dir.join(rel);
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&dest, data);
    }

    let _ = tx.send(UiEvent::Log(format!(
        "[Import] Imported Modrinth pack '{}' ({} {} / {} files)",
        cfg.name,
        cfg.loader.display_name(),
        cfg.mc_version,
        total
    )));
    Ok(cfg)
}

async fn download_verified_with_sha512(
    client: &Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
    expected_sha512: Option<&str>,
) -> Result<(), String> {
    download_verified(client, url, dest, expected_sha1).await?;
    if let Some(exp512) = expected_sha512 {
        let data = tokio::fs::read(dest).await.map_err(|e| e.to_string())?;
        let got = hex::encode(Sha512::digest(&data));
        if !got.eq_ignore_ascii_case(exp512) {
            let _ = tokio::fs::remove_file(dest).await;
            return Err(format!("SHA512 mismatch for {}", dest.display()));
        }
    }
    Ok(())
}

fn import_prism_bytes(
    bytes: &[u8],
    instances_root: &Path,
    fallback_name: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<InstanceConfig, String> {
    let cursor = std::io::Cursor::new(bytes);
    let mut zip = ZipArchive::new(cursor).map_err(|e| format!("Bad Prism zip: {}", e))?;

    let mut root_prefix = String::new();
    let mut mmc_raw = None;
    let mut cfg_raw = None;

    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
        let name = f.name().to_string();
        if name == "mmc-pack.json" || name.ends_with("/mmc-pack.json") {
            root_prefix = name.trim_end_matches("mmc-pack.json").to_string();
            let mut s = String::new();
            let _ = f.read_to_string(&mut s);
            mmc_raw = Some(s);
        } else if name == "instance.cfg" || name.ends_with("/instance.cfg") {
            if root_prefix.is_empty() {
                root_prefix = name.trim_end_matches("instance.cfg").to_string();
            }
            let mut s = String::new();
            let _ = f.read_to_string(&mut s);
            cfg_raw = Some(s);
        }
    }

    let (mc_version, loader, loader_version) = if let Some(raw) = mmc_raw {
        let mmc: PrismMmcPack =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid mmc-pack.json: {}", e))?;
        parse_prism_pack(&mmc)
    } else {
        ("1.21.4".to_string(), ModLoader::Vanilla, None)
    };

    let cfg_map = cfg_raw.as_deref().map(parse_instance_cfg).unwrap_or_default();
    let name = cfg_map
        .get("name")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| fallback_name.to_string());
    let ram_mb_override = cfg_map
        .get("MaxMemAlloc")
        .and_then(|s| s.parse::<u32>().ok());
    let jvm_args_override = cfg_map
        .get("JvmArgs")
        .filter(|s| !s.is_empty())
        .cloned();
    let notes = cfg_map.get("notes").cloned().unwrap_or_default();

    let id = unique_instance_id(instances_root, &name);
    let mut inst = InstanceConfig {
        id,
        name: name.clone(),
        group: "Imported".to_string(),
        mc_version,
        loader,
        loader_version,
        icon_key: loader.display_name().to_lowercase(),
        icon_url: None,
        java_override: None,
        ram_mb_override,
        jvm_args_override,
        play_time_secs: 0,
        last_played_at: None,
        modrinth_project_id: None,
        notes,
        is_managed_smp: false,
        unsup_url: None,
        unsup_flavors: HashMap::new(),
    };

    let mc_dir = inst.minecraft_dir(instances_root);
    save_instance_config(instances_root, &inst)?;

    let mut copied = 0usize;
    let total = zip.len().max(1);
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
        if f.is_dir() {
            continue;
        }
        let full_name = f.name().to_string();
        let trimmed = full_name.strip_prefix(&root_prefix).unwrap_or(&full_name);
        let rel_mc = trimmed
            .strip_prefix(".minecraft/")
            .or_else(|| trimmed.strip_prefix("minecraft/"));
        if let Some(rel_str) = rel_mc {
            if let Some(rel) = sanitize_rel_path(rel_str) {
                let dest = mc_dir.join(rel);
                if let Some(parent) = dest.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let mut buf = Vec::new();
                f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                std::fs::write(&dest, buf).map_err(|e| e.to_string())?;
                copied += 1;
            }
        }
        if i % 20 == 0 || i + 1 == total {
            let _ = tx.send(UiEvent::Progress {
                stage: format!("Extracting Prism instance '{}'...", name),
                fraction: (i + 1) as f32 / total as f32,
                detail: format!("{} files extracted", copied),
            });
        }
    }

    let ini_path = mc_dir.join("unsup.ini");
    if ini_path.is_file() {
        if let Ok(ini_raw) = std::fs::read_to_string(&ini_path) {
            let parsed = crate::engine::unsup::parse_unsup_ini(&ini_raw);
            if !parsed.source.is_empty() {
                inst.unsup_url = Some(parsed.source);
                inst.unsup_flavors = parsed.default_flavors;
                inst.group = "Auto-Updating (unsup)".to_string();
                let _ = save_instance_config(instances_root, &inst);
            }
        }
    }

    let _ = tx.send(UiEvent::Log(format!(
        "[Import] Imported Prism/MultiMC pack '{}' ({} files, {} {})",
        inst.name,
        copied,
        inst.loader.display_name(),
        inst.mc_version
    )));
    Ok(inst)
}

async fn import_curseforge_bytes(
    client: &Client,
    bytes: &[u8],
    instances_root: &Path,
    cf_api_key: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<InstanceConfig, String> {
    let (manifest, override_files) = {
        let cursor = std::io::Cursor::new(bytes);
        let mut zip = ZipArchive::new(cursor).map_err(|e| format!("Bad CurseForge zip: {}", e))?;
        let mut m_str = String::new();
        zip.by_name("manifest.json")
            .map_err(|_| "Missing manifest.json in CurseForge zip".to_string())?
            .read_to_string(&mut m_str)
            .map_err(|e| format!("Failed reading manifest.json: {}", e))?;
        let manifest: CurseForgeManifest =
            serde_json::from_str(&m_str).map_err(|e| format!("Invalid CurseForge manifest.json: {}", e))?;

        let ov_prefix = format!("{}/", manifest.overrides.trim_end_matches('/'));
        let mut extracted = Vec::new();
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
            if f.is_dir() {
                continue;
            }
            let name = f.name().to_string();
            if let Some(rel_str) = name.strip_prefix(&ov_prefix) {
                if let Some(rel) = sanitize_rel_path(rel_str) {
                    let mut buf = Vec::new();
                    f.read_to_end(&mut buf).map_err(|e| e.to_string())?;
                    extracted.push((rel, buf));
                }
            }
        }
        (manifest, extracted)
    };

    let primary_loader = manifest
        .minecraft
        .mod_loaders
        .iter()
        .find(|l| l.primary)
        .or_else(|| manifest.minecraft.mod_loaders.first());
    let (loader, loader_version) = primary_loader
        .map(|l| parse_cf_loader_id(&l.id))
        .unwrap_or((ModLoader::Vanilla, None));

    let id = unique_instance_id(instances_root, &manifest.name);
    let inst = InstanceConfig {
        id,
        name: manifest.name.clone(),
        group: "CurseForge".to_string(),
        mc_version: manifest.minecraft.version.clone(),
        loader,
        loader_version,
        icon_key: loader.display_name().to_lowercase(),
        icon_url: None,
        java_override: None,
        ram_mb_override: None,
        jvm_args_override: None,
        play_time_secs: 0,
        last_played_at: None,
        modrinth_project_id: None,
        notes: format!("CurseForge {} by {}", manifest.version, manifest.author),
        is_managed_smp: false,
        unsup_url: None,
        unsup_flavors: HashMap::new(),
    };

    let mc_dir = inst.minecraft_dir(instances_root);
    save_instance_config(instances_root, &inst)?;

    for (rel, data) in override_files {
        let dest = mc_dir.join(rel);
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&dest, data);
    }

    let api_key = cf_api_key.trim();
    if api_key.is_empty() {
        let _ = tx.send(UiEvent::Log(format!(
            "[CurseForge] Imported '{}' overrides & config. {} CF mod files require a CurseForge API key in Settings to auto-download.",
            inst.name,
            manifest.files.len()
        )));
        return Ok(inst);
    }

    let mods_dir = mc_dir.join("mods");
    let _ = tokio::fs::create_dir_all(&mods_dir).await;
    let total = manifest.files.len().max(1);
    let mut downloaded_cnt = 0usize;

    for (idx, fref) in manifest.files.iter().enumerate() {
        let api_url = format!(
            "https://api.curseforge.com/v1/mods/{}/files/{}",
            fref.project_id, fref.file_id
        );
        let resp = client
            .get(&api_url)
            .header("x-api-key", api_key)
            .send()
            .await;

        if let Ok(r) = resp {
            if let Ok(parsed) = r.json::<CfFileApiResp>().await {
                if let Some(dl_url) = parsed.data.download_url {
                    let dest = mods_dir.join(&parsed.data.file_name);
                    if download_verified(client, &dl_url, &dest, None).await.is_ok() {
                        downloaded_cnt += 1;
                    }
                }
            }
        }
        let _ = tx.send(UiEvent::Progress {
            stage: format!("Downloading CurseForge mods for '{}'...", inst.name),
            fraction: (idx + 1) as f32 / total as f32,
            detail: format!("{}/{}", idx + 1, total),
        });
    }

    let _ = tx.send(UiEvent::Log(format!(
        "[CurseForge] Imported '{}' ({}/{} CF mods downloaded).",
        inst.name,
        downloaded_cnt,
        manifest.files.len()
    )));
    Ok(inst)
}

pub fn export_instance_mrpack(
    instance: &InstanceConfig,
    instances_root: &Path,
    dest_mrpack: &Path,
) -> Result<PathBuf, String> {
    let mc_dir = instance.minecraft_dir(instances_root);
    let mut deps = HashMap::new();
    deps.insert("minecraft".to_string(), instance.mc_version.clone());
    if let Some(slug) = match instance.loader {
        ModLoader::Vanilla => None,
        ModLoader::Fabric => Some("fabric-loader"),
        ModLoader::Quilt => Some("quilt-loader"),
        ModLoader::NeoForge => Some("neoforge"),
        ModLoader::Forge => Some("forge"),
    } {
        let ver = instance
            .loader_version
            .clone()
            .unwrap_or_else(|| "latest".to_string());
        deps.insert(slug.to_string(), ver);
    }

    let index = MrpackIndex {
        format_version: 1,
        game: "minecraft".to_string(),
        version_id: "1.0.0".to_string(),
        name: instance.name.clone(),
        summary: if instance.notes.is_empty() {
            None
        } else {
            Some(instance.notes.clone())
        },
        files: Vec::new(),
        dependencies: deps,
    };

    let file = std::fs::File::create(dest_mrpack).map_err(|e| e.to_string())?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

    let idx_json = serde_json::to_string_pretty(&index).map_err(|e| e.to_string())?;
    zip.start_file("modrinth.index.json", opts)
        .map_err(|e| e.to_string())?;
    zip.write_all(idx_json.as_bytes()).map_err(|e| e.to_string())?;

    let include_dirs = ["mods", "config", "resourcepacks", "shaderpacks"];
    for dir_name in include_dirs {
        let src_dir = mc_dir.join(dir_name);
        if src_dir.is_dir() {
            add_dir_to_zip(&mut zip, &mc_dir, &src_dir, "overrides", opts)?;
        }
    }
    for single in ["options.txt", "servers.dat"] {
        let src = mc_dir.join(single);
        if src.is_file() {
            let data = std::fs::read(&src).map_err(|e| e.to_string())?;
            zip.start_file(format!("overrides/{}", single), opts)
                .map_err(|e| e.to_string())?;
            zip.write_all(&data).map_err(|e| e.to_string())?;
        }
    }

    zip.finish().map_err(|e| e.to_string())?;
    Ok(dest_mrpack.to_path_buf())
}

pub fn backup_world_zip(world_dir: &Path, dest_zip: &Path) -> Result<PathBuf, String> {
    let file = std::fs::File::create(dest_zip).map_err(|e| e.to_string())?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let prefix = world_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("world");
    add_dir_to_zip(&mut zip, world_dir, world_dir, prefix, opts)?;
    zip.finish().map_err(|e| e.to_string())?;
    Ok(dest_zip.to_path_buf())
}

fn add_dir_to_zip<W: Write + std::io::Seek>(
    zip: &mut ZipWriter<W>,
    base_mc_dir: &Path,
    current_dir: &Path,
    zip_prefix: &str,
    opts: SimpleFileOptions,
) -> Result<(), String> {
    let entries = std::fs::read_dir(current_dir).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            add_dir_to_zip(zip, base_mc_dir, &p, zip_prefix, opts)?;
        } else if p.is_file() {
            let rel = p.strip_prefix(base_mc_dir).map_err(|e| e.to_string())?;
            let zip_path = format!(
                "{}/{}",
                zip_prefix,
                rel.to_string_lossy().replace('\\', "/")
            );
            let data = std::fs::read(&p).map_err(|e| e.to_string())?;
            zip.start_file(zip_path, opts).map_err(|e| e.to_string())?;
            zip.write_all(&data).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[allow(dead_code)]
fn _sha1_hex(bytes: &[u8]) -> String {
    hex::encode(Sha1::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_blocks_zip_slip() {
        assert!(sanitize_rel_path("../evil.jar").is_none());
        assert!(sanitize_rel_path("/etc/passwd").is_none());
        assert!(sanitize_rel_path("mods/sodium.jar").is_some());
    }

    #[test]
    fn parse_mrpack_deps_extracts_loader() {
        let mut deps = HashMap::new();
        deps.insert("minecraft".into(), "1.21.4".into());
        deps.insert("fabric-loader".into(), "0.16.10".into());
        let (mc, loader, lver) = parse_loader_from_dependencies(&deps);
        assert_eq!(mc, "1.21.4");
        assert_eq!(loader, ModLoader::Fabric);
        assert_eq!(lver.as_deref(), Some("0.16.10"));
    }

    #[test]
    fn parse_prism_mmc_pack_and_cfg() {
        let json = r#"{
            "components": [
                {"uid": "net.minecraft", "version": "1.20.4"},
                {"uid": "org.quiltmc.quilt-loader", "version": "0.24.0"}
            ]
        }"#;
        let mmc: PrismMmcPack = serde_json::from_str(json).unwrap();
        let (mc, loader, ver) = parse_prism_pack(&mmc);
        assert_eq!(mc, "1.20.4");
        assert_eq!(loader, ModLoader::Quilt);
        assert_eq!(ver.as_deref(), Some("0.24.0"));

        let cfg = parse_instance_cfg("name=My Pack\nMaxMemAlloc=6144\n");
        assert_eq!(cfg.get("name").map(String::as_str), Some("My Pack"));
        assert_eq!(cfg.get("MaxMemAlloc").map(String::as_str), Some("6144"));
    }

    #[test]
    fn parse_curseforge_manifest_works() {
        let json = r#"{
            "name": "All The Grass",
            "version": "1.2",
            "author": "Grass",
            "minecraft": {
                "version": "1.21.1",
                "modLoaders": [{"id": "neoforge-21.1.92", "primary": true}]
            },
            "files": [{"projectID": 123, "fileID": 456, "required": true}],
            "overrides": "overrides"
        }"#;
        let cf: CurseForgeManifest = serde_json::from_str(json).unwrap();
        let (loader, ver) = parse_cf_loader_id(&cf.minecraft.mod_loaders[0].id);
        assert_eq!(cf.minecraft.version, "1.21.1");
        assert_eq!(loader, ModLoader::NeoForge);
        assert_eq!(ver.as_deref(), Some("21.1.92"));
        assert_eq!(cf.files.len(), 1);
    }

    #[test]
    fn detect_pack_formats_in_memory() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();
            zw.start_file("modrinth.index.json", opts).unwrap();
            zw.write_all(br#"{"name":"TestPack"}"#).unwrap();
            zw.finish().unwrap();
        }
        assert_eq!(detect_pack_format(buf.get_ref()).unwrap(), PackKind::Mrpack);
    }
}
