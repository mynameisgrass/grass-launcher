use crate::models::{ModOption, NodeManifest, ServerEntry, VersionOption, DEFAULT_NODE_URL};
use reqwest::Client;
use std::time::Duration;

pub fn fallback_manifest() -> NodeManifest {
    NodeManifest {
        launcher_name: "Grass Launcher".into(),
        launcher_version: "1.0.0".into(),
        motd: "Banker SMP — Economy, Auction House, Orders, Loans & Companies".into(),
        servers: vec![
            ServerEntry {
                name: "Banker SMP (Playit Public)".into(),
                ip: "cheerleader-griffin.tun.ply.gg".into(),
                bedrock: "cheerleader-swoop.tun.ply.gg:5930".into(),
            },
            ServerEntry {
                name: "Banker SMP (Tailnet Direct)".into(),
                ip: "100.92.7.5:25565".into(),
                bedrock: "100.92.7.5:19132".into(),
            },
        ],
        recommended_version: "1.21.4".into(),
        versions: vec![
            VersionOption { id: "1.21.4".into(), label: "1.21.4 (Recommended — Best Mod Support)".into(), java: 21, supports_fabric: true },
            VersionOption { id: "1.21.1".into(), label: "1.21.1 (Classic Optimization Pack)".into(), java: 21, supports_fabric: true },
            VersionOption { id: "1.21.5".into(), label: "1.21.5".into(), java: 21, supports_fabric: true },
            VersionOption { id: "1.21.8".into(), label: "1.21.8".into(), java: 21, supports_fabric: true },
            VersionOption { id: "1.21.11".into(), label: "1.21.11".into(), java: 21, supports_fabric: true },
            VersionOption { id: "26.2".into(), label: "26.2 (Native Server Version)".into(), java: 25, supports_fabric: true },
        ],
        optimization_mods: vec![
            ModOption { slug: "fabric-api".into(), name: "Fabric API".into(), description: "Required core library for Fabric mods".into(), default: true, required: true },
            ModOption { slug: "sodium".into(), name: "Sodium".into(), description: "Massive FPS & rendering optimization".into(), default: true, required: false },
            ModOption { slug: "lithium".into(), name: "Lithium".into(), description: "General game physics & tick optimization".into(), default: true, required: false },
            ModOption { slug: "ferrite-core".into(), name: "FerriteCore".into(), description: "Reduces client RAM usage by ~40%".into(), default: true, required: false },
            ModOption { slug: "entityculling".into(), name: "Entity Culling".into(), description: "Skips rendering hidden entities".into(), default: true, required: false },
            ModOption { slug: "immediatelyfast".into(), name: "ImmediatelyFast".into(), description: "Speeds up GUI, entities & HUD rendering".into(), default: true, required: false },
            ModOption { slug: "modmenu".into(), name: "Mod Menu".into(), description: "Clean in-game mod config list".into(), default: true, required: false },
        ],
    }
}

pub async fn fetch_manifest(client: &Client, url: &str) -> (NodeManifest, bool) {
    let target = if url.trim().is_empty() { DEFAULT_NODE_URL } else { url.trim() };
    let res = client
        .get(target)
        .timeout(Duration::from_secs(6))
        .send()
        .await;
    if let Ok(resp) = res {
        if resp.status().is_success() {
            if let Ok(m) = resp.json::<NodeManifest>().await {
                return (m, true);
            }
        }
    }
    (fallback_manifest(), false)
}
