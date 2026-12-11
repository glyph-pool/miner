//! Task artifact fetch, cache and verification.
//!
//! Artifacts are content-addressed by SHA-256. They are only accepted from
//! credential-free `https` URLs, redirects are bounded, and the body is capped
//! at the job's declared size. A cached file is re-verified on every read.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use gpp_core::{Category, Error};

/// Width of the frame-0 target window; a task carries `WINDOW + shiftLimit`
/// trits.
pub const TASK_WINDOW_WIDTH: usize = 8760;
const MAX_REDIRECTS: usize = 3;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Owned copy of the artifact descriptor carried by a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskDescriptor {
    pub artifact_url: String,
    pub artifact_sha256: [u8; 32],
    pub size_bytes: u64,
}

impl From<&gpp_core::Task> for TaskDescriptor {
    fn from(task: &gpp_core::Task) -> Self {
        Self {
            artifact_url: task.artifact_url.clone(),
            artifact_sha256: task.artifact_sha256,
            size_bytes: task.size_bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedArtifact {
    pub bytes: Vec<u8>,
    pub from_cache: bool,
}

fn artifact_error(code: &str, message: impl Into<String>, retryable: bool) -> Error {
    Error {
        code: code.to_string(),
        message: message.into(),
        category: Category::Protocol,
        retryable,
        detail: None,
    }
}

pub fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn bytes_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

fn check_url(raw: &str) -> Result<reqwest::Url, Error> {
    let url = reqwest::Url::parse(raw).map_err(|_| {
        artifact_error(
            "artifact.invalid_url",
            "the task artifact URL is not a URL",
            false,
        )
    })?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(artifact_error(
            "artifact.invalid_url",
            "task artifacts must be fetched from a credential-free https URL",
            false,
        ));
    }
    Ok(url)
}

fn adjust_url(base: &reqwest::Url, location: &str) -> Result<reqwest::Url, Error> {
    let next = base.join(location).map_err(|_| {
        artifact_error(
            "artifact.fetch",
            "the task artifact redirect is not a URL",
            false,
        )
    })?;
    check_url(next.as_str())
}

fn read_cached(path: &Path, descriptor: &TaskDescriptor) -> Option<Vec<u8>> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 != descriptor.size_bytes
        || !bytes_equal(&sha256(&bytes), &descriptor.artifact_sha256)
    {
        let _ = std::fs::remove_file(path);
        return None;
    }
    Some(bytes)
}

fn store_cached(path: &Path, bytes: &[u8]) {
    let Some(directory) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(directory).is_err() {
        return;
    }
    let temporary = path.with_file_name(format!(
        ".{}.{}.tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "artifact".to_string()),
        std::process::id()
    ));
    let written = write_private(&temporary, bytes).and_then(|()| {
        std::fs::rename(&temporary, path)?;
        restrict_file(path)
    });
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)
}

#[cfg(unix)]
fn restrict_file(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn restrict_file(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

async fn download(descriptor: &TaskDescriptor) -> Result<Vec<u8>, Error> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(DEFAULT_TIMEOUT)
        .build()
        .map_err(|error| artifact_error("artifact.fetch", error.to_string(), true))?;
    let mut current = check_url(&descriptor.artifact_url)?;
    let mut redirects = 0usize;
    loop {
        let response = client
            .get(current.clone())
            .header(reqwest::header::ACCEPT, "application/octet-stream")
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    artifact_error(
                        "artifact.fetch",
                        "the task artifact download timed out",
                        true,
                    )
                } else {
                    artifact_error("artifact.fetch", "cannot download the task artifact", true)
                }
            })?;
        let status = response.status();
        if status.is_redirection() {
            if redirects >= MAX_REDIRECTS {
                return Err(artifact_error(
                    "artifact.redirect_limit",
                    "the task artifact redirected too many times",
                    false,
                ));
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| {
                    artifact_error(
                        "artifact.fetch",
                        "the task artifact redirect has no location",
                        false,
                    )
                })?;
            current = adjust_url(&current, location)?;
            redirects += 1;
            continue;
        }
        if !status.is_success() {
            let retryable = matches!(status.as_u16(), 408 | 425 | 429) || status.is_server_error();
            let code = if status == reqwest::StatusCode::NOT_FOUND {
                "artifact.missing"
            } else {
                "artifact.http"
            };
            return Err(artifact_error(
                code,
                format!(
                    "the task artifact request failed with HTTP {}",
                    status.as_u16()
                ),
                retryable,
            ));
        }
        if let Some(length) = response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
        {
            match length.parse::<u64>() {
                Ok(expected) if expected <= descriptor.size_bytes => {}
                Ok(_) => {
                    return Err(artifact_error(
                        "artifact.size_mismatch",
                        "the artifact content-length exceeds sizeBytes",
                        false,
                    ));
                }
                Err(_) => {
                    return Err(artifact_error(
                        "artifact.fetch",
                        "the artifact content-length is not a number",
                        false,
                    ));
                }
            }
        }
        let limit = usize::try_from(descriptor.size_bytes).map_err(|_| {
            artifact_error(
                "artifact.size_mismatch",
                "the artifact sizeBytes does not fit this platform",
                false,
            )
        })?;
        let mut body = Vec::with_capacity(limit.min(64 * 1024));
        let mut response = response;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| artifact_error("artifact.fetch", error.to_string(), true))?
        {
            if body.len() + chunk.len() > limit {
                return Err(artifact_error(
                    "artifact.size_mismatch",
                    "the artifact exceeds sizeBytes",
                    false,
                ));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(body);
    }
}

/// Fetch, verify and return a task artifact. Cached bytes are re-hashed.
struct CacheLock(PathBuf);

impl Drop for CacheLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Serializes artifact downloads between GPU workers sharing one cache. Without
/// this, seven processes download and hash the same task concurrently on a
/// two-core host, and most never finish before the job deadline.
async fn acquire_cache_lock(path: &Path) -> Option<CacheLock> {
    let lock = path.with_extension("lock");
    if let Some(parent) = lock.parent() {
        // The cache directory may not exist before the first successful
        // download. Without this, every create_new fails with ENOENT and all
        // GPU workers busy-wait 45 s as if another worker held the lock.
        let _ = std::fs::create_dir_all(parent);
    }
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock)
        {
            Ok(mut file) => {
                use std::io::Write;
                let _ = write!(file, "{}", std::process::id());
                return Some(CacheLock(lock));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
        if Instant::now() >= deadline {
            // A crashed worker must not block the cache forever. The download
            // timeout is 30 s, so a 45 s-old lock cannot belong to a live fetch.
            let _ = std::fs::remove_file(&lock);
            return std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock)
                .ok()
                .map(|_| CacheLock(lock));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub async fn load_verified_task_artifact(
    descriptor: &TaskDescriptor,
    cache_dir: Option<&Path>,
) -> Result<VerifiedArtifact, Error> {
    let cache_path: Option<PathBuf> =
        cache_dir.map(|directory| directory.join(hex(&descriptor.artifact_sha256)));
    if let Some(path) = &cache_path
        && let Some(bytes) = read_cached(path, descriptor)
    {
        return Ok(VerifiedArtifact {
            bytes,
            from_cache: true,
        });
    }

    let _lock = match &cache_path {
        Some(path) => acquire_cache_lock(path).await,
        None => None,
    };
    // Another worker may have populated the cache while this one waited.
    if let Some(path) = &cache_path
        && let Some(bytes) = read_cached(path, descriptor)
    {
        return Ok(VerifiedArtifact {
            bytes,
            from_cache: true,
        });
    }

    let bytes = download(descriptor).await?;
    if bytes.len() as u64 != descriptor.size_bytes {
        return Err(artifact_error(
            "artifact.size_mismatch",
            format!(
                "artifact length {} does not match sizeBytes {}",
                bytes.len(),
                descriptor.size_bytes
            ),
            false,
        ));
    }
    let actual = sha256(&bytes);
    if !bytes_equal(&actual, &descriptor.artifact_sha256) {
        return Err(artifact_error(
            "artifact.hash_mismatch",
            format!(
                "the artifact SHA-256 does not match artifactSha256 (expected {}, actual {})",
                hex(&descriptor.artifact_sha256),
                hex(&actual)
            ),
            false,
        ));
    }
    if let Some(path) = &cache_path {
        store_cached(path, &bytes);
    }
    Ok(VerifiedArtifact {
        bytes,
        from_cache: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_https_and_credentials() {
        assert!(check_url("http://example.com/a").is_err());
        assert!(check_url("https://user:pass@example.com/a").is_err());
        assert!(check_url("https://example.com/a").is_ok());
    }

    #[test]
    fn cache_round_trip_revalidates_content() {
        let directory =
            std::env::temp_dir().join(format!("mining-artifact-{}", std::process::id()));
        let bytes = b"artifact-body".to_vec();
        let descriptor = TaskDescriptor {
            artifact_url: "https://example.com/a".into(),
            artifact_sha256: sha256(&bytes),
            size_bytes: bytes.len() as u64,
        };
        let path = directory.join(hex(&descriptor.artifact_sha256));
        store_cached(&path, &bytes);
        assert_eq!(read_cached(&path, &descriptor), Some(bytes.clone()));

        // Corrupting the cache evicts it instead of trusting it.
        std::fs::write(&path, b"wrong").unwrap();
        assert_eq!(read_cached(&path, &descriptor), None);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn task_descriptor_copies_sha_and_size() {
        let task = gpp_core::Task {
            topology_hash: [1u8; 32],
            data_hash: [2u8; 32],
            artifact_url: "https://example.com/a".into(),
            artifact_sha256: [3u8; 32],
            size_bytes: 99,
        };
        let descriptor = TaskDescriptor::from(&task);
        assert_eq!(descriptor.artifact_sha256, [3u8; 32]);
        assert_eq!(descriptor.size_bytes, 99);
    }

    #[test]
    fn hex_is_lowercase_and_padded() {
        assert_eq!(hex(&[0x00, 0x0f, 0xff]), "000fff");
    }
}
