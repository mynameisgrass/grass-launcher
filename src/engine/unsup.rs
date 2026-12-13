use crate::engine::importers::sanitize_rel_path;
use crate::models::{
    UiEvent, UnsupChoiceMeta, UnsupFlavorGroupMeta, UnsupPackMeta, UnsupSyncResult,
};
use futures::stream::{self, StreamExt};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha1::Digest as _;
use sha2::{Sha256, Sha512};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, Default)]
pub struct UnsupIniConfig {
    pub version: u32,
    pub source_format: String,
    pub source: String,
    pub modpack_name: Option<String>,
    pub default_flavors: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct PackToml {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    index: PackIndexRef,
    #[serde(default)]
    versions: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct PackIndexRef {
    file: String,
    #[serde(rename = "hash-format", default)]
    #[allow(dead_code)]
    hash_format: String,
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Deserialize)]
struct IndexToml {
    #[serde(rename = "hash-format", default)]
    hash_format: String,
    #[serde(default)]
    files: Vec<IndexFileEntry>,
}

#[derive(Debug, Deserialize)]
struct IndexFileEntry {
    file: String,
    #[serde(default)]
    hash: String,
    #[serde(default)]
    metafile: bool,
    #[serde(default)]
    alias: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MetafileToml {
    #[serde(default)]
    #[allow(dead_code)]
    name: String,
    filename: String,
    #[serde(default = "default_side")]
    side: String,
    download: MetafileDownload,
}

fn default_side() -> String {
    "both".to_string()
}

#[derive(Debug, Deserialize)]
struct MetafileDownload {
    url: String,
    #[serde(rename = "hash-format", default)]
    hash_format: String,
    #[serde(default)]
    hash: String,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct LocalUnsupState {
    #[serde(default)]
    index_hash: String,
    #[serde(default)]
    managed_files: Vec<String>,
}

#[derive(Debug, Clone)]
struct SyncPlanItem {
    rel_path: PathBuf,
    rel_key: String,
    url: String,
    hash_format: String,
    expected_hash: String,
}

pub fn parse_unsup_ini(raw: &str) -> UnsupIniConfig {
    let mut cfg = UnsupIniConfig::default();
    let mut section = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim().to_string();
            continue;
        }
        let Some((k_raw, v_raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k_raw.trim();
        let val = v_raw.trim();
        match section.as_str() {
            "" => match key {
                "version" => cfg.version = val.parse().unwrap_or(1),
                "source_format" => cfg.source_format = val.to_string(),
                "source" => cfg.source = val.to_string(),
                _ => {}
            },
            "branding" => {
                if key == "modpack_name" {
                    cfg.modpack_name = Some(val.to_string());
                }
            }
            "flavors" => {
                cfg.default_flavors.insert(key.to_string(), val.to_string());
            }
            _ => {}
        }
    }
    cfg
}

pub fn pack_base_url(pack_toml_url: &str) -> String {
    if let Some((prefix, _)) = pack_toml_url.rsplit_once('/') {
        format!("{}/", prefix.trim_end_matches('/'))
    } else {
        format!("{}/", pack_toml_url.trim_end_matches('/'))
    }
}

pub fn resolve_pack_url(base: &str, rel_path: &str) -> String {
    let encoded_segments: Vec<String> = rel_path
        .trim_start_matches('/')
        .split('/')
        .map(|seg| seg.replace(' ', "%20"))
        .collect();
    format!("{}{}", base, encoded_segments.join("/"))
}

#[derive(Debug, Clone)]
struct ParsedUnsupToml {
    groups: Vec<UnsupFlavorGroupMeta>,
    metafile_flavors: HashMap<String, Vec<String>>,
}

fn parse_unsup_toml(raw: &str, ini_defaults: &HashMap<String, String>) -> Result<ParsedUnsupToml, String> {
    let val: toml::Value = toml::from_str(raw).map_err(|e| format!("Bad unsup.toml: {}", e))?;
    let mut groups = Vec::new();
    let mut metafile_flavors: HashMap<String, Vec<String>> = HashMap::new();

    if let Some(fg_tbl) = val.get("flavor_groups").and_then(|v| v.as_table()) {
        for (group_id, group_val) in fg_tbl {
            let Some(tbl) = group_val.as_table() else {
                continue;
            };
            let name = tbl
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(group_id)
                .to_string();
            let description = tbl
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let side = tbl
                .get("side")
                .and_then(|v| v.as_str())
                .unwrap_or("both")
                .to_string();
            let mut choices = Vec::new();
            if let Some(arr) = tbl.get("choices").and_then(|v| v.as_array()) {
                for ch in arr {
                    if let Some(s) = ch.as_str() {
                        choices.push(UnsupChoiceMeta {
                            id: s.to_string(),
                            name: s.to_string(),
                            description: String::new(),
                        });
                    } else if let Some(ct) = ch.as_table() {
                        if let Some(cid) = ct.get("id").and_then(|v| v.as_str()) {
                            choices.push(UnsupChoiceMeta {
                                id: cid.to_string(),
                                name: ct
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or(cid)
                                    .to_string(),
                                description: ct
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                            });
                        }
                    }
                }
            }
            let default_choice = ini_defaults
                .get(group_id)
                .cloned()
                .or_else(|| choices.first().map(|c| c.id.clone()));

            groups.push(UnsupFlavorGroupMeta {
                id: group_id.clone(),
                name,
                description,
                side,
                choices,
                default_choice,
            });
        }
    }

    if let Some(mf_tbl) = val.get("metafile").and_then(|v| v.as_table()) {
        for (key, mval) in mf_tbl {
            let Some(mt) = mval.as_table() else {
                continue;
            };
            if let Some(fval) = mt.get("flavors") {
                let mut list = Vec::new();
                if let Some(s) = fval.as_str() {
                    list.push(s.to_string());
                } else if let Some(arr) = fval.as_array() {
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            list.push(s.to_string());
                        }
                    }
                }
                if !list.is_empty() {
                    metafile_flavors.insert(key.clone(), list);
                }
            }
        }
    }

    Ok(ParsedUnsupToml {
        groups,
        metafile_flavors,
    })
}

fn metafile_required_flavors<'a>(
    meta_rel_path: &str,
    map: &'a HashMap<String, Vec<String>>,
) -> Option<&'a Vec<String>> {
    let exact = format!("/{}", meta_rel_path.trim_start_matches('/'));
    if let Some(v) = map.get(&exact) {
        return Some(v);
    }
    if let Some(v) = map.get(meta_rel_path.trim_start_matches('/')) {
        return Some(v);
    }
    let fname = Path::new(meta_rel_path)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let stem = fname.strip_suffix(".pw.toml").unwrap_or(&fname);
    map.get(stem)
}

pub fn effective_selected_flavors(
    groups: &[UnsupFlavorGroupMeta],
    user_overrides: &HashMap<String, String>,
    ini_defaults: &HashMap<String, String>,
) -> HashSet<String> {
    let mut selected = HashSet::new();
    for g in groups {
        let chosen = user_overrides
            .get(&g.id)
            .or_else(|| ini_defaults.get(&g.id))
            .or(g.default_choice.as_ref());
        if let Some(c) = chosen {
            selected.insert(c.clone());
        }
    }
    selected
}

fn is_metafile_eligible(
    side: &str,
    meta_rel_path: &str,
    metafile_flavors: &HashMap<String, Vec<String>>,
    selected_flavors: &HashSet<String>,
) -> bool {
    if side.eq_ignore_ascii_case("server") {
        return false;
    }
    if let Some(required) = metafile_required_flavors(meta_rel_path, metafile_flavors) {
        return required.iter().any(|f| selected_flavors.contains(f));
    }
    true
}

pub fn hash_matches(path: &Path, fmt: &str, expected: &str) -> bool {
    if expected.is_empty() || !path.is_file() {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 65536];
    let computed = match fmt.to_ascii_lowercase().as_str() {
        "sha512" => {
            let mut h = Sha512::new();
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => h.update(&buf[..n]),
                    Err(_) => return false,
                }
            }
            hex::encode(h.finalize())
        }
        "sha256" => {
            let mut h = Sha256::new();
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => h.update(&buf[..n]),
                    Err(_) => return false,
                }
            }
            hex::encode(h.finalize())
        }
        "sha1" => {
            let mut h = sha1::Sha1::new();
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => h.update(&buf[..n]),
                    Err(_) => return false,
                }
            }
            hex::encode(h.finalize())
        }
        _ => return false,
    };
    computed.eq_ignore_ascii_case(expected.trim())
}

pub fn verify_bytes_hash(bytes: &[u8], fmt: &str, expected: &str) -> bool {
    if expected.is_empty() {
        return true;
    }
    let computed = match fmt.to_ascii_lowercase().as_str() {
        "sha512" => hex::encode(Sha512::digest(bytes)),
        "sha256" => hex::encode(Sha256::digest(bytes)),
        "sha1" => hex::encode(sha1::Sha1::digest(bytes)),
        _ => return true,
    };
    computed.eq_ignore_ascii_case(expected.trim())
}

pub fn write_unsup_ini_flavors(
    mc_dir: &Path,
    unsup_url: &str,
    flavors: &HashMap<String, String>,
) -> std::io::Result<()> {
    let ini_path = mc_dir.join("unsup.ini");
    if !ini_path.is_file() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(&ini_path)?;
    let mut out = Vec::new();
    let mut in_flavors = false;
    let mut saw_flavors = false;
    for line in raw.lines() {
        let tr = line.trim();
        if tr.starts_with('[') && tr.ends_with(']') {
            if in_flavors {
                for (k, v) in flavors {
                    out.push(format!("{}={}", k, v));
                }
                in_flavors = false;
            }
            if tr == "[flavors]" {
                in_flavors = true;
                saw_flavors = true;
            }
            out.push(line.to_string());
        } else if in_flavors {
            if let Some((k, _)) = tr.split_once('=') {
                if !flavors.contains_key(k.trim()) {
                    out.push(line.to_string());
                }
            }
        } else {
            out.push(line.to_string());
        }
    }
    if in_flavors {
        for (k, v) in flavors {
            out.push(format!("{}={}", k, v));
        }
    } else if !saw_flavors && !flavors.is_empty() {
        out.push(String::new());
        out.push("[flavors]".to_string());
        for (k, v) in flavors {
            out.push(format!("{}={}", k, v));
        }
    }
    let _ = unsup_url;
    std::fs::write(&ini_path, out.join("\n") + "\n")
}

async fn resolve_remote_manifest(
    client: &Client,
    url_or_ini: &str,
) -> Result<(UnsupIniConfig, String, PackToml, IndexToml, ParsedUnsupToml), String> {
    let trimmed = url_or_ini.trim();
    if trimmed.is_empty() {
        return Err("Empty unsup URL.".to_string());
    }

    let (ini_cfg, pack_url) = if trimmed.ends_with(".toml") {
        (
            UnsupIniConfig {
                version: 1,
                source_format: "packwiz".to_string(),
                source: trimmed.to_string(),
                modpack_name: None,
                default_flavors: HashMap::new(),
            },
            trimmed.to_string(),
        )
    } else {
        let ini_raw = client
            .get(trimmed)
            .send()
            .await
            .map_err(|e| format!("Failed fetching unsup.ini: {}", e))?
            .error_for_status()
            .map_err(|e| format!("unsup.ini HTTP error: {}", e))?
            .text()
            .await
            .map_err(|e| format!("Failed reading unsup.ini: {}", e))?;
        let parsed = parse_unsup_ini(&ini_raw);
        if parsed.source.is_empty() {
            return Err("unsup.ini missing 'source=' URL.".to_string());
        }
        let p_url = parsed.source.clone();
        (parsed, p_url)
    };

    let pack_raw = client
        .get(&pack_url)
        .send()
        .await
        .map_err(|e| format!("Failed fetching pack.toml: {}", e))?
        .error_for_status()
        .map_err(|e| format!("pack.toml HTTP error: {}", e))?
        .text()
        .await
        .map_err(|e| format!("Failed reading pack.toml: {}", e))?;
    let pack: PackToml = toml::from_str(&pack_raw).map_err(|e| format!("Bad pack.toml: {}", e))?;

    let base = pack_base_url(&pack_url);
    let idx_url = resolve_pack_url(&base, &pack.index.file);
    let idx_raw = client
        .get(&idx_url)
        .send()
        .await
        .map_err(|e| format!("Failed fetching index.toml: {}", e))?
        .error_for_status()
        .map_err(|e| format!("index.toml HTTP error: {}", e))?
        .text()
        .await
        .map_err(|e| format!("Failed reading index.toml: {}", e))?;
    let index: IndexToml = toml::from_str(&idx_raw).map_err(|e| format!("Bad index.toml: {}", e))?;

    let has_unsup_entry = index.files.iter().any(|f| f.file == "unsup.toml")
        || pack.versions.contains_key("unsup");
    let parsed_unsup = if has_unsup_entry {
        let u_url = resolve_pack_url(&base, "unsup.toml");
        if let Ok(resp) = client.get(&u_url).send().await {
            if resp.status().is_success() {
                let raw = resp.text().await.unwrap_or_default();
                parse_unsup_toml(&raw, &ini_cfg.default_flavors)?
            } else {
                ParsedUnsupToml {
                    groups: Vec::new(),
                    metafile_flavors: HashMap::new(),
                }
            }
        } else {
            ParsedUnsupToml {
                groups: Vec::new(),
                metafile_flavors: HashMap::new(),
            }
        }
    } else {
        ParsedUnsupToml {
            groups: Vec::new(),
            metafile_flavors: HashMap::new(),
        }
    };

    Ok((ini_cfg, base, pack, index, parsed_unsup))
}

pub async fn fetch_pack_meta(client: &Client, url_or_ini: &str) -> Result<UnsupPackMeta, String> {
    let (ini_cfg, _base, pack, index, parsed_unsup) =
        resolve_remote_manifest(client, url_or_ini).await?;
    let mc_version = pack
        .versions
        .get("minecraft")
        .cloned()
        .unwrap_or_else(|| "1.21.1".to_string());
    let neoforge_version = pack.versions.get("neoforge").cloned();
    let mod_count = index.files.iter().filter(|f| f.metafile).count();
    let display_name = ini_cfg
        .modpack_name
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| pack.name.clone());

    Ok(UnsupPackMeta {
        name: display_name,
        version: pack.version,
        mc_version,
        neoforge_version,
        mod_count,
        flavor_groups: parsed_unsup.groups,
        index_hash: pack.index.hash,
    })
}

pub async fn sync_instance(
    client: &Client,
    mc_dir: &Path,
    url_or_ini: &str,
    user_flavors: &HashMap<String, String>,
    tx: &UnboundedSender<UiEvent>,
) -> Result<UnsupSyncResult, String> {
    tokio::fs::create_dir_all(mc_dir)
        .await
        .map_err(|e| format!("Failed creating .minecraft dir: {}", e))?;

    let _ = tx.send(UiEvent::Progress {
        stage: "Checking unsup Packwiz manifest...".to_string(),
        fraction: 0.05,
        detail: url_or_ini.to_string(),
    });

    let (ini_cfg, base, pack, index, parsed_unsup) =
        resolve_remote_manifest(client, url_or_ini).await?;

    // Persist unsup.ini inside .minecraft if missing so manual Prism launches or edits stay aligned
    if !url_or_ini.ends_with(".toml") && !mc_dir.join("unsup.ini").is_file() {
        if let Ok(resp) = client.get(url_or_ini).send().await {
            if let Ok(txt) = resp.text().await {
                let _ = tokio::fs::write(mc_dir.join("unsup.ini"), txt).await;
            }
        }
    }
    let _ = write_unsup_ini_flavors(mc_dir, url_or_ini, user_flavors);

    let selected_flavors =
        effective_selected_flavors(&parsed_unsup.groups, user_flavors, &ini_cfg.default_flavors);

    // Fetch all metafiles concurrently
    let meta_entries: Vec<IndexFileEntry> = index
        .files
        .into_iter()
        .filter(|f| f.file != "unsup.toml")
        .collect();

    let mut raw_entries = Vec::new();
    let mut metafiles_to_fetch = Vec::new();
    for entry in meta_entries {
        if entry.metafile {
            metafiles_to_fetch.push(entry);
        } else {
            raw_entries.push(entry);
        }
    }

    let total_metas = metafiles_to_fetch.len().max(1);
    let _ = tx.send(UiEvent::Progress {
        stage: format!("Resolving {} unsup mod manifests...", metafiles_to_fetch.len()),
        fraction: 0.14,
        detail: format!("Pack v{}", pack.version),
    });

    let fetched_metas: Vec<Result<(String, MetafileToml), String>> = stream::iter(metafiles_to_fetch)
        .map(|entry| {
            let client = client.clone();
            let base = base.clone();
            async move {
                let url = resolve_pack_url(&base, &entry.file);
                let body = client
                    .get(&url)
                    .send()
                    .await
                    .map_err(|e| format!("Failed fetching {}: {}", entry.file, e))?
                    .error_for_status()
                    .map_err(|e| format!("{} HTTP error: {}", entry.file, e))?
                    .text()
                    .await
                    .map_err(|e| format!("Reading {}: {}", entry.file, e))?;
                let parsed: MetafileToml =
                    toml::from_str(&body).map_err(|e| format!("Bad {}: {}", entry.file, e))?;
                Ok((entry.file, parsed))
            }
        })
        .buffer_unordered(12)
        .collect()
        .await;

    let mut plan: Vec<SyncPlanItem> = Vec::new();
    let mut skipped_files = 0usize;

    for item in fetched_metas {
        let (meta_rel, meta) = item?;
        if !is_metafile_eligible(
            &meta.side,
            &meta_rel,
            &parsed_unsup.metafile_flavors,
            &selected_flavors,
        ) {
            skipped_files += 1;
            continue;
        }
        let parent_rel = Path::new(&meta_rel)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        let target_rel_path = parent_rel.join(&meta.filename);
        let rel_key = target_rel_path.to_string_lossy().replace('\\', "/");
        if sanitize_rel_path(&rel_key).is_none() {
            continue;
        }
        plan.push(SyncPlanItem {
            rel_path: target_rel_path,
            rel_key,
            url: meta.download.url,
            hash_format: meta.download.hash_format,
            expected_hash: meta.download.hash,
        });
    }

    for entry in raw_entries {
        let rel_key = entry.alias.unwrap_or(entry.file.clone());
        let Some(rel_path) = sanitize_rel_path(&rel_key) else {
            continue;
        };
        plan.push(SyncPlanItem {
            rel_path,
            rel_key: rel_key.replace('\\', "/"),
            url: resolve_pack_url(&base, &entry.file),
            hash_format: index.hash_format.clone(),
            expected_hash: entry.hash,
        });
    }

    // Remove previously-managed files that are no longer in the active plan
    let state_path = mc_dir.join(".grass_unsup_state.json");
    let prev_state: LocalUnsupState = std::fs::read_to_string(&state_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let desired_keys: HashSet<String> = plan.iter().map(|p| p.rel_key.clone()).collect();
    let mut removed_files = 0usize;
    for old_key in &prev_state.managed_files {
        if !desired_keys.contains(old_key) {
            if let Some(rel) = sanitize_rel_path(old_key) {
                let target = mc_dir.join(rel);
                if target.is_file() && std::fs::remove_file(&target).is_ok() {
                    removed_files += 1;
                }
            }
        }
    }

    let missing_or_stale: Vec<SyncPlanItem> = plan
        .iter()
        .filter(|p| {
            let dest = mc_dir.join(&p.rel_path);
            !hash_matches(&dest, &p.hash_format, &p.expected_hash)
        })
        .cloned()
        .collect();

    let updated_files = missing_or_stale.len();
    if !missing_or_stale.is_empty() {
        let total = missing_or_stale.len();
        let done_cnt = Arc::new(AtomicUsize::new(0));
        let results: Vec<Result<(), String>> = stream::iter(missing_or_stale)
            .map(|item| {
                let client = client.clone();
                let mc_dir = mc_dir.to_path_buf();
                let done_cnt = done_cnt.clone();
                let tx = tx.clone();
                async move {
                    let dest = mc_dir.join(&item.rel_path);
                    if let Some(parent) = dest.parent() {
                        tokio::fs::create_dir_all(parent)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    let resp = client
                        .get(&item.url)
                        .send()
                        .await
                        .map_err(|e| format!("Download failed {}: {}", item.rel_key, e))?
                        .error_for_status()
                        .map_err(|e| format!("HTTP error {}: {}", item.rel_key, e))?;
                    let bytes = resp
                        .bytes()
                        .await
                        .map_err(|e| format!("Read failed {}: {}", item.rel_key, e))?;
                    if !verify_bytes_hash(&bytes, &item.hash_format, &item.expected_hash) {
                        return Err(format!("Checksum mismatch on {}", item.rel_key));
                    }
                    let tmp = dest.with_extension("part");
                    tokio::fs::write(&tmp, &bytes)
                        .await
                        .map_err(|e| e.to_string())?;
                    tokio::fs::rename(&tmp, &dest)
                        .await
                        .map_err(|e| e.to_string())?;
                    let n = done_cnt.fetch_add(1, Ordering::Relaxed) + 1;
                    let _ = tx.send(UiEvent::Progress {
                        stage: format!("Syncing unsup pack ({}/{})...", n, total),
                        fraction: 0.25 + 0.70 * (n as f32 / total as f32),
                        detail: item.rel_key,
                    });
                    Ok(())
                }
            })
            .buffer_unordered(8)
            .collect()
            .await;

        for r in results {
            r?;
        }
    }

    let new_state = LocalUnsupState {
        index_hash: pack.index.hash.clone(),
        managed_files: desired_keys.into_iter().collect(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&new_state) {
        let _ = std::fs::write(&state_path, json);
    }

    let display_name = ini_cfg
        .modpack_name
        .filter(|s| !s.is_empty())
        .unwrap_or(pack.name);
    let mc_version = pack
        .versions
        .get("minecraft")
        .cloned()
        .unwrap_or_else(|| "1.21.1".to_string());
    let neoforge_version = pack.versions.get("neoforge").cloned();

    let _ = tx.send(UiEvent::Log(format!(
        "[unsup] Synced '{}' v{}: {} updated, {} skipped, {} removed.",
        display_name, pack.version, updated_files, skipped_files, removed_files
    )));

    Ok(UnsupSyncResult {
        updated_files,
        skipped_files,
        removed_files,
        meta: UnsupPackMeta {
            name: display_name,
            version: pack.version,
            mc_version,
            neoforge_version,
            mod_count: total_metas,
            flavor_groups: parsed_unsup.groups,
            index_hash: pack.index.hash,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unsup_ini_source_and_flavors() {
        let ini = r#"
version=1
source_format=packwiz
source=https://cloud1.tailddbdaf.ts.net/proj/packs/grass-aero/pack.toml

[branding]
modpack_name=Grass Aero SMP

[flavors]
figura=figura_on
essential=essential_off
"#;
        let parsed = parse_unsup_ini(ini);
        assert_eq!(parsed.source, "https://cloud1.tailddbdaf.ts.net/proj/packs/grass-aero/pack.toml");
        assert_eq!(parsed.modpack_name.as_deref(), Some("Grass Aero SMP"));
        assert_eq!(parsed.default_flavors.get("figura").map(|s| s.as_str()), Some("figura_on"));
        assert_eq!(parsed.default_flavors.get("essential").map(|s| s.as_str()), Some("essential_off"));
    }

    #[test]
    fn resolves_unsup_toml_flavors_and_side_filtering() {
        let unsup_toml = r#"
[flavor_groups.essential]
name = "Essential"
side = "client"
[[flavor_groups.essential.choices]]
id = "essential_off"
name = "Disabled"
[[flavor_groups.essential.choices]]
id = "essential_on"
name = "Enabled"

[metafile.essential]
flavors = "essential_on"
[metafile."/mods/figura.pw.toml"]
flavors = ["figura_on"]
"#;
        let mut defaults = HashMap::new();
        defaults.insert("essential".to_string(), "essential_off".to_string());
        let parsed = parse_unsup_toml(unsup_toml, &defaults).expect("parse");
        let selected = effective_selected_flavors(&parsed.groups, &HashMap::new(), &defaults);

        assert!(!is_metafile_eligible(
            "client",
            "mods/essential.pw.toml",
            &parsed.metafile_flavors,
            &selected
        ));
        assert!(!is_metafile_eligible(
            "server",
            "mods/servercore.pw.toml",
            &parsed.metafile_flavors,
            &selected
        ));
        assert!(is_metafile_eligible(
            "both",
            "mods/create.pw.toml",
            &parsed.metafile_flavors,
            &selected
        ));

        let mut user_on = HashMap::new();
        user_on.insert("essential".to_string(), "essential_on".to_string());
        let selected_on = effective_selected_flavors(&parsed.groups, &user_on, &defaults);
        assert!(is_metafile_eligible(
            "client",
            "mods/essential.pw.toml",
            &parsed.metafile_flavors,
            &selected_on
        ));
    }

    #[test]
    fn resolves_pack_urls_cleanly() {
        let base = pack_base_url("https://cloud1.tailddbdaf.ts.net/proj/packs/grass-aero/pack.toml");
        assert_eq!(
            resolve_pack_url(&base, "mods/create.pw.toml"),
            "https://cloud1.tailddbdaf.ts.net/proj/packs/grass-aero/mods/create.pw.toml"
        );
    }
}
