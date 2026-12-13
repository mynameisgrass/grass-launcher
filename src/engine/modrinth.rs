use crate::engine::mojang::download_verified;
use crate::models::{ModSearchResult, UiEvent};
use reqwest::Client;
use serde::Deserialize;
use std::path::Path;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Deserialize)]
struct ModrinthVersion {
    version_number: String,
    files: Vec<ModrinthFile>,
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
    slug: String,
    title: String,
    description: String,
    downloads: u64,
}

pub async fn install_modrinth_mods(
    client: &Client,
    mods_dir: &Path,
    mc_version: &str,
    slugs: &[String],
    tx: &UnboundedSender<UiEvent>,
) -> Result<(), String> {
    tokio::fs::create_dir_all(mods_dir)
        .await
        .map_err(|e| format!("Create mods dir failed: {e}"))?;

    let total = slugs.len().max(1);
    for (idx, slug) in slugs.iter().enumerate() {
        let _ = tx.send(UiEvent::Progress {
            stage: format!("Syncing Modrinth: {} ({}/{})", slug, idx + 1, total),
            fraction: 0.84 + ((idx + 1) as f32 / total as f32) * 0.13,
            detail: format!("api.modrinth.com ({})", mc_version),
        });

        let url = format!(
            "https://api.modrinth.com/v2/project/{}/version?game_versions=%5B%22{}%22%5D&loaders=%5B%22fabric%22%5D",
            slug, mc_version
        );
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("Modrinth request for {} failed: {e}", slug))?;

        if !resp.status().is_success() {
            let _ = tx.send(UiEvent::Log(format!("[Warn] Modrinth returned {} for {}", resp.status(), slug)));
            continue;
        }

        let versions: Vec<ModrinthVersion> = resp
            .json()
            .await
            .map_err(|e| format!("Parse Modrinth JSON for {} failed: {e}", slug))?;

        let Some(latest) = versions.into_iter().next() else {
            let _ = tx.send(UiEvent::Log(format!("[Skip] No Fabric {} build found for '{}'", mc_version, slug)));
            continue;
        };

        let Some(file) = latest
            .files
            .iter()
            .find(|f| f.primary)
            .or_else(|| latest.files.first())
        else {
            continue;
        };

        // Remove older jar versions matching same slug prefix so updates don't duplicate mods
        if let Ok(mut rd) = tokio::fs::read_dir(mods_dir).await {
            while let Ok(Some(entry)) = rd.next_entry().await {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                let slug_norm = slug.replace('-', "");
                let name_norm = name.replace('-', "");
                if name.ends_with(".jar")
                    && name != file.filename.to_lowercase()
                    && (name_norm.starts_with(&slug_norm) || name.contains(&format!("{}-", slug)))
                {
                    let _ = tokio::fs::remove_file(entry.path()).await;
                }
            }
        }

        let dest = mods_dir.join(&file.filename);
        let sha1 = file.hashes.as_ref().and_then(|h| h.sha1.as_deref());
        download_verified(client, &file.url, &dest, sha1).await?;
        let _ = tx.send(UiEvent::Log(format!("Installed {} ({})", file.filename, latest.version_number)));
    }
    Ok(())
}

pub async fn search_mods(client: &Client, query: &str, mc_version: &str) -> Result<Vec<ModSearchResult>, String> {
    let url = format!(
        "https://api.modrinth.com/v2/search?query={}&limit=12&facets=%5B%5B%22categories%3Afabric%22%5D%2C%5B%22versions%3A{}%22%5D%2C%5B%22project_type%3Amod%22%5D%5D",
        query.trim().replace(' ', "+"),
        mc_version
    );
    let resp: SearchResponse = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Modrinth search failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Modrinth search parse failed: {e}"))?;

    Ok(resp
        .hits
        .into_iter()
        .map(|h| ModSearchResult {
            slug: h.slug,
            title: h.title,
            description: h.description,
            downloads: h.downloads,
        })
        .collect())
}
