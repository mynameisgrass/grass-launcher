use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

pub const DEFAULT_NODE_URL: &str = "https://cloud1.tailddbdaf.ts.net/proj/grass-launcher/manifest.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeManifest {
    pub launcher_name: String,
    pub launcher_version: String,
    pub motd: String,
    pub servers: Vec<ServerEntry>,
    pub recommended_version: String,
    pub versions: Vec<VersionOption>,
    pub optimization_mods: Vec<ModOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerEntry {
    pub name: String,
    pub ip: String,
    #[serde(default)]
    pub bedrock: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionOption {
    pub id: String,
    pub label: String,
    pub java: u32,
    pub supports_fabric: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModOption {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub default: bool,
    pub required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherConfig {
    pub username: String,
    pub selected_version: String,
    pub use_fabric: bool,
    pub ram_mb: u32,
    pub jvm_args: String,
    pub enabled_mods: HashSet<String>,
    pub extra_mods: Vec<String>,
    pub auto_add_servers: bool,
    pub close_on_launch: bool,
    pub node_url: String,
}

impl Default for LauncherConfig {
    fn default() -> Self {
        let mut enabled_mods = HashSet::new();
        for slug in [
            "fabric-api",
            "sodium",
            "lithium",
            "ferrite-core",
            "entityculling",
            "immediatelyfast",
            "modmenu",
        ] {
            enabled_mods.insert(slug.to_string());
        }
        Self {
            username: "GrassPlayer".to_string(),
            selected_version: "1.21.4".to_string(),
            use_fabric: true,
            ram_mb: 3072,
            jvm_args: "-XX:+UseG1GC -XX:+UnlockExperimentalVMOptions".to_string(),
            enabled_mods,
            extra_mods: Vec::new(),
            auto_add_servers: true,
            close_on_launch: false,
            node_url: DEFAULT_NODE_URL.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ModSearchResult {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub downloads: u64,
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    ManifestLoaded(NodeManifest, bool),
    Progress {
        stage: String,
        fraction: f32,
        detail: String,
    },
    Log(String),
    SearchResults(Result<Vec<ModSearchResult>, String>),
    GameStarted(u32),
    GameExited(Option<i32>),
    LaunchFailed(String),
}

pub fn base_data_dir() -> PathBuf {
    if let Some(proj) = directories::ProjectDirs::from("com", "grass", "GrassLauncher") {
        proj.data_local_dir().to_path_buf()
    } else {
        PathBuf::from("./grass-launcher-data")
    }
}
