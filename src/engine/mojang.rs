use crate::models::UiEvent;
use futures::stream::{self, StreamExt};
use reqwest::Client;
use serde::Deserialize;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Deserialize)]
struct VersionManifest {
    versions: Vec<VersionRef>,
}

#[derive(Debug, Deserialize)]
struct VersionRef {
    id: String,
    url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionDetail {
    #[allow(dead_code)]
    pub id: String,
    pub main_class: String,
    pub asset_index: AssetIndexRef,
    pub downloads: VersionDownloads,
    pub libraries: Vec<LibraryEntry>,
}

#[derive(Debug, Deserialize)]
pub struct AssetIndexRef {
    pub id: String,
    pub url: String,
}

#[derive(Debug, Deserialize)]
pub struct VersionDownloads {
    pub client: ArtifactRef,
}

#[derive(Debug, Deserialize)]
pub struct ArtifactRef {
    pub sha1: Option<String>,
    pub url: String,
    pub path: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct LibraryEntry {
    pub name: String,
    pub downloads: Option<LibraryDownloads>,
    pub rules: Option<Vec<OsRule>>,
    pub natives: Option<HashMap<String, String>>,
}

#[derive(Debug, Deserialize)]
pub struct LibraryDownloads {
    pub artifact: Option<ArtifactRef>,
    pub classifiers: Option<HashMap<String, ArtifactRef>>,
}

#[derive(Debug, Deserialize)]
pub struct OsRule {
    pub action: String,
    pub os: Option<OsMatcher>,
}

#[derive(Debug, Deserialize)]
pub struct OsMatcher {
    pub name: Option<String>,
    pub arch: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AssetIndexFile {
    objects: HashMap<String, AssetObject>,
}

#[derive(Debug, Deserialize)]
struct AssetObject {
    hash: String,
}

fn current_os_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

fn current_arch_name() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    }
}

pub fn rules_allow(rules: &Option<Vec<OsRule>>) -> bool {
    let Some(rules) = rules else {
        return true;
    };
    let os_name = current_os_name();
    let arch_name = current_arch_name();
    let mut allowed = false;
    for r in rules {
        let matches = match &r.os {
            None => true,
            Some(m) => {
                let os_ok = m.name.as_deref().map(|n| n == os_name).unwrap_or(true);
                let arch_ok = m
                    .arch
                    .as_deref()
                    .map(|a| a == arch_name || (a == "x86" && arch_name == "x64"))
                    .unwrap_or(true);
                os_ok && arch_ok
            }
        };
        if matches {
            allowed = r.action == "allow";
        }
    }
    allowed
}

pub fn sha1_matches(path: &Path, expected: Option<&str>) -> bool {
    if !path.exists() {
        return false;
    }
    let Some(exp) = expected else {
        return true;
    };
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let digest = hex::encode(Sha1::digest(&bytes));
    digest.eq_ignore_ascii_case(exp)
}

pub async fn download_verified(
    client: &Client,
    url: &str,
    dest: &Path,
    expected_sha1: Option<&str>,
) -> Result<(), String> {
    if sha1_matches(dest, expected_sha1) {
        return Ok(());
    }
    if crate::engine::shared_cache::try_reuse_shared_file(dest, expected_sha1).is_some() {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("Create dir failed {}: {e}", parent.display()))?;
    }
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("GET {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} for {url}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| format!("Read {url}: {e}"))?;
    if let Some(exp) = expected_sha1 {
        let actual = hex::encode(Sha1::digest(&bytes));
        if !actual.eq_ignore_ascii_case(exp) {
            return Err(format!("SHA1 mismatch for {url}: got {actual}, expected {exp}"));
        }
    }
    let tmp = dest.with_extension("tmp");
    tokio::fs::write(&tmp, &bytes)
        .await
        .map_err(|e| format!("Write {}: {e}", tmp.display()))?;
    tokio::fs::rename(&tmp, dest)
        .await
        .map_err(|e| format!("Rename {}: {e}", dest.display()))?;
    Ok(())
}

pub fn maven_coord_to_rel_path(coord: &str) -> Option<String> {
    let parts: Vec<&str> = coord.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let group_path = parts[0].replace('.', "/");
    let artifact = parts[1];
    let version = parts[2];
    let classifier = parts.get(3).copied();
    let file_name = match classifier {
        Some(c) => format!("{}-{}-{}.jar", artifact, version, c),
        None => format!("{}-{}.jar", artifact, version),
    };
    Some(format!("{}/{}/{}/{}", group_path, artifact, version, file_name))
}

pub struct MojangInstallResult {
    pub version_detail: VersionDetail,
    pub client_jar: PathBuf,
    pub library_jars: Vec<PathBuf>,
    pub natives_dir: PathBuf,
    pub assets_dir: PathBuf,
}

pub async fn install_minecraft(
    client: &Client,
    mc_dir: &Path,
    mc_version: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<MojangInstallResult, String> {
    let _ = tx.send(UiEvent::Progress {
        stage: format!("Fetching Mojang manifest for {}...", mc_version),
        fraction: 0.23,
        detail: "piston-meta.mojang.com".into(),
    });

    let manifest: VersionManifest = client
        .get("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")
        .send()
        .await
        .map_err(|e| format!("Failed fetching Mojang manifest: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Invalid Mojang manifest JSON: {e}"))?;

    let ver_ref = manifest
        .versions
        .into_iter()
        .find(|v| v.id == mc_version)
        .ok_or_else(|| format!("Minecraft version '{}' not found in Mojang manifest.", mc_version))?;

    let ver_json_path = mc_dir
        .join("versions")
        .join(mc_version)
        .join(format!("{}.json", mc_version));
    download_verified(client, &ver_ref.url, &ver_json_path, None).await?;

    let detail_raw = tokio::fs::read_to_string(&ver_json_path)
        .await
        .map_err(|e| format!("Read version json failed: {e}"))?;
    let detail: VersionDetail =
        serde_json::from_str(&detail_raw).map_err(|e| format!("Parse version json failed: {e}"))?;

    // 1. Client JAR
    let _ = tx.send(UiEvent::Progress {
        stage: format!("Downloading Minecraft {} client JAR...", mc_version),
        fraction: 0.28,
        detail: "client.jar".into(),
    });
    let client_jar = mc_dir
        .join("versions")
        .join(mc_version)
        .join(format!("{}.jar", mc_version));
    download_verified(
        client,
        &detail.downloads.client.url,
        &client_jar,
        detail.downloads.client.sha1.as_deref(),
    )
    .await?;

    // 2. Libraries + natives
    let libs_dir = mc_dir.join("libraries");
    let natives_dir = mc_dir.join("versions").join(mc_version).join("natives");
    tokio::fs::create_dir_all(&natives_dir)
        .await
        .map_err(|e| e.to_string())?;

    let os_name = current_os_name();
    let mut lib_tasks: Vec<(String, PathBuf, Option<String>, bool)> = Vec::new();
    let mut library_jars: Vec<PathBuf> = Vec::new();

    for lib in &detail.libraries {
        if !rules_allow(&lib.rules) {
            continue;
        }
        if let Some(dls) = &lib.downloads {
            if let Some(art) = &dls.artifact {
                let rel = art
                    .path
                    .clone()
                    .or_else(|| maven_coord_to_rel_path(&lib.name))
                    .ok_or_else(|| format!("Cannot resolve path for {}", lib.name))?;
                let p = libs_dir.join(&rel);
                library_jars.push(p.clone());
                lib_tasks.push((art.url.clone(), p, art.sha1.clone(), false));
            }
            if let (Some(natives), Some(classifiers)) = (&lib.natives, &dls.classifiers) {
                if let Some(cls_key) = natives.get(os_name) {
                    let resolved_key = cls_key.replace("${arch}", if cfg!(target_pointer_width = "64") { "64" } else { "32" });
                    if let Some(nat_art) = classifiers.get(&resolved_key) {
                        let rel = nat_art
                            .path
                            .clone()
                            .unwrap_or_else(|| format!("natives/{}-{}.jar", lib.name.replace(':', "_"), resolved_key));
                        let p = libs_dir.join(&rel);
                        lib_tasks.push((nat_art.url.clone(), p, nat_art.sha1.clone(), true));
                    }
                }
            }
        }
    }

    let total_libs = lib_tasks.len().max(1);
    let done_libs = Arc::new(AtomicUsize::new(0));
    let mut native_jars_to_extract = Vec::new();
    for (_, p, _, is_native) in &lib_tasks {
        if *is_native {
            native_jars_to_extract.push(p.clone());
        }
    }

    let results: Vec<Result<(), String>> = stream::iter(lib_tasks)
        .map(|(url, dest, sha1, _)| {
            let client = client.clone();
            let done_libs = done_libs.clone();
            let tx = tx.clone();
            async move {
                download_verified(&client, &url, &dest, sha1.as_deref()).await?;
                let c = done_libs.fetch_add(1, Ordering::Relaxed) + 1;
                if c % 5 == 0 || c == total_libs {
                    let _ = tx.send(UiEvent::Progress {
                        stage: format!("Downloading Libraries ({}/{})...", c, total_libs),
                        fraction: 0.30 + (c as f32 / total_libs as f32) * 0.18,
                        detail: dest.file_name().unwrap_or_default().to_string_lossy().into(),
                    });
                }
                Ok(())
            }
        })
        .buffer_unordered(12)
        .collect()
        .await;

    for r in results {
        r?;
    }

    // Extract legacy natives if present
    for nat_jar in native_jars_to_extract {
        let ndir = natives_dir.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let f = std::fs::File::open(&nat_jar).map_err(|e| e.to_string())?;
            let mut archive = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
            for i in 0..archive.len() {
                let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
                let name = entry.name().to_string();
                if name.starts_with("META-INF") || entry.is_dir() {
                    continue;
                }
                let out_path = ndir.join(Path::new(&name).file_name().unwrap_or_default());
                let mut out_f = std::fs::File::create(out_path).map_err(|e| e.to_string())?;
                std::io::copy(&mut entry, &mut out_f).map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .await
        .map_err(|e| e.to_string())??;
    }

    // 3. Assets
    let assets_dir = mc_dir.join("assets");
    let idx_path = assets_dir
        .join("indexes")
        .join(format!("{}.json", detail.asset_index.id));
    download_verified(client, &detail.asset_index.url, &idx_path, None).await?;
    let idx_raw = tokio::fs::read_to_string(&idx_path)
        .await
        .map_err(|e| e.to_string())?;
    let asset_idx: AssetIndexFile =
        serde_json::from_str(&idx_raw).map_err(|e| format!("Asset index parse failed: {e}"))?;

    let objects_dir = assets_dir.join("objects");
    let all_assets: Vec<(String, PathBuf, String)> = asset_idx
        .objects
        .into_values()
        .map(|obj| {
            let prefix = &obj.hash[..2];
            let url = format!("https://resources.download.minecraft.net/{}/{}", prefix, obj.hash);
            let dest = objects_dir.join(prefix).join(&obj.hash);
            (url, dest, obj.hash)
        })
        .collect();

    let total_assets = all_assets.len().max(1);
    let done_assets = Arc::new(AtomicUsize::new(0));
    let _ = tx.send(UiEvent::Log(format!("Verifying/downloading {} Minecraft assets...", total_assets)));

    let asset_results: Vec<Result<(), String>> = stream::iter(all_assets)
        .map(|(url, dest, hash)| {
            let client = client.clone();
            let done_assets = done_assets.clone();
            let tx = tx.clone();
            async move {
                download_verified(&client, &url, &dest, Some(&hash)).await?;
                let c = done_assets.fetch_add(1, Ordering::Relaxed) + 1;
                if c % 100 == 0 || c == total_assets {
                    let _ = tx.send(UiEvent::Progress {
                        stage: format!("Syncing Game Assets ({}/{})...", c, total_assets),
                        fraction: 0.48 + (c as f32 / total_assets as f32) * 0.25,
                        detail: "resources.download.minecraft.net".into(),
                    });
                }
                Ok(())
            }
        })
        .buffer_unordered(20)
        .collect()
        .await;

    for r in asset_results {
        r?;
    }

    let (reused_count, saved_bytes) = crate::engine::shared_cache::session_stats();
    if reused_count > 0 {
        let mb = saved_bytes as f64 / (1024.0 * 1024.0);
        let _ = tx.send(UiEvent::Log(format!(
            "[Shared Cache] Reused {} local files ({:.1} MB saved via zero-space hardlinks).",
            reused_count, mb
        )));
    }

    Ok(MojangInstallResult {
        version_detail: detail,
        client_jar,
        library_jars,
        natives_dir,
        assets_dir,
    })
}
