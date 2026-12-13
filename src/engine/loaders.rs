use crate::engine::mojang::{download_verified, maven_coord_to_rel_path};
use crate::models::{ModLoader, UiEvent};
use reqwest::Client;
use serde::Deserialize;
use std::path::{Path, PathBuf};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

pub struct LoaderInstallResult {
    pub main_class: Option<String>,
    pub extra_jars: Vec<PathBuf>,
    pub extra_jvm_args: Vec<String>,
    pub extra_game_args: Vec<String>,
    pub loader_version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MetaLoaderEntry {
    loader: MetaLoaderInfo,
}

#[derive(Debug, Deserialize)]
struct MetaLoaderInfo {
    version: String,
    #[serde(default)]
    stable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetaProfile {
    main_class: String,
    libraries: Vec<MetaLib>,
}

#[derive(Debug, Deserialize)]
struct MetaLib {
    name: String,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct NeoForgeVersionsResp {
    versions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ForgePromosResp {
    promos: std::collections::HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChildVersionJson {
    main_class: Option<String>,
    #[serde(default)]
    libraries: Vec<ChildLibrary>,
    #[serde(default)]
    arguments: Option<ChildArguments>,
    #[serde(default)]
    minecraft_arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChildLibrary {
    #[serde(default)]
    name: String,
    #[serde(default)]
    downloads: Option<ChildLibDownloads>,
}

#[derive(Debug, Deserialize)]
struct ChildLibDownloads {
    artifact: Option<ChildArtifact>,
}

#[derive(Debug, Deserialize)]
struct ChildArtifact {
    path: String,
}

#[derive(Debug, Deserialize)]
struct ChildArguments {
    #[serde(default)]
    game: Vec<serde_json::Value>,
    #[serde(default)]
    jvm: Vec<serde_json::Value>,
}

pub async fn install_loader(
    client: &Client,
    mc_dir: &Path,
    mc_version: &str,
    loader: ModLoader,
    preferred_loader_version: Option<&str>,
    java_bin: &Path,
    tx: &UnboundedSender<UiEvent>,
) -> Result<LoaderInstallResult, String> {
    match loader {
        ModLoader::Vanilla => Ok(LoaderInstallResult {
            main_class: None,
            extra_jars: Vec::new(),
            extra_jvm_args: Vec::new(),
            extra_game_args: Vec::new(),
            loader_version: None,
        }),
        ModLoader::Fabric => {
            install_fabric_or_quilt(
                client,
                mc_dir,
                mc_version,
                preferred_loader_version,
                "Fabric",
                "https://meta.fabricmc.net/v2",
                "https://maven.fabricmc.net/",
                tx,
            )
            .await
        }
        ModLoader::Quilt => {
            install_fabric_or_quilt(
                client,
                mc_dir,
                mc_version,
                preferred_loader_version,
                "Quilt",
                "https://meta.quiltmc.org/v3",
                "https://maven.quiltmc.org/repository/release/",
                tx,
            )
            .await
        }
        ModLoader::NeoForge => {
            install_neoforge(client, mc_dir, mc_version, preferred_loader_version, java_bin, tx).await
        }
        ModLoader::Forge => {
            install_forge(client, mc_dir, mc_version, preferred_loader_version, java_bin, tx).await
        }
    }
}

async fn install_fabric_or_quilt(
    client: &Client,
    mc_dir: &Path,
    mc_version: &str,
    preferred: Option<&str>,
    label: &str,
    meta_base: &str,
    default_maven: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<LoaderInstallResult, String> {
    let _ = tx.send(UiEvent::Progress {
        stage: format!("Fetching {} Loader for {}...", label, mc_version),
        fraction: 0.74,
        detail: meta_base.to_string(),
    });

    let loader_ver = if let Some(pref) = preferred.filter(|s| !s.trim().is_empty()) {
        pref.trim().to_string()
    } else {
        let list_url = format!("{}/versions/loader/{}", meta_base, mc_version);
        let entries: Vec<MetaLoaderEntry> = client
            .get(&list_url)
            .send()
            .await
            .map_err(|e| format!("{} meta failed: {}", label, e))?
            .json()
            .await
            .map_err(|e| format!("{} meta parse failed (MC {} may not be supported): {}", label, mc_version, e))?;

        let chosen = entries
            .iter()
            .find(|e| e.loader.stable)
            .or_else(|| entries.first())
            .ok_or_else(|| format!("No {} loader available for Minecraft {}", label, mc_version))?;
        chosen.loader.version.clone()
    };

    let profile_url = format!(
        "{}/versions/loader/{}/{}/profile/json",
        meta_base, mc_version, loader_ver
    );
    let profile: MetaProfile = client
        .get(&profile_url)
        .send()
        .await
        .map_err(|e| format!("{} profile fetch failed: {}", label, e))?
        .json()
        .await
        .map_err(|e| format!("{} profile parse failed: {}", label, e))?;

    let libs_dir = mc_dir.join("libraries");
    let mut extra_jars = Vec::new();
    let total = profile.libraries.len().max(1);

    for (idx, lib) in profile.libraries.iter().enumerate() {
        let rel = maven_coord_to_rel_path(&lib.name)
            .ok_or_else(|| format!("Bad {} coord: {}", label, lib.name))?;
        let base_url = lib.url.as_deref().unwrap_or(default_maven);
        let base = if base_url.ends_with('/') {
            base_url.to_string()
        } else {
            format!("{}/", base_url)
        };
        let url = format!("{}{}", base, rel);
        let dest = libs_dir.join(&rel);
        download_verified(client, &url, &dest, None).await?;
        extra_jars.push(dest);

        if idx % 3 == 0 || idx + 1 == total {
            let _ = tx.send(UiEvent::Progress {
                stage: format!("Downloading {} libraries...", label),
                fraction: 0.75 + 0.08 * ((idx + 1) as f32 / total as f32),
                detail: format!("{}/{}", idx + 1, total),
            });
        }
    }

    let _ = tx.send(UiEvent::Log(format!(
        "[{}] Ready {} {} for Minecraft {}",
        label, label, loader_ver, mc_version
    )));

    Ok(LoaderInstallResult {
        main_class: Some(profile.main_class),
        extra_jars,
        extra_jvm_args: Vec::new(),
        extra_game_args: Vec::new(),
        loader_version: Some(loader_ver),
    })
}

pub fn neoforge_prefix_for_mc(mc_version: &str) -> String {
    if let Some(rest) = mc_version.strip_prefix("1.") {
        // 1.21.4 -> 21.4. ; 1.21 -> 21.0.
        if rest.contains('.') {
            format!("{}.", rest)
        } else {
            format!("{}.0.", rest)
        }
    } else {
        format!("{}.", mc_version)
    }
}

async fn install_neoforge(
    client: &Client,
    mc_dir: &Path,
    mc_version: &str,
    preferred: Option<&str>,
    java_bin: &Path,
    tx: &UnboundedSender<UiEvent>,
) -> Result<LoaderInstallResult, String> {
    let nf_ver = if let Some(pref) = preferred.filter(|s| !s.trim().is_empty()) {
        pref.trim().to_string()
    } else {
        let resp: NeoForgeVersionsResp = client
            .get("https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge")
            .send()
            .await
            .map_err(|e| format!("NeoForge version list failed: {}", e))?
            .json()
            .await
            .map_err(|e| format!("NeoForge version JSON failed: {}", e))?;

        let prefix = neoforge_prefix_for_mc(mc_version);
        let matching: Vec<&String> = resp
            .versions
            .iter()
            .filter(|v| v.starts_with(&prefix))
            .collect();
        matching
            .iter()
            .rev()
            .find(|v| !v.contains("beta"))
            .or_else(|| matching.last())
            .map(|s| (*s).clone())
            .ok_or_else(|| format!("No NeoForge release found matching MC {}", mc_version))?
    };

    let version_id = format!("neoforge-{}", nf_ver);
    let profile_path = mc_dir
        .join("versions")
        .join(&version_id)
        .join(format!("{}.json", version_id));

    if !profile_path.exists() {
        if let Some(src_name) = crate::engine::shared_cache::try_reuse_version_profile(mc_dir, &version_id) {
            let _ = tx.send(UiEvent::Log(format!(
                "[Shared Cache] Reused pre-installed NeoForge {} from {}.",
                nf_ver, src_name
            )));
        } else {
            let installer_url = format!(
                "https://maven.neoforged.net/releases/net/neoforged/neoforge/{}/neoforge-{}-installer.jar",
                nf_ver, nf_ver
            );
            let installer_jar = mc_dir.join("cache").join(format!("neoforge-{}-installer.jar", nf_ver));
            let _ = tx.send(UiEvent::Progress {
                stage: format!("Downloading NeoForge {} installer...", nf_ver),
                fraction: 0.74,
                detail: "maven.neoforged.net".into(),
            });
            download_verified(client, &installer_url, &installer_jar, None).await?;
            run_installer_cli(mc_dir, java_bin, &installer_jar, "NeoForge", tx).await?;
        }
    }

    load_child_version_profile(mc_dir, &profile_path, &version_id, Some(nf_ver))
}

async fn install_forge(
    client: &Client,
    mc_dir: &Path,
    mc_version: &str,
    preferred: Option<&str>,
    java_bin: &Path,
    tx: &UnboundedSender<UiEvent>,
) -> Result<LoaderInstallResult, String> {
    let forge_ver = if let Some(pref) = preferred.filter(|s| !s.trim().is_empty()) {
        pref.trim().to_string()
    } else {
        let promos: ForgePromosResp = client
            .get("https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json")
            .send()
            .await
            .map_err(|e| format!("Forge promotions failed: {}", e))?
            .json()
            .await
            .map_err(|e| format!("Forge promotions parse failed: {}", e))?;

        promos
            .promos
            .get(&format!("{}-recommended", mc_version))
            .or_else(|| promos.promos.get(&format!("{}-latest", mc_version)))
            .cloned()
            .ok_or_else(|| format!("No Forge build found for Minecraft {}", mc_version))?
    };

    let version_id = format!("{}-forge-{}", mc_version, forge_ver);
    let profile_path = mc_dir
        .join("versions")
        .join(&version_id)
        .join(format!("{}.json", version_id));

    if !profile_path.exists() {
        if let Some(src_name) = crate::engine::shared_cache::try_reuse_version_profile(mc_dir, &version_id) {
            let _ = tx.send(UiEvent::Log(format!(
                "[Shared Cache] Reused pre-installed Forge {} from {}.",
                forge_ver, src_name
            )));
        } else {
            let full = format!("{}-{}", mc_version, forge_ver);
            let installer_url = format!(
                "https://maven.minecraftforge.net/net/minecraftforge/forge/{}/forge-{}-installer.jar",
                full, full
            );
            let installer_jar = mc_dir.join("cache").join(format!("forge-{}-installer.jar", full));
            let _ = tx.send(UiEvent::Progress {
                stage: format!("Downloading Forge {} installer...", full),
                fraction: 0.74,
                detail: "maven.minecraftforge.net".into(),
            });
            download_verified(client, &installer_url, &installer_jar, None).await?;
            run_installer_cli(mc_dir, java_bin, &installer_jar, "Forge", tx).await?;
        }
    }

    load_child_version_profile(mc_dir, &profile_path, &version_id, Some(forge_ver))
}

async fn run_installer_cli(
    mc_dir: &Path,
    java_bin: &Path,
    installer_jar: &Path,
    label: &str,
    tx: &UnboundedSender<UiEvent>,
) -> Result<(), String> {
    let profiles_file = mc_dir.join("launcher_profiles.json");
    if !profiles_file.exists() {
        let _ = tokio::fs::write(&profiles_file, r#"{"profiles":{}}"#).await;
    }

    let _ = tx.send(UiEvent::Progress {
        stage: format!("Running {} installer (this may take 20-60s)...", label),
        fraction: 0.80,
        detail: "Building patched client jars...".into(),
    });
    let _ = tx.send(UiEvent::Log(format!(
        "[{}] Running {} installer...",
        label,
        installer_jar.display()
    )));

    let output = Command::new(java_bin)
        .arg("-jar")
        .arg(installer_jar)
        .arg("--installClient")
        .arg(mc_dir)
        .output()
        .await
        .map_err(|e| format!("Failed to spawn {} installer: {}", label, e))?;

    if !output.status.success() {
        let err_tail = String::from_utf8_lossy(&output.stderr);
        let out_tail = String::from_utf8_lossy(&output.stdout);
        return Err(format!(
            "{} installer failed ({}): {} {}",
            label,
            output.status,
            out_tail.chars().rev().take(400).collect::<String>().chars().rev().collect::<String>(),
            err_tail.chars().rev().take(400).collect::<String>().chars().rev().collect::<String>(),
        ));
    }
    Ok(())
}

fn load_child_version_profile(
    mc_dir: &Path,
    profile_path: &Path,
    version_id: &str,
    loader_version: Option<String>,
) -> Result<LoaderInstallResult, String> {
    let raw = std::fs::read_to_string(profile_path)
        .map_err(|e| format!("Missing loader profile {}: {}", profile_path.display(), e))?;
    let child: ChildVersionJson = serde_json::from_str(&raw)
        .map_err(|e| format!("Invalid loader profile JSON: {}", e))?;

    let libs_dir = mc_dir.join("libraries");
    let mut extra_jars = Vec::new();
    for lib in &child.libraries {
        if let Some(rel) = lib
            .downloads
            .as_ref()
            .and_then(|d| d.artifact.as_ref())
            .map(|a| a.path.clone())
            .or_else(|| maven_coord_to_rel_path(&lib.name))
        {
            let jar_path = libs_dir.join(rel);
            if jar_path.exists() {
                extra_jars.push(jar_path);
            }
        }
    }

    let sep = if cfg!(windows) { ";" } else { ":" };
    let libs_str = libs_dir.to_string_lossy().to_string();
    let natives_str = mc_dir.join("natives").to_string_lossy().to_string();
    let replace_vars = |s: &str| -> String {
        s.replace("${library_directory}", &libs_str)
            .replace("${natives_directory}", &natives_str)
            .replace("${launcher_name}", "GrassLauncher")
            .replace("${launcher_version}", "2.0.0")
            .replace("${classpath_separator}", sep)
            .replace("${version_name}", version_id)
    };

    let mut extra_jvm_args = Vec::new();
    let mut extra_game_args = Vec::new();

    if let Some(args) = &child.arguments {
        for item in &args.jvm {
            if let Some(s) = item.as_str() {
                extra_jvm_args.push(replace_vars(s));
            }
        }
        for item in &args.game {
            if let Some(s) = item.as_str() {
                extra_game_args.push(replace_vars(s));
            }
        }
    } else if let Some(mc_args) = &child.minecraft_arguments {
        for part in mc_args.split_whitespace() {
            extra_game_args.push(replace_vars(part));
        }
    }

    Ok(LoaderInstallResult {
        main_class: child.main_class,
        extra_jars,
        extra_jvm_args,
        extra_game_args,
        loader_version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neoforge_prefix_mapping() {
        assert_eq!(neoforge_prefix_for_mc("1.21.4"), "21.4.");
        assert_eq!(neoforge_prefix_for_mc("1.21"), "21.0.");
        assert_eq!(neoforge_prefix_for_mc("1.20.4"), "20.4.");
        assert_eq!(neoforge_prefix_for_mc("26.1"), "26.1.");
    }
}
