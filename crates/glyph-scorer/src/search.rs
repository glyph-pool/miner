//! Shared-library discovery: explicit paths, the executable directory and the
//! XDG cache fallback.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Library file name for a platform: `.so` on Linux, `.dll` on Windows.
///
/// `platform` accepts the Node-style `linux`/`win32` names as well as Rust's
/// `std::env::consts::OS` values (`linux`, `windows`).
pub fn scorer_library_file_name(platform: &str) -> Option<&'static str> {
    match platform {
        "linux" => Some("libglyph_scorer.so"),
        "win32" | "windows" => Some("libglyph_scorer.dll"),
        _ => None,
    }
}

/// Writable cache fallback used by the installer/updater:
/// `$XDG_CACHE_HOME/glyph-pool/scorer/libglyph_scorer.{so,dll}` or
/// `~/.cache/...` when XDG_CACHE_HOME is unset or relative.
pub fn scorer_cache_library_path(
    env: &HashMap<String, String>,
    home: &Path,
    platform: &str,
) -> Option<PathBuf> {
    let name = scorer_library_file_name(platform)?;
    let base = env
        .get("XDG_CACHE_HOME")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".cache"));
    Some(base.join("glyph-pool").join("scorer").join(name))
}

/// Extra context for [`scorer_library_candidates`].
#[derive(Debug, Clone, Default)]
pub struct ScorerLibrarySearch {
    /// Compiled miner path. When set, the executable directory is searched.
    pub exec_path: Option<PathBuf>,
    /// Platform name; defaults to the host platform.
    pub platform: Option<String>,
    /// Home directory used for the cache fallback.
    pub home: Option<PathBuf>,
}

/// Ordered scorer library candidates. `GLYPH_SCORER_LIB` is authoritative and
/// never falls back; an explicit `scorer_path` is tried next. With an
/// executable context, the library beside the binary is preferred, then the
/// XDG cache. Missing candidates are not an error here; the loader reports
/// `scorer.unavailable` only after every candidate fails to load.
pub fn scorer_library_candidates(
    env: &HashMap<String, String>,
    config_path: &Path,
    search: &ScorerLibrarySearch,
) -> Vec<PathBuf> {
    if let Some(override_path) = env
        .get("GLYPH_SCORER_LIB")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        return vec![PathBuf::from(override_path)];
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut push = |path: PathBuf| {
        if seen.insert(path.clone()) {
            candidates.push(path);
        }
    };

    if config_path
        .to_str()
        .map(|value| !value.trim().is_empty())
        .unwrap_or_else(|| !config_path.as_os_str().is_empty())
    {
        push(config_path.to_path_buf());
    }

    if let Some(exec_path) = search.exec_path.as_ref() {
        let platform = search
            .platform
            .clone()
            .unwrap_or_else(|| std::env::consts::OS.to_string());
        if let Some(name) = scorer_library_file_name(&platform) {
            let executable = exec_path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if !is_runtime_executable(&executable)
                && let Some(dir) = exec_path.parent()
            {
                push(dir.join(name));
                // Standard prefix installs put the library in ../lib while
                // the installer also stages a copy beside the binary.
                if let Some(prefix) = dir.parent() {
                    push(prefix.join("lib").join(name));
                }
            }
            let home = search.home.clone().unwrap_or_else(default_home);
            if let Some(cached) = scorer_cache_library_path(env, &home, &platform) {
                push(cached);
            }
        }
    }

    candidates
}

fn is_runtime_executable(executable: &str) -> bool {
    matches!(
        executable,
        "bun"
            | "bun.exe"
            | "bun-debug"
            | "bun-debug.exe"
            | "node"
            | "node.exe"
            | "node-debug"
            | "node-debug.exe"
    )
}

fn default_home() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default()
}
