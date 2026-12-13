use crate::engine::{fabric, java, mojang, modrinth, servers_dat};
use crate::models::{base_data_dir, LauncherConfig, NodeManifest, UiEvent};
use reqwest::Client;
use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;

pub fn offline_uuid_hex(username: &str) -> String {
    let input = format!("OfflinePlayer:{}", username);
    let mut bytes = md5::compute(input.as_bytes()).0;
    bytes[6] = (bytes[6] & 0x0f) | 0x30; // UUID version 3
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // IETF variant
    hex::encode(bytes)
}

pub fn instance_dir_for(mc_version: &str, use_fabric: bool) -> PathBuf {
    let suffix = if use_fabric { "fabric" } else { "vanilla" };
    base_data_dir()
        .join("instances")
        .join(format!("{}-{}", mc_version, suffix))
}

pub async fn prepare_and_launch(
    client: Client,
    cfg: LauncherConfig,
    manifest: NodeManifest,
    tx: UnboundedSender<UiEvent>,
) -> Result<(), String> {
    let username = cfg.username.trim();
    if username.is_empty() || username.len() > 16 || !username.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("Username must be 1–16 alphanumeric/underscore characters.".into());
    }

    let root = base_data_dir();
    let mc_dir = root.join("minecraft");
    let runtimes_dir = root.join("runtimes");
    let inst_dir = instance_dir_for(&cfg.selected_version, cfg.use_fabric);
    tokio::fs::create_dir_all(&mc_dir).await.map_err(|e| e.to_string())?;
    tokio::fs::create_dir_all(&inst_dir).await.map_err(|e| e.to_string())?;

    // 1. Java
    let java_major = java::required_java_major(&cfg.selected_version);
    let java_bin = java::ensure_java(&client, &runtimes_dir, java_major, &tx).await?;

    // 2. Mojang Minecraft + Libraries + Assets
    let mc_install = mojang::install_minecraft(&client, &mc_dir, &cfg.selected_version, &tx).await?;

    // 3. Fabric Loader (optional)
    let mut main_class = mc_install.version_detail.main_class.clone();
    let mut classpath_jars: Vec<PathBuf> = Vec::new();
    let mut seen_coords: HashSet<String> = HashSet::new();

    if cfg.use_fabric {
        match fabric::install_fabric(&client, &mc_dir, &cfg.selected_version, &tx).await {
            Ok(fab) => {
                main_class = fab.main_class;
                for j in fab.extra_jars {
                    if let Some(name) = j.file_name().map(|s| s.to_string_lossy().to_string()) {
                        seen_coords.insert(name);
                    }
                    classpath_jars.push(j);
                }
            }
            Err(e) => {
                return Err(format!("Fabric install failed: {e}. Uncheck Fabric to run Vanilla."));
            }
        }
    }

    for j in mc_install.library_jars {
        let name = j.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        // Avoid duplicate ASM/Mixin jars when Fabric provides newer ones
        if !seen_coords.contains(&name) {
            classpath_jars.push(j);
        }
    }
    classpath_jars.push(mc_install.client_jar.clone());

    // 4. Optimization + Extra Modrinth Mods
    if cfg.use_fabric {
        let mut mod_slugs: Vec<String> = manifest
            .optimization_mods
            .iter()
            .filter(|m| m.required || cfg.enabled_mods.contains(&m.slug))
            .map(|m| m.slug.clone())
            .collect();
        for extra in &cfg.extra_mods {
            if !mod_slugs.contains(extra) {
                mod_slugs.push(extra.clone());
            }
        }
        if !mod_slugs.is_empty() {
            let mods_dir = inst_dir.join("mods");
            modrinth::install_modrinth_mods(&client, &mods_dir, &cfg.selected_version, &mod_slugs, &tx).await?;
        }
    }

    // 5. Auto-add Banker SMP server entry
    if cfg.auto_add_servers {
        let _ = servers_dat::ensure_servers_dat(&inst_dir, &manifest.servers);
    }

    // 6. Launch Minecraft process
    let _ = tx.send(UiEvent::Progress {
        stage: format!("Launching Minecraft {} as {}...", cfg.selected_version, username),
        fraction: 1.0,
        detail: main_class.clone(),
    });

    let sep = if cfg!(windows) { ";" } else { ":" };
    let cp = classpath_jars
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(sep);

    let mut cmd = Command::new(&java_bin);
    cmd.current_dir(&inst_dir);
    cmd.arg(format!("-Xms512M"));
    cmd.arg(format!("-Xmx{}M", cfg.ram_mb.max(1024)));
    for extra_arg in cfg.jvm_args.split_whitespace() {
        cmd.arg(extra_arg);
    }
    cmd.arg(format!("-Djava.library.path={}", mc_install.natives_dir.display()));
    cmd.arg("-Dminecraft.launcher.brand=GrassLauncher");
    cmd.arg("-Dminecraft.launcher.version=1.0.0");
    cmd.arg("-cp").arg(cp);
    cmd.arg(&main_class);
    cmd.arg("--username").arg(username);
    cmd.arg("--version").arg(&cfg.selected_version);
    cmd.arg("--gameDir").arg(&inst_dir);
    cmd.arg("--assetsDir").arg(&mc_install.assets_dir);
    cmd.arg("--assetIndex").arg(&mc_install.version_detail.asset_index.id);
    cmd.arg("--uuid").arg(offline_uuid_hex(username));
    cmd.arg("--accessToken").arg("0");
    cmd.arg("--userType").arg("legacy");
    cmd.arg("--versionType").arg("Grass Launcher");

    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("Failed spawning Java: {e}"))?;
    let pid = child.id().unwrap_or(0);
    let _ = tx.send(UiEvent::GameStarted(pid));
    let _ = tx.send(UiEvent::Log(format!("Minecraft started (PID {}) as '{}'!", pid, username)));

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

    let status = child.wait().await.ok().and_then(|s| s.code());
    let _ = tx.send(UiEvent::GameExited(status));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{java, mojang, servers_dat};
    use crate::models::ServerEntry;

    #[test]
    fn offline_uuid_matches_mojang_v3() {
        // Standard Notch offline UUID check
        let uuid = offline_uuid_hex("Notch");
        assert_eq!(uuid.len(), 32);
        assert_eq!(&uuid[12..13], "3"); // version 3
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
        let servers = vec![ServerEntry {
            name: "Banker SMP".into(),
            ip: "cheerleader-griffin.tun.ply.gg".into(),
            bedrock: "cheerleader-swoop.tun.ply.gg:5930".into(),
        }];
        servers_dat::ensure_servers_dat(&tmp, &servers).unwrap();
        let bytes = std::fs::read(tmp.join("servers.dat")).unwrap();
        assert_eq!(bytes[0], 10); // root TAG_Compound
        assert!(bytes.windows(b"cheerleader-griffin.tun.ply.gg".len()).any(|w| w == b"cheerleader-griffin.tun.ply.gg"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
