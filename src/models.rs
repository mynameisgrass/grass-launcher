use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_NODE_URL: &str = "https://cloud1.tailddbdaf.ts.net/proj/grass-launcher/manifest.json";
pub const DEFAULT_AERO_UNSUP_URL: &str = "https://cloud1.tailddbdaf.ts.net/proj/packs/grass-aero/unsup.ini";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeManifest {
    pub launcher_name: String,
    #[serde(default)]
    pub launcher_version: String,
    #[serde(default)]
    pub motd: String,
    #[serde(default)]
    pub servers: Vec<ServerEntry>,
    #[serde(default = "default_version")]
    pub recommended_version: String,
    #[serde(default)]
    pub versions: Vec<VersionOption>,
    #[serde(default)]
    pub optimization_mods: Vec<ModOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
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
    #[serde(default = "default_java_ver")]
    pub java: u32,
    #[serde(default)]
    pub supports_fabric: bool,
}

fn default_java_ver() -> u32 {
    21
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModOption {
    pub slug: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub required: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum AccountKind {
    Offline,
    Microsoft,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MinecraftAccount {
    pub id: String,
    pub username: String,
    pub uuid: String,
    pub kind: AccountKind,
    #[serde(default)]
    pub ms_access_token: Option<String>,
    #[serde(default)]
    pub ms_refresh_token: Option<String>,
    #[serde(default)]
    pub mc_access_token: Option<String>,
    #[serde(default)]
    pub mc_expires_at: Option<u64>,
    #[serde(default)]
    pub skin_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AccountsStore {
    #[serde(default)]
    pub accounts: Vec<MinecraftAccount>,
    #[serde(default)]
    pub active_account_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ModLoader {
    Vanilla,
    Fabric,
    Quilt,
    NeoForge,
    Forge,
}

impl Default for ModLoader {
    fn default() -> Self {
        Self::Fabric
    }
}

impl ModLoader {
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Fabric => "Fabric",
            Self::Quilt => "Quilt",
            Self::NeoForge => "NeoForge",
            Self::Forge => "Forge",
        }
    }

    pub fn modrinth_slug(&self) -> Option<&'static str> {
        match self {
            Self::Vanilla => None,
            Self::Fabric => Some("fabric"),
            Self::Quilt => Some("quilt"),
            Self::NeoForge => Some("neoforge"),
            Self::Forge => Some("forge"),
        }
    }

    pub fn all() -> &'static [ModLoader] {
        &[
            ModLoader::Vanilla,
            ModLoader::Fabric,
            ModLoader::Quilt,
            ModLoader::NeoForge,
            ModLoader::Forge,
        ]
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_group")]
    pub group: String,
    pub mc_version: String,
    #[serde(default)]
    pub loader: ModLoader,
    #[serde(default)]
    pub loader_version: Option<String>,
    #[serde(default = "default_icon_key")]
    pub icon_key: String,
    #[serde(default)]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub java_override: Option<String>,
    #[serde(default)]
    pub ram_mb_override: Option<u32>,
    #[serde(default)]
    pub jvm_args_override: Option<String>,
    #[serde(default)]
    pub play_time_secs: u64,
    #[serde(default)]
    pub last_played_at: Option<u64>,
    #[serde(default)]
    pub modrinth_project_id: Option<String>,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub is_managed_smp: bool,
    #[serde(default)]
    pub unsup_url: Option<String>,
    #[serde(default)]
    pub unsup_flavors: HashMap<String, String>,
}

fn default_group() -> String {
    "Ungrouped".to_string()
}

fn default_icon_key() -> String {
    "grass".to_string()
}

impl InstanceConfig {
    pub fn instance_dir(&self, instances_root: &Path) -> PathBuf {
        instances_root.join(&self.id)
    }

    pub fn minecraft_dir(&self, instances_root: &Path) -> PathBuf {
        self.instance_dir(instances_root).join(".minecraft")
    }
}

#[derive(Debug, Clone)]
pub struct InstalledMod {
    pub file_name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub size_bytes: u64,
    pub mod_name: String,
    pub version: String,
    pub description: String,
    pub icon_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct InstalledAsset {
    pub file_name: String,
    pub path: PathBuf,
    pub enabled: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ScreenshotEntry {
    pub file_name: String,
    pub path: PathBuf,
    pub modified_secs: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct WorldEntry {
    pub folder_name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ModrinthProjectType {
    Mod,
    Modpack,
    ResourcePack,
    Shader,
}

impl ModrinthProjectType {
    pub fn api_value(&self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::Modpack => "modpack",
            Self::ResourcePack => "resourcepack",
            Self::Shader => "shader",
        }
    }

    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Mod => "Mods",
            Self::Modpack => "Modpacks",
            Self::ResourcePack => "Resource Packs",
            Self::Shader => "Shaders",
        }
    }

    pub fn all() -> &'static [ModrinthProjectType] {
        &[
            ModrinthProjectType::Mod,
            ModrinthProjectType::Modpack,
            ModrinthProjectType::ResourcePack,
            ModrinthProjectType::Shader,
        ]
    }
}

#[derive(Debug, Clone)]
pub struct ModSearchResult {
    pub project_id: String,
    pub title: String,
    pub description: String,
    pub author: String,
    pub icon_url: Option<String>,
    pub downloads: u64,
    pub categories: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LauncherConfig {
    #[serde(default = "default_username")]
    pub username: String,
    #[serde(default = "default_version")]
    pub selected_version: String,
    #[serde(default = "default_ram")]
    pub ram_mb: u32,
    #[serde(default = "default_jvm_args")]
    pub jvm_args: String,
    #[serde(default = "default_node_url")]
    pub node_url: String,
    #[serde(default = "default_mods")]
    pub selected_mods: Vec<String>,
    #[serde(default)]
    pub selected_instance_id: Option<String>,
    #[serde(default)]
    pub msa_client_id: String,
    #[serde(default)]
    pub curseforge_api_key: String,
    #[serde(default)]
    pub java_path_override: String,
    #[serde(default)]
    pub close_on_launch: bool,
    #[serde(default = "default_true")]
    pub reuse_other_launchers: bool,
}

fn default_true() -> bool {
    true
}

fn default_username() -> String {
    "GrassPlayer".to_string()
}

fn default_version() -> String {
    "1.21.4".to_string()
}

fn default_ram() -> u32 {
    4096
}

fn default_jvm_args() -> String {
    "-XX:+UseG1GC -XX:+ParallelRefProcEnabled -XX:MaxGCPauseMillis=200".to_string()
}

fn default_node_url() -> String {
    DEFAULT_NODE_URL.to_string()
}

fn default_mods() -> Vec<String> {
    vec![
        "fabric-api".to_string(),
        "sodium".to_string(),
        "lithium".to_string(),
        "ferrite-core".to_string(),
        "entityculling".to_string(),
        "immediatelyfast".to_string(),
        "modmenu".to_string(),
    ]
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            username: default_username(),
            selected_version: default_version(),
            ram_mb: default_ram(),
            jvm_args: default_jvm_args(),
            node_url: default_node_url(),
            selected_mods: default_mods(),
            selected_instance_id: None,
            msa_client_id: String::new(),
            curseforge_api_key: String::new(),
            java_path_override: String::new(),
            close_on_launch: false,
            reuse_other_launchers: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnsupChoiceMeta {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnsupFlavorGroupMeta {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub choices: Vec<UnsupChoiceMeta>,
    #[serde(default)]
    pub default_choice: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnsupPackMeta {
    pub name: String,
    pub version: String,
    pub mc_version: String,
    pub neoforge_version: Option<String>,
    pub mod_count: usize,
    pub flavor_groups: Vec<UnsupFlavorGroupMeta>,
    pub index_hash: String,
}

#[derive(Debug, Clone)]
pub struct UnsupSyncResult {
    pub updated_files: usize,
    pub skipped_files: usize,
    pub removed_files: usize,
    pub meta: UnsupPackMeta,
}

#[derive(Debug, Clone)]
pub enum UiEvent {
    NodeManifestLoaded(NodeManifest, bool),
    InstanceDetailLoaded {
        instance_id: String,
        mods: Vec<InstalledMod>,
        resourcepacks: Vec<InstalledAsset>,
        shaders: Vec<InstalledAsset>,
        screenshots: Vec<ScreenshotEntry>,
        worlds: Vec<WorldEntry>,
        servers: Vec<ServerEntry>,
    },
    ModrinthSearchResults {
        project_type: ModrinthProjectType,
        results: Result<Vec<ModSearchResult>, String>,
    },
    Progress {
        stage: String,
        fraction: f32,
        detail: String,
    },
    Log(String),
    GameStarted {
        instance_id: String,
        pid: u32,
    },
    LaunchFinished {
        instance_id: String,
        played_secs: u64,
        res: Result<(), String>,
    },
    MsaDeviceCode {
        user_code: String,
        verification_uri: String,
        #[allow(dead_code)]
        expires_in: u64,
        message: String,
    },
    MsaLoginFinished(Result<MinecraftAccount, String>),
    PackImportFinished(Result<InstanceConfig, String>),
    PackExportFinished(Result<PathBuf, String>),
    ModInstallFinished(Result<String, String>),
    TextureReady {
        key: String,
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    TextureFailed(String),
    UnsupMetaLoaded {
        instance_id: String,
        res: Result<UnsupPackMeta, String>,
    },
    UnsupSyncFinished {
        instance_id: String,
        res: Result<UnsupSyncResult, String>,
    },
}

pub fn base_data_dir() -> PathBuf {
    if let Some(proj) = directories::ProjectDirs::from("net", "grass", "GrassLauncher") {
        return proj.data_local_dir().to_path_buf();
    }
    PathBuf::from(".grass-launcher")
}

pub fn slugify_id(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "instance".to_string()
    } else {
        trimmed
    }
}
