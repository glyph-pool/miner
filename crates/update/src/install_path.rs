use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::UpdateError;

fn is_runtime_executable(executable: &str) -> bool {
    let name = executable.strip_suffix(".exe").unwrap_or(executable);
    let name = name.strip_suffix("-debug").unwrap_or(name);
    matches!(name, "bun" | "node")
}

/// Resolves the installed miner executable, overriding with
/// `GLYPH_MINER_INSTALL_PATH` and refusing to guess while running as `bun` or
/// `node` from source.
pub fn resolve_install_path(
    env: &HashMap<String, String>,
    exec_path: &Path,
) -> Result<PathBuf, UpdateError> {
    if let Some(override_path) = env.get("GLYPH_MINER_INSTALL_PATH") {
        let trimmed = override_path.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    let executable = exec_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if is_runtime_executable(&executable) {
        return Err(UpdateError::new(
            "update.install_path_unknown",
            "cannot determine the installed binary while running from source; run the installed glyph-miner or set GLYPH_MINER_INSTALL_PATH",
        ));
    }
    Ok(exec_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn prefers_the_override_and_rejects_runtime_executables() {
        let override_path = env(&[("GLYPH_MINER_INSTALL_PATH", " /opt/glyph-miner ")]);
        assert_eq!(
            resolve_install_path(&override_path, Path::new("/usr/bin/bun")).unwrap(),
            PathBuf::from("/opt/glyph-miner")
        );
        let blank = env(&[("GLYPH_MINER_INSTALL_PATH", "  ")]);
        let error = resolve_install_path(&blank, Path::new("/usr/bin/bun")).expect_err("runtime");
        assert_eq!(error.code(), "update.install_path_unknown");
        assert_eq!(
            resolve_install_path(&env(&[]), Path::new("/usr/local/bin/glyph-miner")).unwrap(),
            PathBuf::from("/usr/local/bin/glyph-miner")
        );
    }
}
