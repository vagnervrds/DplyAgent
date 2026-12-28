use crate::logger::AuditLogger;
use crate::models::Server;
use crate::ssh;
use anyhow::{Context, Result, anyhow};
use russh::Disconnect;
use russh_sftp::client::SftpSession;
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tokio::io::AsyncWriteExt;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferItemMetadata {
    pub direction: &'static str,
    pub server: String,
    pub source: String,
    pub destination: String,
    pub size_bytes: u64,
    pub remote_mtime: Option<u32>,
    pub duration_ms: u128,
}

#[derive(Debug, Clone, Serialize)]
pub struct TransferBatchSummary {
    pub direction: &'static str,
    pub server: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub duration_ms: u128,
    pub files: Vec<TransferItemMetadata>,
}

pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn has_wildcard(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

fn posix_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn posix_parent(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/",
        Some(idx) => &trimmed[..idx],
        None => ".",
    }
}

fn join_posix(base: &str, child: &str) -> String {
    let b = base.trim_end_matches('/');
    let c = child.trim_start_matches('/');
    if b.is_empty() || b == "." {
        c.to_string()
    } else if b == "/" {
        format!("/{c}")
    } else {
        format!("{b}/{c}")
    }
}

async fn ensure_remote_dir_cached(
    sftp: &SftpSession,
    remote_dir: &str,
    created: &mut HashSet<String>,
) -> Result<()> {
    if created.contains(remote_dir) || remote_dir.is_empty() || remote_dir == "/" || remote_dir == "." {
        return Ok(());
    }
    let mut current = String::new();
    if remote_dir.starts_with('/') {
        current.push('/');
    }
    for part in remote_dir.split('/').filter(|p| !p.is_empty()) {
        if !current.is_empty() && !current.ends_with('/') {
            current.push('/');
        }
        current.push_str(part);
        if !created.contains(&current) {
            let _ = sftp.create_dir(&current).await;
            created.insert(current.clone());
        }
    }
    Ok(())
}

async fn stream_download_file(
    sftp: &SftpSession,
    server: &Server,
    remote_file: &str,
    local_file: &Path,
    remote_mtime: Option<u32>,
    logger: &AuditLogger,
) -> Result<TransferItemMetadata> {
    let started = Instant::now();
    if let Some(parent) = local_file.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }

    let file_name = local_file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    let part_name = format!(".{file_name}.{}.dply.part", std::process::id());
    let part_path = match local_file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(part_name),
        _ => PathBuf::from(part_name),
    };

    let mut remote = sftp
        .open(remote_file)
        .await
        .with_context(|| format!("failed to open remote file '{remote_file}'"))?;

    let copy_res: Result<u64> = async {
        let mut out = tokio::fs::File::create(&part_path)
            .await
            .with_context(|| format!("failed to create temporary file '{}'", part_path.display()))?;
        let bytes = tokio::io::copy(&mut remote, &mut out)
            .await
            .with_context(|| format!("failed while downloading '{remote_file}'"))?;
        out.flush().await?;
        out.sync_all().await?;
        Ok(bytes)
    }
    .await;

    let size_bytes = match copy_res {
        Ok(n) => n,
        Err(err) => {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(err);
        }
    };

    if tokio::fs::try_exists(local_file).await.unwrap_or(false) {
        let _ = tokio::fs::remove_file(local_file).await;
    }
    tokio::fs::rename(&part_path, local_file)
        .await
        .with_context(|| {
            format!(
                "failed to finalize downloaded file '{}' -> '{}'",
                part_path.display(),
                local_file.display()
            )
        })?;

    let duration_ms = started.elapsed().as_millis();
    let item = TransferItemMetadata {
        direction: "download",
        server: server.alias.clone(),
        source: remote_file.to_string(),
        destination: local_file.display().to_string(),
        size_bytes,
        remote_mtime,
        duration_ms,
    };

    // Metadata-only audit log (never logs binary/file payload).
    let _ = logger.log(
        "SFTP_META",
        &format!(
            "dir=download server=\"{}\" src=\"{}\" dst=\"{}\" size_bytes={} remote_mtime={} duration_ms={}",
            item.server,
            item.source,
            item.destination,
            item.size_bytes,
            item.remote_mtime
                .map(|m| m.to_string())
                .unwrap_or_else(|| "-".to_string()),
            item.duration_ms
        ),
    );
    Ok(item)
}

async fn stream_upload_file(
    sftp: &SftpSession,
    server: &Server,
    local_file: &Path,
    remote_file: &str,
    created_dirs: &mut HashSet<String>,
    logger: &AuditLogger,
) -> Result<TransferItemMetadata> {
    let started = Instant::now();
    let parent = posix_parent(remote_file);
    ensure_remote_dir_cached(sftp, parent, created_dirs).await?;

    let mut local = tokio::fs::File::open(local_file)
        .await
        .with_context(|| format!("failed to open local file '{}'", local_file.display()))?;
    let mut remote = sftp
        .create(remote_file)
        .await
        .with_context(|| format!("failed to create remote file '{remote_file}'"))?;

    let size_bytes = tokio::io::copy(&mut local, &mut remote)
        .await
        .with_context(|| format!("failed while uploading '{}'", local_file.display()))?;
    remote.shutdown().await?;

    let duration_ms = started.elapsed().as_millis();
    let item = TransferItemMetadata {
        direction: "upload",
        server: server.alias.clone(),
        source: local_file.display().to_string(),
        destination: remote_file.to_string(),
        size_bytes,
        remote_mtime: None,
        duration_ms,
    };

    // Metadata-only audit log (never logs binary/file payload).
    let _ = logger.log(
        "SFTP_META",
        &format!(
            "dir=upload server=\"{}\" src=\"{}\" dst=\"{}\" size_bytes={} duration_ms={}",
            item.server, item.source, item.destination, item.size_bytes, item.duration_ms
        ),
    );
    Ok(item)
}

async fn collect_remote_dir_files(
    sftp: &SftpSession,
    remote_dir: &str,
    local_dir: &Path,
    out_plan: &mut Vec<(String, PathBuf, Option<u32>)>,
) -> Result<()> {
    let mut stack = vec![(remote_dir.to_string(), local_dir.to_path_buf())];
    while let Some((cur_remote, cur_local)) = stack.pop() {
        let entries = sftp
            .read_dir(&cur_remote)
            .await
            .with_context(|| format!("failed to list remote directory '{cur_remote}'"))?;
        let mut sorted: Vec<_> = entries
            .into_iter()
            .filter(|e| {
                let n = e.file_name();
                n != "." && n != ".."
            })
            .collect();
        sorted.sort_by_key(|e| e.file_name());

        for entry in sorted {
            let name = entry.file_name();
            let meta = entry.metadata();
            let child_remote = join_posix(&cur_remote, &name);
            let child_local = cur_local.join(&name);
            if meta.is_dir() {
                stack.push((child_remote, child_local));
            } else {
                out_plan.push((child_remote, child_local, meta.mtime));
            }
        }
    }
    Ok(())
}

pub async fn pull_paths(
    server: &Server,
    remote_sources: &[String],
    local_dest_raw: &str,
    logger: &AuditLogger,
) -> Result<TransferBatchSummary> {
    if remote_sources.is_empty() {
        return Err(anyhow!("nenhum caminho remoto informado para download"));
    }

    let batch_start = Instant::now();
    let session = ssh::connect(server).await?;
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(channel.into_stream()).await?;

    let local_dest = PathBuf::from(local_dest_raw);
    let dest_looks_like_dir = local_dest.is_dir()
        || local_dest_raw.ends_with('/')
        || local_dest_raw.ends_with('\\')
        || remote_sources.len() > 1;

    // Resolve sources (files, directories, and wildcards) into (remote_file, local_file, mtime).
    let mut plan: Vec<(String, PathBuf, Option<u32>)> = Vec::new();

    for raw_src in remote_sources {
        let src = raw_src.replace('\\', "/");
        let base = posix_basename(&src);

        if has_wildcard(base) {
            let parent = posix_parent(&src);
            let read_dir = sftp
                .read_dir(parent)
                .await
                .with_context(|| format!("falha ao listar diretório remoto '{parent}' para padrão '{base}'"))?;
            let mut matched = Vec::new();
            for entry in read_dir {
                let name = entry.file_name();
                if name == "." || name == ".." {
                    continue;
                }
                if wildcard_match(base, &name) {
                    matched.push(entry);
                }
            }
            if matched.is_empty() {
                return Err(anyhow!(
                    "nenhum arquivo remoto corresponde ao padrão '{}' em '{}'",
                    src,
                    server.alias
                ));
            }
            matched.sort_by_key(|e| e.file_name());
            for entry in matched {
                let name = entry.file_name();
                let meta = entry.metadata();
                let full_remote = join_posix(parent, &name);
                let target_local = local_dest.join(&name);
                if meta.is_dir() {
                    collect_remote_dir_files(&sftp, &full_remote, &target_local, &mut plan).await?;
                } else {
                    plan.push((full_remote, target_local, meta.mtime));
                }
            }
        } else {
            let trimmed = if src != "/" {
                src.trim_end_matches('/')
            } else {
                "/"
            };
            let meta = sftp
                .metadata(trimmed)
                .await
                .with_context(|| format!("caminho remoto '{}' não encontrado em '{}'", trimmed, server.alias))?;

            if meta.is_dir() {
                let target_dir = if local_dest.is_dir() || remote_sources.len() > 1 {
                    local_dest.join(posix_basename(trimmed))
                } else {
                    local_dest.clone()
                };
                collect_remote_dir_files(&sftp, trimmed, &target_dir, &mut plan).await?;
            } else {
                let target_file = if dest_looks_like_dir {
                    local_dest.join(posix_basename(trimmed))
                } else {
                    local_dest.clone()
                };
                plan.push((trimmed.to_string(), target_file, meta.mtime));
            }
        }
    }

    let mut files = Vec::with_capacity(plan.len());
    let mut total_bytes = 0u64;
    for (rem_file, loc_file, mtime) in &plan {
        let item = stream_download_file(&sftp, server, rem_file, loc_file, *mtime, logger).await?;
        total_bytes += item.size_bytes;
        files.push(item);
    }

    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp pull complete", "en")
        .await;

    let duration_ms = batch_start.elapsed().as_millis();
    let _ = logger.log(
        "SFTP_SUMMARY",
        &format!(
            "dir=download server=\"{}\" file_count={} total_bytes={} duration_ms={}",
            server.alias,
            files.len(),
            total_bytes,
            duration_ms
        ),
    );

    Ok(TransferBatchSummary {
        direction: "download",
        server: server.alias.clone(),
        file_count: files.len(),
        total_bytes,
        duration_ms,
        files,
    })
}

pub async fn push_paths(
    server: &Server,
    local_sources: &[String],
    remote_dest_raw: &str,
    logger: &AuditLogger,
) -> Result<TransferBatchSummary> {
    if local_sources.is_empty() {
        return Err(anyhow!("nenhum caminho local informado para upload"));
    }

    let batch_start = Instant::now();
    let session = ssh::connect(server).await?;
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(channel.into_stream()).await?;

    let remote_dest = remote_dest_raw.replace('\\', "/");
    let remote_is_existing_dir = sftp
        .metadata(remote_dest.trim_end_matches('/'))
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false);
    let dest_looks_like_dir = remote_is_existing_dir
        || remote_dest.ends_with('/')
        || local_sources.len() > 1;

    let mut plan: Vec<(PathBuf, String)> = Vec::new();
    for raw_src in local_sources {
        let src_path = PathBuf::from(raw_src);
        if !src_path.exists() {
            return Err(anyhow!("caminho local '{}' não existe", src_path.display()));
        }

        if src_path.is_dir() {
            let dir_name = src_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("dir");
            let base_remote = if remote_is_existing_dir || local_sources.len() > 1 || remote_dest.ends_with('/') {
                join_posix(&remote_dest, dir_name)
            } else {
                remote_dest.trim_end_matches('/').to_string()
            };

            for entry in WalkDir::new(&src_path)
                .into_iter()
                .filter_entry(|e| e.file_name() != ".git")
            {
                let entry = entry?;
                if !entry.file_type().is_file() {
                    continue;
                }
                let rel = entry.path().strip_prefix(&src_path)?;
                let rel_posix = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                plan.push((entry.path().to_path_buf(), join_posix(&base_remote, &rel_posix)));
            }
        } else {
            let file_name = src_path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| anyhow!("nome de arquivo inválido: '{}'", src_path.display()))?;
            let target_remote = if dest_looks_like_dir {
                join_posix(&remote_dest, file_name)
            } else {
                remote_dest.clone()
            };
            plan.push((src_path, target_remote));
        }
    }

    let mut created_dirs = HashSet::new();
    let mut files = Vec::with_capacity(plan.len());
    let mut total_bytes = 0u64;
    for (loc_file, rem_file) in &plan {
        let item =
            stream_upload_file(&sftp, server, loc_file, rem_file, &mut created_dirs, logger).await?;
        total_bytes += item.size_bytes;
        files.push(item);
    }

    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp push complete", "en")
        .await;

    let duration_ms = batch_start.elapsed().as_millis();
    let _ = logger.log(
        "SFTP_SUMMARY",
        &format!(
            "dir=upload server=\"{}\" file_count={} total_bytes={} duration_ms={}",
            server.alias,
            files.len(),
            total_bytes,
            duration_ms
        ),
    );

    Ok(TransferBatchSummary {
        direction: "upload",
        server: server.alias.clone(),
        file_count: files.len(),
        total_bytes,
        duration_ms,
        files,
    })
}

pub async fn list_remote_dir(server: &Server, remote_path: &str) -> Result<Vec<RemoteEntry>> {
    let session = ssh::connect(server).await?;
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(channel.into_stream()).await?;

    let read_dir = sftp
        .read_dir(remote_path)
        .await
        .with_context(|| format!("failed to list remote directory '{remote_path}'"))?;

    let mut entries = Vec::new();
    for entry in read_dir {
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let meta = entry.metadata();
        entries.push(RemoteEntry {
            name,
            is_dir: meta.is_dir(),
            size: meta.len(),
        });
    }

    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));

    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp list complete", "en")
        .await;
    Ok(entries)
}

pub async fn upload_single_file(
    server: &Server,
    local_file: &Path,
    remote_file: &str,
    logger: &AuditLogger,
) -> Result<u64> {
    let session = ssh::connect(server).await?;
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(channel.into_stream()).await?;

    let mut created_dirs = HashSet::new();
    let item =
        stream_upload_file(&sftp, server, local_file, remote_file, &mut created_dirs, logger)
            .await?;

    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp upload complete", "en")
        .await;
    Ok(item.size_bytes)
}

pub async fn download_single_file(
    server: &Server,
    remote_file: &str,
    local_file: &Path,
    logger: &AuditLogger,
) -> Result<u64> {
    let session = ssh::connect(server).await?;
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(channel.into_stream()).await?;

    let mtime = sftp.metadata(remote_file).await.ok().and_then(|m| m.mtime);
    let item =
        stream_download_file(&sftp, server, remote_file, local_file, mtime, logger).await?;

    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp download complete", "en")
        .await;
    Ok(item.size_bytes)
}

pub async fn remove_remote_file(
    server: &Server,
    remote_file: &str,
    logger: &AuditLogger,
) -> Result<()> {
    let session = ssh::connect(server).await?;
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(channel.into_stream()).await?;

    sftp.remove_file(remote_file)
        .await
        .with_context(|| format!("failed to delete remote file {remote_file}"))?;

    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp remove complete", "en")
        .await;
    let _ = logger.log(
        "SFTP_META",
        &format!("dir=remove server=\"{}\" dst=\"{}\"", server.alias, remote_file),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matcher_handles_stars_and_question_marks() {
        assert!(wildcard_match("*.dmg", "MyMusicApp_v1.dmg"));
        assert!(!wildcard_match("*.dmg", "MyMusicApp_v1.zip"));
        assert!(wildcard_match("dply_*", "dply_macos"));
        assert!(wildcard_match("plugin_v?.vst3", "plugin_v2.vst3"));
        assert!(!wildcard_match("plugin_v?.vst3", "plugin_v10.vst3"));
        assert!(wildcard_match("*", "anything.bin"));
    }
}
