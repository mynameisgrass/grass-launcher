use crate::engine::importers::import_pack_from_file;
use crate::engine::mojang::download_verified;
use crate::models::{InstanceConfig, ModLoader, ModSearchResult, ModrinthProjectType, UiEvent};
use reqwest::Client;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Deserialize)]
struct ModrinthVersion {
    version_number: String,
    files: Vec<ModrinthFile>,
    #[serde(default)]
    dependencies: Vec<ModrinthDep>,
}

#[derive(Debug, Deserialize)]
struct ModrinthDep {
    project_id: Option<String>,
    dependency_type: String,
}

#[derive(Debug, Deserialize)]
struct ModrinthFile {
    url: String,
    filename: String,
    primary: bool,
    hashes: Option<ModrinthHashes>,
}

#[derive(Debug, Deserialize)]
struct ModrinthHashes {
    sha1: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    hits: Vec<SearchHit>,
}

#[derive(Debug, Deserialize)]
struct SearchHit {
    project_id: String,
    title: String,
    description: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    icon_url: Option<String>,
    #[serde(default)]
    downloads: u64,
    #[serde(default)]
    categories: Vec<String>,
}

pub async fn search_projects(
    client: &Client,
    query: &str,
    mc_version: &str,
    loader: Option<ModLoader>,
    project_type: ModrinthProjectType,
) -> Result<Vec<ModSearchResult>, String> {
    let mut facet_groups: Vec<String> = vec![format!("[\"project_type:{}\"]", project_type.api_value())];

    let mc = mc_version.trim();
    if !mc.is_empty() && mc != "All" {
        facet_groups.push(format!("[\"versions:{}\"]", mc));
    }

    if matches!(project_type, ModrinthProjectType::Mod | ModrinthProjectType::Modpack) {
        if let Some(l) = loader {
            if let Some(slug) = l.modrinth_slug() {
                facet_groups.push(format!("[\"categories:{}\"]", slug));
            }
        }
    }

    let facets = format!("[{}]", facet_groups.join(","));
    let resp: SearchResponse = client
        .get("https://api.modrinth.com/v2/search")
        .query(&[
            ("query", query.trim()),
            ("limit", "24"),
            ("facets", facets.as_str()),
            ("index", if query.trim().is_empty() { "downloads" } else { "relevance" }),
        ])
        .send()
        .await
        .map_err(|e| format!("Modrinth search failed: {}", e))?
        .error_for_status()
        .map_err(|e| format!("Modrinth search HTTP error: {}", e))?
        .json()
        .await
        .map_err(|e| format!("Modrinth search parse failed: {}", e))?;

    Ok(resp
        .hits
        .into_iter()
        .map(|h| ModSearchResult {
            project_id: h.project_id,
            title: h.title,
            description: h.description,
            author: h.author,
            icon_url: h.icon_url.filter(|u| !u.is_empty()),
            downloads: h.downloads,
            categories: h.categories,
        })
        .collect())
}

pub async fn install_modrinth_mods(
    client: &Client,
    mods_dir: &Path,
    mc_version: &str,
    loader: ModLoader,
    slugs: &[String],
    tx: &UnboundedSender<UiEvent>,
) -> Result<(), String> {
    let Some(loader_slug) = loader.modrinth_slug() else {
        return Ok(());
    };
    tokio::fs::create_dir_all(mods_dir)
        .await
        .map_err(|e| format!("Create mods dir failed: {}", e))?;

    let total = slugs.len().max(1);
    for (idx, slug) in slugs.iter().enumerate() {
        let _ = tx.send(UiEvent::Progress {
            stage: format!("Syncing Modrinth: {} ({}/{})", slug, idx + 1, total),
            fraction: 0.84 + ((idx + 1) as f32 / total as f32) * 0.13,
            detail: format!("api.modrinth.com ({} / {})", mc_version, loader_slug),
        });

        install_single_mod_recursive(
            client,
            mods_dir,
            slug,
            mc_version,
            Some(loader_slug),
            &mut HashSet::new(),
            0,
            tx,
        )
        .await?;
    }
    Ok(())
}

pub async fn install_browse_project(
    client: &Client,
    project: &ModSearchResult,
    project_type: ModrinthProjectType,
    mc_dir: &Path,
    mc_version: &str,
    loader: ModLoader,
    tx: &UnboundedSender<UiEvent>,
) -> Result<String, String> {
    match project_type {
        ModrinthProjectType::Mod => {
            let mods_dir = mc_dir.join("mods");
            tokio::fs::create_dir_all(&mods_dir)
                .await
                .map_err(|e| e.to_string())?;
            let mut visited = HashSet::new();
            install_single_mod_recursive(
                client,
                &mods_dir,
                &project.project_id,
                mc_version,
                loader.modrinth_slug(),
                &mut visited,
                0,
                tx,
            )
            .await?;
            Ok(format!("Installed mod '{}' (+ required dependencies)", project.title))
        }
        ModrinthProjectType::ResourcePack => {
            let dir = mc_dir.join("resourcepacks");
            tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
            let filename = install_simple_asset(client, &dir, &project.project_id, mc_version, None, tx).await?;
            Ok(format!("Installed resource pack '{}'", filename))
        }
        ModrinthProjectType::Shader => {
            let dir = mc_dir.join("shaderpacks");
            tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
            let filename = install_simple_asset(client, &dir, &project.project_id, mc_version, None, tx).await?;
            Ok(format!("Installed shader pack '{}'", filename))
        }
        ModrinthProjectType::Modpack => {
            Err("Use install_modrinth_modpack for modpack installations.".to_string())
        }
    }
}

pub async fn install_modrinth_modpack(
    client: &Client,
    project: &ModSearchResult,
    instances_root: &Path,
    cf_api_key: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<InstanceConfig, String> {
    let url = format!("https://api.modrinth.com/v2/project/{}/version", project.project_id);
    let versions: Vec<ModrinthVersion> = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Modrinth pack versions failed: {}", e))?
        .error_for_status()
        .map_err(|e| format!("Modrinth pack HTTP error: {}", e))?
        .json()
        .await
        .map_err(|e| format!("Modrinth pack parse failed: {}", e))?;

    let latest = versions
        .into_iter()
        .next()
        .ok_or_else(|| format!("No downloadable versions found for modpack '{}'", project.title))?;
    let file = latest
        .files
        .iter()
        .find(|f| f.primary || f.filename.ends_with(".mrpack"))
        .or_else(|| latest.files.first())
        .ok_or_else(|| "No files in modpack version".to_string())?;

    let temp_dir = instances_root.join(".tmp");
    tokio::fs::create_dir_all(&temp_dir).await.map_err(|e| e.to_string())?;
    let temp_pack = temp_dir.join(&file.filename);
    let sha1 = file.hashes.as_ref().and_then(|h| h.sha1.as_deref());

    let _ = tx.send(UiEvent::Progress {
        stage: format!("Downloading modpack '{}'...", project.title),
        fraction: 0.15,
        detail: file.filename.clone(),
    });
    download_verified(client, &file.url, &temp_pack, sha1).await?;

    let res = import_pack_from_file(
        client,
        &temp_pack,
        instances_root,
        cf_api_key,
        project.icon_url.clone(),
        Some(project.project_id.clone()),
        tx,
    )
    .await;
    let _ = tokio::fs::remove_file(&temp_pack).await;
    res
}

async fn install_simple_asset(
    client: &Client,
    dest_dir: &Path,
    project_id_or_slug: &str,
    mc_version: &str,
    loader_slug: Option<&str>,
    tx: &UnboundedSender<UiEvent>,
) -> Result<String, String> {
    let versions = fetch_project_versions(client, project_id_or_slug, mc_version, loader_slug).await?;
    let latest = versions
        .into_iter()
        .next()
        .ok_or_else(|| format!("No compatible build found for '{}' ({})", project_id_or_slug, mc_version))?;

    let file = latest
        .files
        .iter()
        .find(|f| f.primary)
        .or_else(|| latest.files.first())
        .ok_or_else(|| "Version has no files".to_string())?;

    let dest = dest_dir.join(&file.filename);
    let sha1 = file.hashes.as_ref().and_then(|h| h.sha1.as_deref());
    download_verified(client, &file.url, &dest, sha1).await?;
    let _ = tx.send(UiEvent::Log(format!(
        "[Modrinth] Installed {} ({})",
        file.filename, latest.version_number
    )));
    Ok(file.filename.clone())
}

fn install_single_mod_recursive<'a>(
    client: &'a Client,
    mods_dir: &'a Path,
    project_id_or_slug: &'a str,
    mc_version: &'a str,
    loader_slug: Option<&'a str>,
    visited: &'a mut HashSet<String>,
    depth: u8,
    tx: &'a UnboundedSender<UiEvent>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
    Box::pin(async move {
        if depth > 2 || !visited.insert(project_id_or_slug.to_string()) {
            return Ok(());
        }

        let versions = fetch_project_versions(client, project_id_or_slug, mc_version, loader_slug).await?;
        let Some(latest) = versions.into_iter().next() else {
            let _ = tx.send(UiEvent::Log(format!(
                "[Skip] No {} {} build found for '{}'",
                loader_slug.unwrap_or("vanilla"),
                mc_version,
                project_id_or_slug
            )));
            return Ok(());
        };

        let Some(file) = latest
            .files
            .iter()
            .find(|f| f.primary)
            .or_else(|| latest.files.first())
        else {
            return Ok(());
        };

        let dest = mods_dir.join(&file.filename);
        if !dest.exists() {
            let sha1 = file.hashes.as_ref().and_then(|h| h.sha1.as_deref());
            download_verified(client, &file.url, &dest, sha1).await?;
            let _ = tx.send(UiEvent::Log(format!(
                "[Modrinth] Installed {} ({})",
                file.filename, latest.version_number
            )));
        }

        for dep in &latest.dependencies {
            if dep.dependency_type == "required" {
                if let Some(pid) = &dep.project_id {
                    install_single_mod_recursive(
                        client,
                        mods_dir,
                        pid,
                        mc_version,
                        loader_slug,
                        visited,
                        depth + 1,
                        tx,
                    )
                    .await?;
                }
            }
        }
        Ok(())
    })
}

async fn fetch_project_versions(
    client: &Client,
    project_id_or_slug: &str,
    mc_version: &str,
    loader_slug: Option<&str>,
) -> Result<Vec<ModrinthVersion>, String> {
    let mut url = format!("https://api.modrinth.com/v2/project/{}/version", project_id_or_slug);
    let mut params: Vec<(&str, String)> = Vec::new();
    let mc = mc_version.trim();
    if !mc.is_empty() && mc != "All" {
        params.push(("game_versions", format!("[\"{}\"]", mc)));
    }
    if let Some(ls) = loader_slug {
        params.push(("loaders", format!("[\"{}\"]", ls)));
    }
    if !params.is_empty() {
        url.push('?');
        let qs = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, encode_query_val(v)))
            .collect::<Vec<_>>()
            .join("&");
        url.push_str(&qs);
    }

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Modrinth version fetch for {} failed: {}", project_id_or_slug, e))?;

    if !resp.status().is_success() {
        return Ok(Vec::new());
    }

    resp.json::<Vec<ModrinthVersion>>()
        .await
        .map_err(|e| format!("Parse Modrinth JSON failed: {}", e))
}

fn encode_query_val(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}
