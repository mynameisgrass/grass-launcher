use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;

static REUSE_ENABLED: AtomicBool = AtomicBool::new(true);
static REUSED_FILES: AtomicUsize = AtomicUsize::new(0);
static SAVED_BYTES: AtomicU64 = AtomicU64::new(0);
static DETECTED_CACHE: OnceLock<Vec<DetectedLauncherCache>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct DetectedLauncherCache {
    pub name: &'static str,
    pub root: PathBuf,
    pub has_assets: bool,
    pub has_libraries: bool,
    pub has_versions: bool,
    pub has_java: bool,
}

pub fn set_enabled(enabled: bool) {
    REUSE_ENABLED.store(enabled, Ordering::Relaxed);
}

pub fn is_enabled() -> bool {
    REUSE_ENABLED.load(Ordering::Relaxed)
}

pub fn session_stats() -> (usize, u64) {
    (
        REUSED_FILES.load(Ordering::Relaxed),
        SAVED_BYTES.load(Ordering::Relaxed),
    )
}

fn launcher_candidate_dirs() -> Vec<(&'static str, PathBuf)> {
    let mut candidates: Vec<(&'static str, PathBuf)> = Vec::new();

    #[cfg(target_os = "windows")]
    {
        let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
        let localappdata = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let userprofile = std::env::var_os("USERPROFILE").map(PathBuf::from);

        if let Some(ref ad) = appdata {
            candidates.push(("Official Minecraft", ad.join(".minecraft")));
            candidates.push(("Prism Launcher", ad.join("PrismLauncher")));
            candidates.push(("Modrinth App", ad.join("ModrinthApp").join("meta")));
            candidates.push(("PolyMC", ad.join("PolyMC")));
            candidates.push(("MultiMC", ad.join("MultiMC")));
            candidates.push(("ATLauncher", ad.join("ATLauncher")));
            candidates.push(("GDLauncher", ad.join("gdlauncher_next")));
            candidates.push(("GDLauncher Carbon", ad.join("gdlauncher_carbon")));
            candidates.push(("XMCL", ad.join("xmcl")));
            candidates.push(("SKlauncher", ad.join(".sklauncher")));
            candidates.push(("HMCL", ad.join(".hmcl")));
            candidates.push(("TLauncher", ad.join(".tlauncher").join("legacy").join("Minecraft")));
        }
        if let Some(ref lad) = localappdata {
            candidates.push(("MultiMC", lad.join("MultiMC")));
            candidates.push(("Modrinth App", lad.join("ModrinthApp").join("meta")));
        }
        if let Some(ref up) = userprofile {
            candidates.push(("CurseForge", up.join("curseforge").join("minecraft").join("Install")));
            candidates.push(("HMCL", up.join(".hmcl")));
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let xdg_data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
        let xdg_cfg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")));

        if let Some(ref h) = home {
            candidates.push(("Official Minecraft", h.join(".minecraft")));
            candidates.push(("CurseForge", h.join("curseforge").join("minecraft").join("Install")));
            candidates.push(("CurseForge", h.join("Documents").join("curseforge").join("minecraft").join("Install")));
            candidates.push(("MultiMC", h.join("MultiMC")));
            candidates.push(("SKlauncher", h.join(".sklauncher")));
            candidates.push(("XMCL", h.join(".xmcl")));
            candidates.push(("HMCL", h.join(".hmcl")));
            candidates.push(("TLauncher", h.join(".tlauncher").join("legacy").join("Minecraft")));

            let flatpak = h.join(".var").join("app");
            candidates.push((
                "Prism Launcher (Flatpak)",
                flatpak.join("org.prismlauncher.PrismLauncher").join("data").join("PrismLauncher"),
            ));
            candidates.push((
                "Modrinth App (Flatpak)",
                flatpak.join("com.modrinth.ModrinthApp").join("data").join("ModrinthApp").join("meta"),
            ));
            candidates.push((
                "PolyMC (Flatpak)",
                flatpak.join("org.polymc.PolyMC").join("data").join("PolyMC"),
            ));
            candidates.push((
                "ATLauncher (Flatpak)",
                flatpak.join("com.atlauncher.ATLauncher").join("data").join("ATLauncher"),
            ));
        }

        if let Some(ref data) = xdg_data {
            candidates.push(("Prism Launcher", data.join("PrismLauncher")));
            candidates.push(("Modrinth App", data.join("ModrinthApp").join("meta")));
            candidates.push(("CurseForge", data.join("curseforge").join("minecraft").join("Install")));
            candidates.push(("PolyMC", data.join("PolyMC")));
            candidates.push(("MultiMC", data.join("multimc")));
            candidates.push(("ATLauncher", data.join("atlauncher")));
            candidates.push(("ATLauncher", data.join("ATLauncher")));
            candidates.push(("GDLauncher", data.join("gdlauncher_next")));
            candidates.push(("GDLauncher Carbon", data.join("gdlauncher_carbon")));
            candidates.push(("XMCL", data.join("xmcl")));
            candidates.push(("SKlauncher", data.join("sklauncher")));
        }

        if let Some(ref cfg) = xdg_cfg {
            candidates.push(("Modrinth App", cfg.join("ModrinthApp").join("meta")));
            candidates.push(("GDLauncher", cfg.join("gdlauncher_next")));
        }
    }

    candidates
}

fn dir_non_empty(path: &Path) -> bool {
    std::fs::read_dir(path)
        .map(|mut rd| rd.next().is_some())
        .unwrap_or(false)
}

pub fn detect_launchers_in(candidates: Vec<(&'static str, PathBuf)>) -> Vec<DetectedLauncherCache> {
    let mut found = Vec::new();
    let mut seen_canon = HashSet::new();

    for (name, root) in candidates {
        if !root.is_dir() {
            continue;
        }
        let canon = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        if !seen_canon.insert(canon) {
            continue;
        }

        let has_assets = dir_non_empty(&root.join("assets").join("objects"));
        let has_libraries = dir_non_empty(&root.join("libraries"));
        let has_versions = dir_non_empty(&root.join("versions"));
        let has_java = dir_non_empty(&root.join("java"))
            || dir_non_empty(&root.join("runtime"))
            || dir_non_empty(&root.join("java_versions"));

        if has_assets || has_libraries || has_versions || has_java {
            found.push(DetectedLauncherCache {
                name,
                root,
                has_assets,
                has_libraries,
                has_versions,
                has_java,
            });
        }
    }
    found
}

pub fn detected_launchers() -> &'static [DetectedLauncherCache] {
    DETECTED_CACHE
        .get_or_init(|| detect_launchers_in(launcher_candidate_dirs()))
        .as_slice()
}

pub fn extract_mc_rel_path(dest: &Path) -> Option<PathBuf> {
    let raw = dest.to_string_lossy();
    let comps: Vec<&str> = raw.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
    for (idx, &comp) in comps.iter().enumerate() {
        if comp == "libraries" || comp == "assets" || comp == "versions" {
            let mut rel = PathBuf::new();
            for part in &comps[idx..] {
                rel.push(part);
            }
            return Some(rel);
        }
    }
    None
}

fn candidate_valid(candidate: &Path, expected_sha1: Option<&str>) -> bool {
    let Ok(meta) = std::fs::metadata(candidate) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    if let Some(exp) = expected_sha1 {
        let Ok(bytes) = std::fs::read(candidate) else {
            return false;
        };
        let actual = hex::encode(Sha1::digest(&bytes));
        return actual.eq_ignore_ascii_case(exp);
    }
    // Without SHA1, verify .jar files have valid ZIP magic header (PK\x03\x04)
    if candidate.extension().and_then(|e| e.to_str()) == Some("jar") {
        if let Ok(mut f) = std::fs::File::open(candidate) {
            let mut magic = [0u8; 4];
            if f.read_exact(&mut magic).is_ok() {
                return &magic == b"PK\x03\x04";
            }
        }
        return false;
    }
    true
}

fn link_or_copy(src: &Path, dest: &Path) -> std::io::Result<u64> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if dest.exists() {
        let _ = std::fs::remove_file(dest);
    }
    let size = std::fs::metadata(src)?.len();
    if std::fs::hard_link(src, dest).is_ok() {
        return Ok(size);
    }
    std::fs::copy(src, dest)?;
    Ok(size)
}

/// Attempts to reuse a Mojang/ModLoader artifact (`libraries/...`, `assets/...`, `versions/...`)
/// from another installed Minecraft launcher via zero-space OS hardlink (or local copy across volumes).
pub fn try_reuse_shared_file(dest: &Path, expected_sha1: Option<&str>) -> Option<(&'static str, u64)> {
    if !is_enabled() {
        return None;
    }
    let rel = extract_mc_rel_path(dest)?;
    let is_assets = rel.starts_with("assets");
    let is_libs = rel.starts_with("libraries");
    let is_vers = rel.starts_with("versions");
    for cache in detected_launchers() {
        if (is_assets && !cache.has_assets)
            || (is_libs && !cache.has_libraries)
            || (is_vers && !cache.has_versions)
        {
            continue;
        }
        let candidate = cache.root.join(&rel);
        if candidate_valid(&candidate, expected_sha1) {
            if let Ok(bytes) = link_or_copy(&candidate, dest) {
                REUSED_FILES.fetch_add(1, Ordering::Relaxed);
                SAVED_BYTES.fetch_add(bytes, Ordering::Relaxed);
                return Some((cache.name, bytes));
            }
        }
    }
    None
}

/// Searches pre-installed NeoForge / Forge version profiles (`versions/<id>/<id>.json`)
/// in other launchers and mirrors the JSON + existing libraries into `mc_shared_dir`.
pub fn try_reuse_version_profile(mc_shared_dir: &Path, version_id: &str) -> Option<&'static str> {
    if !is_enabled() {
        return None;
    }
    let rel_json = Path::new("versions")
        .join(version_id)
        .join(format!("{}.json", version_id));
    for cache in detected_launchers() {
        if !cache.has_versions {
            continue;
        }
        let src_json = cache.root.join(&rel_json);
        if !src_json.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&src_json) else {
            continue;
        };
        let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(libs) = parsed.get("libraries").and_then(|v| v.as_array()) else {
            continue;
        };
        // Ensure core loader libraries referenced by path exist before skipping installer
        let mut all_present = true;
        let mut copy_pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
        for lib in libs {
            if let Some(p_str) = lib
                .get("downloads")
                .and_then(|d| d.get("artifact"))
                .and_then(|a| a.get("path"))
                .and_then(|p| p.as_str())
            {
                let src_lib = cache.root.join("libraries").join(p_str);
                let dst_lib = mc_shared_dir.join("libraries").join(p_str);
                if src_lib.is_file() {
                    copy_pairs.push((src_lib, dst_lib));
                } else if !dst_lib.is_file() {
                    all_present = false;
                    break;
                }
            }
        }
        if !all_present {
            continue;
        }
        let dst_json = mc_shared_dir.join(&rel_json);
        if link_or_copy(&src_json, &dst_json).is_err() {
            continue;
        }
        for (src_lib, dst_lib) in copy_pairs {
            if !dst_lib.exists() {
                if let Ok(bytes) = link_or_copy(&src_lib, &dst_lib) {
                    REUSED_FILES.fetch_add(1, Ordering::Relaxed);
                    SAVED_BYTES.fetch_add(bytes, Ordering::Relaxed);
                }
            }
        }
        return Some(cache.name);
    }
    None
}

fn parse_java_major(java_bin: &Path) -> Option<u32> {
    let out = std::process::Command::new(java_bin).arg("-version").output().ok()?;
    let txt = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    for line in txt.lines() {
        if let Some(q1) = line.find('"') {
            if let Some(q2) = line[q1 + 1..].find('"') {
                let ver = &line[q1 + 1..q1 + 1 + q2];
                if let Some(rest) = ver.strip_prefix("1.") {
                    return rest.split('.').next()?.parse().ok();
                }
                return ver.split(['.', '_', '+', '-']).next()?.parse().ok();
            }
        }
    }
    None
}

fn collect_java_bins_under(root: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 || !root.is_dir() {
        return;
    }
    let bin_name = if cfg!(windows) { "javaw.exe" } else { "java" };
    let direct = root.join("bin").join(bin_name);
    if direct.is_file() {
        out.push(direct);
        return;
    }
    if let Ok(rd) = std::fs::read_dir(root) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_java_bins_under(&p, max_depth - 1, out);
            }
        }
    }
}

/// Looks for an already-installed Java runtime of the requested `major` version
/// across detected Minecraft launchers (`PrismLauncher/java`, `CurseForge/Install/runtime`,
/// `ModrinthApp/meta/java_versions`, `.minecraft/runtime`) and standard OS JDK paths.
pub fn find_reusable_java(major: u32) -> Option<(String, PathBuf)> {
    if !is_enabled() {
        return None;
    }

    let mut search_roots: Vec<(String, PathBuf)> = Vec::new();
    for cache in detected_launchers() {
        if !cache.has_java {
            continue;
        }
        for sub in ["java", "runtime", "java_versions"] {
            let p = cache.root.join(sub);
            if p.is_dir() {
                search_roots.push((cache.name.to_string(), p));
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        search_roots.push(("System JVM".to_string(), PathBuf::from("/usr/lib/jvm")));
    }
    #[cfg(target_os = "windows")]
    {
        for base in [r"C:\Program Files\Eclipse Adoptium", r"C:\Program Files\Java", r"C:\Program Files\Microsoft"] {
            search_roots.push(("System JVM".to_string(), PathBuf::from(base)));
        }
    }

    for (source_label, root) in search_roots {
        let mut bins = Vec::new();
        collect_java_bins_under(&root, 4, &mut bins);
        for bin in bins {
            if parse_java_major(&bin) == Some(major) {
                return Some((source_label, bin));
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_standard_minecraft_relative_paths() {
        let p = PathBuf::from("/home/u/.local/share/grasslauncher/minecraft/assets/objects/ab/abcdef01");
        assert_eq!(
            extract_mc_rel_path(&p),
            Some(PathBuf::from("assets/objects/ab/abcdef01"))
        );

        let p2 = PathBuf::from(r"C:\Users\u\GrassLauncher\minecraft\libraries\com\mojang\brigadier\1.3.10\brigadier-1.3.10.jar");
        let rel = extract_mc_rel_path(&p2).unwrap();
        assert!(rel.starts_with("libraries"));
        assert!(rel.ends_with("brigadier-1.3.10.jar"));
    }

    #[test]
    fn hardlinks_and_reuses_valid_asset_from_detected_launcher() {
        let base = std::env::temp_dir().join(format!("grass_shared_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let prism = base.join("PrismLauncher");
        let asset_rel = Path::new("assets/objects/2c/2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c");
        let src = prism.join(asset_rel);
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        // "hello" SHA1 = aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d
        std::fs::write(&src, b"hello").unwrap();

        let detected = detect_launchers_in(vec![
            ("Prism Launcher", prism.clone()),
            ("Missing Launcher", base.join("Nope")),
        ]);
        assert_eq!(detected.len(), 1);
        assert!(detected[0].has_assets);

        let dest = base.join("grasslauncher/minecraft").join(asset_rel);
        let sha1 = "aaf4c61ddcc5e8a2dabede0f3b482cd9aea9434d";
        assert!(candidate_valid(&src, Some(sha1)));
        assert!(!candidate_valid(&src, Some("0000000000000000000000000000000000000000")));

        link_or_copy(&src, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&base);
    }
}
