use crate::logger::AuditLogger;
use crate::models::Server;
use crate::ssh;
use anyhow::{Context, Result};
use russh::Disconnect;
use russh_sftp::client::SftpSession;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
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

    let data = tokio::fs::read(local_file)
        .await
        .with_context(|| format!("failed to read {}", local_file.display()))?;
    let mut remote = sftp
        .create(remote_file)
        .await
        .with_context(|| format!("failed to create remote file {remote_file}"))?;
    remote.write_all(&data).await?;
    remote.shutdown().await?;

    let len = data.len() as u64;
    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp upload complete", "en")
        .await;
    let _ = logger.log(
        "SFTP",
        &format!(
            "[{}] uploaded {} -> {} ({} bytes)",
            server.alias,
            local_file.display(),
            remote_file,
            len
        ),
    );
    Ok(len)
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

    let mut remote = sftp
        .open(remote_file)
        .await
        .with_context(|| format!("failed to open remote file {remote_file}"))?;
    let mut buf = Vec::new();
    remote.read_to_end(&mut buf).await?;

    if let Some(parent) = local_file.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(local_file, &buf).await?;

    let len = buf.len() as u64;
    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp download complete", "en")
        .await;
    let _ = logger.log(
        "SFTP",
        &format!(
            "[{}] downloaded {} -> {} ({} bytes)",
            server.alias,
            remote_file,
            local_file.display(),
            len
        ),
    );
    Ok(len)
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
    let _ = logger.log("SFTP", &format!("[{}] removed {}", server.alias, remote_file));
    Ok(())
}
