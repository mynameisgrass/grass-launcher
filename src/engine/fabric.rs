use crate::engine::mojang::{download_verified, maven_coord_to_rel_path};
use crate::models::UiEvent;
use reqwest::Client;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Deserialize)]
struct FabricLoaderEntry {
    loader: FabricLoaderMeta,
}

#[derive(Debug, Deserialize)]
struct FabricLoaderMeta {
    version: String,
    stable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FabricProfile {
    main_class: String,
    libraries: Vec<FabricLib>,
}

#[derive(Debug, Deserialize)]
struct FabricLib {
    name: String,
    url: String,
}

pub struct FabricInstallResult {
    pub main_class: String,
    pub extra_jars: Vec<PathBuf>,
    pub loader_version: String,
}

pub async fn install_fabric(
    client: &Client,
    mc_dir: &Path,
    mc_version: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<FabricInstallResult, String> {
    let _ = tx.send(UiEvent::Progress {
        stage: format!("Fetching Fabric Loader for {}...", mc_version),
        fraction: 0.74,
        detail: "meta.fabricmc.net".into(),
    });

    let list_url = format!("https://meta.fabricmc.net/v2/versions/loader/{}", mc_version);
    let entries: Vec<FabricLoaderEntry> = client
        .get(&list_url)
        .send()
        .await
        .map_err(|e| format!("Fabric meta failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Fabric meta parse failed (MC {} may not have Fabric yet): {e}", mc_version))?;

    let chosen = entries
        .iter()
        .find(|e| e.loader.stable)
        .or_else(|| entries.first())
        .ok_or_else(|| format!("No Fabric loader available for Minecraft {}", mc_version))?;
    let loader_ver = chosen.loader.version.clone();

    let profile_url = format!(
        "https://meta.fabricmc.net/v2/versions/loader/{}/{}/profile/json",
        mc_version, loader_ver
    );
    let profile: FabricProfile = client
        .get(&profile_url)
        .send()
        .await
        .map_err(|e| format!("Fabric profile fetch failed: {e}"))?
        .json()
        .await
        .map_err(|e| format!("Fabric profile parse failed: {e}"))?;

    let libs_dir = mc_dir.join("libraries");
    let mut extra_jars = Vec::new();
    let total = profile.libraries.len().max(1);

    for (idx, lib) in profile.libraries.iter().enumerate() {
        let rel = maven_coord_to_rel_path(&lib.name)
            .ok_or_else(|| format!("Bad Fabric coord: {}", lib.name))?;
        let base_url = if lib.url.ends_with('/') {
            lib.url.clone()
        } else {
            format!("{}/", lib.url)
        };
        let url = format!("{}{}", base_url, rel);
        let dest = libs_dir.join(&rel);
        download_verified(client, &url, &dest, None).await?;
        extra_jars.push(dest);

        let _ = tx.send(UiEvent::Progress {
            stage: format!("Installing Fabric Loader {} ({}/{})", loader_ver, idx + 1, total),
            fraction: 0.75 + ((idx + 1) as f32 / total as f32) * 0.08,
            detail: lib.name.clone(),
        });
    }

    let _ = tx.send(UiEvent::Log(format!("Installed Fabric Loader {} for {}", loader_ver, mc_version)));
    Ok(FabricInstallResult {
        main_class: profile.main_class,
        extra_jars,
        loader_version: loader_ver,
    })
}
