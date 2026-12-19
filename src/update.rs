use std::path::PathBuf;
use std::time::{Duration, SystemTime};
use tokio::sync::mpsc::UnboundedSender;

use crate::event::AppEvent;

/// Startup delay before checking for updates (seconds).
const UPDATE_CHECK_DELAY_SECS: u64 = 5;
/// How often a running instance re-checks for updates, so one left open for
/// days still learns about new releases.
const UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Retry sooner when a check fails (offline, GitHub rate limit).
const UPDATE_RETRY_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Granularity of the wait between checks.
const UPDATE_WAIT_STEP: Duration = Duration::from_secs(60);

/// Spawn a background thread that checks GitHub Releases for a newer version:
/// shortly after startup, then every 24 hours. Sends an event whenever the
/// latest release is newer than the running binary; the app decides whether
/// to prompt.
pub fn spawn_update_checker(event_tx: UnboundedSender<AppEvent>) {
    std::thread::Builder::new()
        .name("update-checker".into())
        .spawn(move || {
            // Let the TUI start up first
            std::thread::sleep(Duration::from_secs(UPDATE_CHECK_DELAY_SECS));

            let current = option_env!("CLAWTREE_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
            loop {
                let wait = match fetch_latest_version() {
                    Some(latest) => {
                        if version_is_newer(&latest, current)
                            && event_tx
                                .send(AppEvent::UpdateAvailable {
                                    latest_version: latest,
                                })
                                .is_err()
                        {
                            break; // app shutting down
                        }
                        UPDATE_CHECK_INTERVAL
                    }
                    None => UPDATE_RETRY_INTERVAL,
                };
                // Wait on the wall clock rather than one long sleep: the
                // monotonic clock stops while the machine is suspended, which
                // would push the next check back by however long it slept.
                let due = SystemTime::now() + wait;
                while SystemTime::now() < due {
                    std::thread::sleep(UPDATE_WAIT_STEP);
                }
            }
        })
        .ok();
}

/// Find the latest release version. github.com redirects `/releases/latest`
/// to `/releases/tag/<tag>`; reading that instead of the API avoids its limit
/// of 60 anonymous requests an hour per IP address.
fn fetch_latest_version() -> Option<String> {
    let output = std::process::Command::new("curl")
        .args([
            "-fsSLI",
            "--max-time",
            "10",
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
            "https://github.com/Sorrer/ClawTree/releases/latest",
        ])
        .output()
        .ok()?;

    let url = String::from_utf8_lossy(&output.stdout);
    let version = output
        .status
        .success()
        .then(|| version_from_release_url(&url))
        .flatten();
    if version.is_none() {
        tracing::warn!(
            "Update check: couldn't find the latest release: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    version
}

/// `https://github.com/<repo>/releases/tag/v0.2.27` -> `0.2.27`. None for any
/// other page (a repo without releases redirects to `/releases`).
fn version_from_release_url(url: &str) -> Option<String> {
    let (_, tag) = url.trim().rsplit_once("/releases/tag/")?;
    let version = tag.strip_prefix('v').unwrap_or(tag);
    (!version.is_empty() && !version.contains('/')).then(|| version.to_string())
}

/// Returns true if `latest` is strictly newer than `current` using semver comparison.
pub fn version_is_newer(latest: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };

    let l = parse(latest);
    let c = parse(current);

    // Compare component by component
    for i in 0..l.len().max(c.len()) {
        let lv = l.get(i).copied().unwrap_or(0);
        let cv = c.get(i).copied().unwrap_or(0);
        if lv > cv {
            return true;
        }
        if lv < cv {
            return false;
        }
    }
    false
}

/// Return the platform-specific artifact name used in GitHub Releases.
fn platform_artifact_name() -> Option<&'static str> {
    if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
        Some("x86_64-linux-musl")
    } else if cfg!(target_os = "linux") && cfg!(target_arch = "aarch64") {
        Some("aarch64-linux-musl")
    } else if cfg!(target_os = "macos") && cfg!(target_arch = "x86_64") {
        Some("x86_64-apple-darwin")
    } else if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        Some("aarch64-apple-darwin")
    } else {
        None
    }
}

/// Spawn a background thread that downloads and verifies a release binary.
/// Sends `UpdateDownloadComplete` when done.
pub fn spawn_update_download(version: String, event_tx: UnboundedSender<AppEvent>) {
    std::thread::Builder::new()
        .name("update-download".into())
        .spawn(move || {
            let result = download_and_verify(&version);
            let _ = event_tx.send(AppEvent::UpdateDownloadComplete { result, version });
        })
        .ok();
}

/// Download the release tarball, verify its SHA256 checksum, and extract the binary.
fn download_and_verify(version: &str) -> Result<PathBuf, String> {
    let artifact = platform_artifact_name()
        .ok_or_else(|| "Unsupported platform for self-update".to_string())?;

    let archive_name = format!("clawtree-{}.tar.gz", artifact);
    let tag = format!("v{}", version);
    let base_url = format!(
        "https://github.com/Sorrer/ClawTree/releases/download/{}/",
        tag
    );

    let tmp_dir = std::env::temp_dir().join(format!("clawtree-update-{}", version));
    if tmp_dir.exists() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
    }
    std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("Failed to create temp dir: {}", e))?;

    let archive_path = tmp_dir.join(&archive_name);
    let checksum_path = tmp_dir.join(format!("{}.sha256", archive_name));

    // Download archive
    let status = std::process::Command::new("curl")
        .args(["-sL", "--fail", "--max-time", "120", "-o"])
        .arg(archive_path.to_str().unwrap_or_default())
        .arg(format!("{}{}", base_url, archive_name))
        .status()
        .map_err(|e| format!("Failed to run curl: {}", e))?;

    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err("Failed to download release archive".to_string());
    }

    // Download checksum
    let status = std::process::Command::new("curl")
        .args(["-sL", "--fail", "--max-time", "30", "-o"])
        .arg(checksum_path.to_str().unwrap_or_default())
        .arg(format!("{}{}.sha256", base_url, archive_name))
        .status()
        .map_err(|e| format!("Failed to run curl for checksum: {}", e))?;

    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err("Failed to download checksum file".to_string());
    }

    // Read expected checksum
    let checksum_content = std::fs::read_to_string(&checksum_path)
        .map_err(|e| format!("Failed to read checksum file: {}", e))?;
    let expected_hash = checksum_content
        .split_whitespace()
        .next()
        .ok_or_else(|| "Invalid checksum file format".to_string())?
        .to_lowercase();

    // Compute actual checksum — try sha256sum first, fall back to shasum -a 256
    let actual_hash = compute_sha256(&archive_path)?;

    if actual_hash != expected_hash {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(format!(
            "SHA256 mismatch: expected {}, got {}",
            expected_hash, actual_hash
        ));
    }

    // Extract binary
    let status = std::process::Command::new("tar")
        .args(["xzf"])
        .arg(archive_path.to_str().unwrap_or_default())
        .arg("-C")
        .arg(tmp_dir.to_str().unwrap_or_default())
        .status()
        .map_err(|e| format!("Failed to extract archive: {}", e))?;

    if !status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err("Failed to extract archive".to_string());
    }

    let binary_path = tmp_dir.join("clawtree");
    if !binary_path.exists() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err("Binary not found in archive".to_string());
    }

    Ok(binary_path)
}

/// Compute the SHA256 hash of a file using available system tools.
fn compute_sha256(path: &std::path::Path) -> Result<String, String> {
    // Try sha256sum first (Linux)
    if let Ok(output) = std::process::Command::new("sha256sum")
        .arg(path.to_str().unwrap_or_default())
        .output()
    {
        if output.status.success() {
            let out = String::from_utf8_lossy(&output.stdout);
            if let Some(hash) = out.split_whitespace().next() {
                return Ok(hash.to_lowercase());
            }
        }
    }

    // Fall back to shasum -a 256 (macOS)
    if let Ok(output) = std::process::Command::new("shasum")
        .args(["-a", "256"])
        .arg(path.to_str().unwrap_or_default())
        .output()
    {
        if output.status.success() {
            let out = String::from_utf8_lossy(&output.stdout);
            if let Some(hash) = out.split_whitespace().next() {
                return Ok(hash.to_lowercase());
            }
        }
    }

    Err("No SHA256 tool available (tried sha256sum and shasum)".to_string())
}

/// Spawn a background thread that replaces the current binary with the downloaded one.
/// Sends `UpdateReplaceComplete` when done.
pub fn spawn_update_replace(
    binary_path: PathBuf,
    version: String,
    event_tx: UnboundedSender<AppEvent>,
) {
    std::thread::Builder::new()
        .name("update-replace".into())
        .spawn(move || {
            let result = replace_binary(&binary_path);
            let _ = event_tx.send(AppEvent::UpdateReplaceComplete { result, version });
        })
        .ok();
}

/// Replace the current running binary with the new one.
fn replace_binary(new_binary: &std::path::Path) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|e| format!("Failed to get current executable path: {}", e))?;

    // Resolve symlinks to get the actual binary path
    let current_exe = std::fs::canonicalize(&current_exe).unwrap_or(current_exe);

    let backup_path = current_exe.with_extension("old");

    // Rename current binary to .old backup
    std::fs::rename(&current_exe, &backup_path)
        .map_err(|e| format!("Failed to create backup: {}", e))?;

    // Copy new binary into place
    match std::fs::copy(new_binary, &current_exe) {
        Ok(_) => {}
        Err(e) => {
            // Restore from backup
            let _ = std::fs::rename(&backup_path, &current_exe);
            return Err(format!("Failed to install new binary: {}", e));
        }
    }

    // Set executable permissions
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&current_exe, std::fs::Permissions::from_mode(0o755));
    }

    // Clean up backup and temp dir
    let _ = std::fs::remove_file(&backup_path);
    if let Some(parent) = new_binary.parent() {
        let _ = std::fs::remove_dir_all(parent);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version_from_release_url() {
        use version_from_release_url as v;
        let base = "https://github.com/Sorrer/ClawTree/releases";
        assert_eq!(v(&format!("{base}/tag/v0.2.27")).as_deref(), Some("0.2.27"));
        assert_eq!(v(&format!("{base}/tag/1.0.0\n")).as_deref(), Some("1.0.0"));
        assert_eq!(v(base), None);
        assert_eq!(v(&format!("{base}/latest")), None);
        assert_eq!(v(&format!("{base}/tag/")), None);
        assert_eq!(v(""), None);
    }

    #[test]
    fn test_version_is_newer() {
        assert!(version_is_newer("1.1.0", "1.0.0"));
        assert!(version_is_newer("2.0.0", "1.9.9"));
        assert!(version_is_newer("1.0.1", "1.0.0"));
        assert!(!version_is_newer("1.0.0", "1.0.0"));
        assert!(!version_is_newer("0.9.0", "1.0.0"));
        assert!(version_is_newer("1.0.0", "0.1.0"));
    }
}
