use crate::logger::AuditLogger;
use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const DEFAULT_MANIFEST_URL: &str =
    "https://github.com/vagnervrds/DplyAgent/releases/download/latest/release.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseManifest {
    pub version: String,
    pub build: u64,
    pub published_at: String,
    #[serde(default)]
    pub notes: Option<String>,
    pub platforms: HashMap<String, PlatformAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlatformAsset {
    pub asset: String,
    pub url: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub current_build: u64,
    pub latest_version: String,
    pub latest_build: u64,
    pub published_at: String,
    pub notes: Option<String>,
    pub update_available: bool,
    pub platform_key: String,
    pub asset: Option<PlatformAsset>,
}

pub fn current_build_number() -> u64 {
    env!("DPLY_BUILD_NUMBER").trim().parse::<u64>().unwrap_or(0)
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

pub fn current_platform_key() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macos",
        "linux" => "linux",
        "windows" => "windows",
        other => other,
    };
    format!("{os}-{}", std::env::consts::ARCH)
}

pub fn manifest_url() -> String {
    std::env::var("DPLY_UPDATE_MANIFEST_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string())
}

fn build_http_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(120))
        .user_agent(&format!(
            "DplyAgent/{} (build {})",
            current_version(),
            current_build_number()
        ))
        .build()
}

pub fn resolve_platform_asset(manifest: &ReleaseManifest) -> (String, Option<PlatformAsset>) {
    let exact_key = current_platform_key();
    if let Some(found) = manifest.platforms.get(&exact_key) {
        return (exact_key, Some(found.clone()));
    }

    let os_prefix = match std::env::consts::OS {
        "macos" => "macos",
        "linux" => "linux",
        "windows" => "windows",
        other => other,
    };

    // Fallback for e.g. Apple Silicon running x86_64 via Rosetta 2 or generic OS keys.
    let fallback_x64 = format!("{os_prefix}-x86_64");
    if let Some(found) = manifest.platforms.get(&fallback_x64) {
        return (fallback_x64, Some(found.clone()));
    }
    if let Some(found) = manifest.platforms.get(os_prefix) {
        return (os_prefix.to_string(), Some(found.clone()));
    }
    for (k, v) in &manifest.platforms {
        if k.starts_with(os_prefix) {
            return (k.clone(), Some(v.clone()));
        }
    }

    (exact_key, None)
}

pub fn evaluate_manifest(manifest: ReleaseManifest, local_build: u64) -> UpdateCheckResult {
    let (platform_key, asset) = resolve_platform_asset(&manifest);
    let update_available = manifest.build > local_build && asset.is_some();

    UpdateCheckResult {
        current_version: current_version().to_string(),
        current_build: local_build,
        latest_version: manifest.version,
        latest_build: manifest.build,
        published_at: manifest.published_at,
        notes: manifest.notes,
        update_available,
        platform_key,
        asset,
    }
}

pub fn check_for_update() -> Result<UpdateCheckResult> {
    check_for_update_from_url(&manifest_url(), current_build_number())
}

pub fn check_for_update_from_url(url: &str, local_build: u64) -> Result<UpdateCheckResult> {
    // Append timestamp query parameter to bypass any intermediate HTTP cache.
    let sep = if url.contains('?') { '&' } else { '?' };
    let bust_url = format!(
        "{url}{sep}t={}",
        chrono::Utc::now().timestamp_millis()
    );

    let agent = build_http_agent();
    let resp = agent
        .get(&bust_url)
        .set("Cache-Control", "no-cache")
        .call()
        .with_context(|| format!("falha ao consultar manifesto de atualização em '{url}'"))?;

    let mut body = String::new();
    resp.into_reader()
        .take(1024 * 1024)
        .read_to_string(&mut body)
        .context("falha ao ler resposta do manifesto de atualização")?;

    let manifest: ReleaseManifest = serde_json::from_str(&body)
        .context("manifesto release.json inválido retornado pelo servidor")?;

    Ok(evaluate_manifest(manifest, local_build))
}

pub fn resolve_current_exe_path() -> Result<PathBuf> {
    let raw = std::env::current_exe().context("não foi possível localizar o executável atual")?;
    let s = raw.to_string_lossy();
    if let Some(stripped) = s.strip_suffix(" (deleted)") {
        return Ok(PathBuf::from(stripped));
    }
    Ok(raw)
}

fn sibling_path_with_suffix(target: &Path, suffix: &str) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "dply".to_string());
    let new_name = format!("{name}{suffix}");
    match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(new_name),
        _ => PathBuf::from(new_name),
    }
}

/// Best-effort cleanup of `<exe>.old` left behind by a previous self-update.
pub fn cleanup_old_executable() {
    let Ok(exe) = resolve_current_exe_path() else {
        return;
    };
    let old_path = sibling_path_with_suffix(&exe, ".old");
    if !old_path.exists() {
        return;
    }
    if fs::remove_file(&old_path).is_err() {
        // On Windows the parent process that spawned us may take ~200ms to release its handle.
        std::thread::spawn(move || {
            for _ in 0..10 {
                std::thread::sleep(Duration::from_millis(200));
                if !old_path.exists() || fs::remove_file(&old_path).is_ok() {
                    break;
                }
            }
        });
    }
}

pub fn download_and_verify_asset<F>(
    asset: &PlatformAsset,
    dest_new_path: &Path,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, u64),
{
    if let Some(parent) = dest_new_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let agent = build_http_agent();
    let resp = agent
        .get(&asset.url)
        .call()
        .with_context(|| format!("falha ao baixar atualização de '{}'", asset.url))?;

    let expected_total = if asset.size_bytes > 0 {
        asset.size_bytes
    } else {
        resp.header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
    };

    let mut reader = resp.into_reader();
    let mut out = File::create(dest_new_path).with_context(|| {
        format!(
            "falha ao criar arquivo temporário '{}'",
            dest_new_path.display()
        )
    })?;

    let mut hasher = Sha256::new();
    let mut downloaded: u64 = 0;
    let mut buf = [0u8; 64 * 1024];

    let write_res: Result<()> = (|| {
        loop {
            let n = reader
                .read(&mut buf)
                .context("erro de leitura durante o download da atualização")?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .context("erro ao gravar arquivo temporário da atualização")?;
            hasher.update(&buf[..n]);
            downloaded += n as u64;
            on_progress(downloaded, expected_total);
        }
        out.flush()?;
        out.sync_all()?;
        Ok(())
    })();

    drop(out);

    if let Err(err) = write_res {
        let _ = fs::remove_file(dest_new_path);
        return Err(err);
    }

    if asset.size_bytes > 0 && downloaded != asset.size_bytes {
        let _ = fs::remove_file(dest_new_path);
        return Err(anyhow!(
            "tamanho do arquivo baixado ({} bytes) difere do esperado no release.json ({} bytes)",
            downloaded,
            asset.size_bytes
        ));
    }

    let actual_sha256 = format!("{:x}", hasher.finalize());
    let expected_sha256 = asset.sha256.trim().to_ascii_lowercase();
    if !expected_sha256.is_empty() && actual_sha256 != expected_sha256 {
        let _ = fs::remove_file(dest_new_path);
        return Err(anyhow!(
            "falha na verificação de integridade SHA-256 (esperado: {}, recebido: {})",
            expected_sha256,
            actual_sha256
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dest_new_path, fs::Permissions::from_mode(0o755))
            .context("falha ao definir permissão de execução (chmod +x) no novo binário")?;
    }

    Ok(downloaded)
}

/// Atomically swaps `staged_new` over `target_exe`, renaming any running Windows binary to `.old`.
pub fn replace_executable_file(target_exe: &Path, staged_new: &Path) -> Result<()> {
    if !staged_new.is_file() {
        return Err(anyhow!(
            "binário novo '{}' não encontrado para substituição",
            staged_new.display()
        ));
    }

    let old_backup = sibling_path_with_suffix(target_exe, ".old");
    if old_backup.exists() {
        let _ = fs::remove_file(&old_backup);
    }

    #[cfg(windows)]
    {
        let had_existing = target_exe.exists();
        if had_existing {
            fs::rename(target_exe, &old_backup).with_context(|| {
                format!(
                    "falha ao renomear executável atual '{}' -> '{}'",
                    target_exe.display(),
                    old_backup.display()
                )
            })?;
        }

        if let Err(err) = fs::rename(staged_new, target_exe) {
            // Roll back immediately so the user never loses their working binary.
            if had_existing && old_backup.exists() {
                let _ = fs::rename(&old_backup, target_exe);
            }
            return Err(err).with_context(|| {
                format!(
                    "falha ao ativar novo executável em '{}'",
                    target_exe.display()
                )
            });
        }

        // Will succeed if target_exe was not currently running; otherwise cleaned on next startup.
        let _ = fs::remove_file(&old_backup);
    }

    #[cfg(not(windows))]
    {
        fs::rename(staged_new, target_exe).with_context(|| {
            format!(
                "falha ao substituir executável em '{}'",
                target_exe.display()
            )
        })?;
    }

    Ok(())
}

pub fn apply_update_to_current_exe<F>(
    check: &UpdateCheckResult,
    logger: &AuditLogger,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(u64, u64),
{
    let asset = check.asset.as_ref().ok_or_else(|| {
        anyhow!(
            "nenhum binário compatível encontrado no release.json para '{}'",
            check.platform_key
        )
    })?;

    let current_exe = resolve_current_exe_path()?;
    let staged_new = sibling_path_with_suffix(&current_exe, ".new");
    if staged_new.exists() {
        let _ = fs::remove_file(&staged_new);
    }

    let bytes = download_and_verify_asset(asset, &staged_new, on_progress)?;
    replace_executable_file(&current_exe, &staged_new)?;

    let _ = logger.log(
        "UPDATE",
        &format!(
            "from_build={} to_build={} asset=\"{}\" size_bytes={} sha256={} path=\"{}\"",
            check.current_build,
            check.latest_build,
            asset.asset,
            bytes,
            asset.sha256,
            current_exe.display()
        ),
    );

    Ok(current_exe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use tempfile::tempdir;

    fn sha256_hex(data: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(data);
        format!("{:x}", h.finalize())
    }

    #[test]
    fn evaluates_manifest_build_comparison_correctly() {
        let mut platforms = HashMap::new();
        platforms.insert(
            current_platform_key(),
            PlatformAsset {
                asset: "dply_test".into(),
                url: "https://example.com/dply_test".into(),
                size_bytes: 100,
                sha256: "abc".into(),
            },
        );
        let manifest = ReleaseManifest {
            version: "0.1.0".into(),
            build: 20,
            published_at: "2026-12-28".into(),
            notes: Some("New features".into()),
            platforms,
        };

        let older = evaluate_manifest(manifest.clone(), 16);
        assert!(older.update_available);
        assert_eq!(older.latest_build, 20);

        let same = evaluate_manifest(manifest.clone(), 20);
        assert!(!same.update_available);

        let newer_local = evaluate_manifest(manifest, 25);
        assert!(!newer_local.update_available);
    }

    #[test]
    fn downloads_verifies_sha256_rejects_tampering_and_swaps_executable() {
        let payload = b"FAKE_NEW_DPLY_BINARY_PAYLOAD_BUILD_99";
        let valid_hash = sha256_hex(payload);

        // Local mock HTTP server serving the binary twice (valid check + tampered check)
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_thread = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = [0u8; 1024];
                let _ = stream.read(&mut req_buf);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(payload).unwrap();
                stream.flush().unwrap();
            }
        });

        let dir = tempdir().unwrap();
        let existing_exe = dir.path().join("dply_test.exe");
        fs::write(&existing_exe, b"OLD_BINARY").unwrap();

        // 1. Tampered SHA-256 must be rejected and temporary file deleted
        let bad_asset = PlatformAsset {
            asset: "dply_test.exe".into(),
            url: format!("http://{addr}/dply_test.exe"),
            size_bytes: payload.len() as u64,
            sha256: "0000000000000000000000000000000000000000000000000000000000000000".into(),
        };
        let staged_bad = dir.path().join("dply_test.exe.new");
        let err = download_and_verify_asset(&bad_asset, &staged_bad, |_, _| {});
        assert!(err.is_err());
        assert!(!staged_bad.exists());
        assert_eq!(fs::read(&existing_exe).unwrap(), b"OLD_BINARY");

        // 2. Valid SHA-256 downloads, verifies, and atomically replaces the existing binary
        let good_asset = PlatformAsset {
            asset: "dply_test.exe".into(),
            url: format!("http://{addr}/dply_test.exe"),
            size_bytes: payload.len() as u64,
            sha256: valid_hash,
        };
        let staged_good = dir.path().join("dply_test.exe.new");
        let mut last_prog = (0u64, 0u64);
        let bytes = download_and_verify_asset(&good_asset, &staged_good, |d, t| {
            last_prog = (d, t);
        })
        .unwrap();
        assert_eq!(bytes, payload.len() as u64);
        assert_eq!(last_prog, (payload.len() as u64, payload.len() as u64));

        replace_executable_file(&existing_exe, &staged_good).unwrap();
        assert_eq!(fs::read(&existing_exe).unwrap(), payload);
        assert!(!staged_good.exists());

        server_thread.join().unwrap();
    }
}
