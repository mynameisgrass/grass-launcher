use crate::models::UiEvent;
use futures::StreamExt;
use reqwest::Client;
use std::path::{Path, PathBuf};
use tokio::sync::mpsc::UnboundedSender;

pub fn required_java_major(mc_version: &str) -> u32 {
    if mc_version.starts_with("26.") {
        25
    } else if mc_version.starts_with("1.21") || mc_version.starts_with("1.20.5") || mc_version.starts_with("1.20.6") {
        21
    } else {
        17
    }
}

fn find_java_bin_in_dir(dir: &Path) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "javaw.exe" } else { "java" };
    let direct = dir.join("bin").join(bin_name);
    if direct.exists() {
        return Some(direct);
    }
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let candidate = p.join("bin").join(bin_name);
                if candidate.exists() {
                    return Some(candidate);
                }
                // macOS Contents/Home/bin fallback just in case
                let mac = p.join("Contents/Home/bin").join(bin_name);
                if mac.exists() {
                    return Some(mac);
                }
            }
        }
    }
    None
}

pub async fn ensure_java(
    client: &Client,
    runtimes_dir: &Path,
    major: u32,
    tx: &UnboundedSender<UiEvent>,
) -> Result<PathBuf, String> {
    let target_dir = runtimes_dir.join(format!("jdk-{}", major));
    if let Some(existing) = find_java_bin_in_dir(&target_dir) {
        let _ = tx.send(UiEvent::Log(format!("Using cached Java {} at {}", major, existing.display())));
        return Ok(existing);
    }
    if let Some((src_launcher, shared_java)) = crate::engine::shared_cache::find_reusable_java(major) {
        let _ = tx.send(UiEvent::Log(format!(
            "[Shared Cache] Reusing Java {} from {}: {}",
            major,
            src_launcher,
            shared_java.display()
        )));
        return Ok(shared_java);
    }

    tokio::fs::create_dir_all(&target_dir)
        .await
        .map_err(|e| format!("Failed creating runtime dir: {e}"))?;

    let os = if cfg!(windows) { "windows" } else { "linux" };
    let arch = if cfg!(target_arch = "aarch64") { "aarch64" } else { "x64" };
    let url = format!(
        "https://api.adoptium.net/v3/binary/latest/{}/ga/{}/{}/jre/hotspot/normal/eclipse",
        major, os, arch
    );

    let _ = tx.send(UiEvent::Progress {
        stage: format!("Downloading Java {} (Temurin JRE)...", major),
        fraction: 0.05,
        detail: url.clone(),
    });
    let _ = tx.send(UiEvent::Log(format!("Fetching Adoptium Temurin JRE {}: {}", major, url)));

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Java download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Adoptium returned HTTP {}", resp.status()));
    }

    let total = resp.content_length().unwrap_or(45_000_000);
    let archive_path = runtimes_dir.join(if cfg!(windows) {
        format!("jre-{}.zip", major)
    } else {
        format!("jre-{}.tar.gz", major)
    });

    let mut file = tokio::fs::File::create(&archive_path)
        .await
        .map_err(|e| format!("Failed writing JRE archive: {e}"))?;
    let mut downloaded: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|e| format!("JRE stream error: {e}"))?;
        tokio::io::AsyncWriteExt::write_all(&mut file, &bytes)
            .await
            .map_err(|e| format!("JRE file write error: {e}"))?;
        downloaded += bytes.len() as u64;
        let pct = (downloaded as f32 / total.max(1) as f32).clamp(0.0, 1.0);
        let _ = tx.send(UiEvent::Progress {
            stage: format!("Downloading Java {} ({:.1} / {:.1} MB)", major, downloaded as f64 / 1e6, total as f64 / 1e6),
            fraction: 0.05 + pct * 0.15,
            detail: "Adoptium Temurin JRE".into(),
        });
    }
    drop(file);

    let _ = tx.send(UiEvent::Progress {
        stage: format!("Extracting Java {}...", major),
        fraction: 0.21,
        detail: target_dir.display().to_string(),
    });

    let arch_clone = archive_path.clone();
    let dst_clone = target_dir.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        if cfg!(windows) {
            let f = std::fs::File::open(&arch_clone).map_err(|e| e.to_string())?;
            let mut zip = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
            zip.extract(&dst_clone).map_err(|e| e.to_string())?;
        } else {
            let f = std::fs::File::open(&arch_clone).map_err(|e| e.to_string())?;
            let gz = flate2::read::GzDecoder::new(f);
            let mut tar = tar::Archive::new(gz);
            tar.unpack(&dst_clone).map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_file(&arch_clone);
        Ok(())
    })
    .await
    .map_err(|e| format!("JRE extract join error: {e}"))??;

    find_java_bin_in_dir(&target_dir)
        .ok_or_else(|| format!("Java binary not found after extracting into {}", target_dir.display()))
}
