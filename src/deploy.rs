use crate::db::Database;
use crate::logger::AuditLogger;
use crate::models::{App, DeployScope, Server};
use crate::ssh;
use anyhow::{Context, Result, anyhow};
use russh::Disconnect;
use russh_sftp::client::SftpSession;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use tokio::io::AsyncWriteExt;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct UploadEntry {
    pub local_file: PathBuf,
    pub relative_posix: String,
    pub size_bytes: u64,
}

pub fn collect_upload_entries(local_root: &Path) -> Result<Vec<UploadEntry>> {
    if !local_root.exists() {
        return Err(anyhow!(
            "caminho local '{}' não existe",
            local_root.display()
        ));
    }

    if local_root.is_file() {
        let file_name = local_root
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("nome de arquivo inválido: {}", local_root.display()))?;
        let size = std::fs::metadata(local_root)?.len();
        return Ok(vec![UploadEntry {
            local_file: local_root.to_path_buf(),
            relative_posix: file_name.to_string(),
            size_bytes: size,
        }]);
    }

    let mut entries = Vec::new();
    for entry in WalkDir::new(local_root)
        .into_iter()
        .filter_entry(|e| e.file_name() != ".git")
    {
        let entry = entry?;
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(local_root)
            .context("failed to compute relative path")?;
        let rel_posix = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let size = entry.metadata()?.len();
        entries.push(UploadEntry {
            local_file: entry.path().to_path_buf(),
            relative_posix: rel_posix,
            size_bytes: size,
        });
    }

    entries.sort_by(|a, b| a.relative_posix.cmp(&b.relative_posix));
    Ok(entries)
}

fn run_git_lines(local_root: &Path, args: &[&str]) -> Result<Vec<String>> {
    let output = Command::new("git")
        .args(args)
        .current_dir(local_root)
        .output()
        .with_context(|| format!("failed to execute git {:?}", args))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "git {:?} falhou em '{}': {}",
            args,
            local_root.display(),
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

pub fn collect_scoped_entries(
    local_root: &Path,
    scope: DeployScope,
    commits: &[String],
) -> Result<Vec<UploadEntry>> {
    match scope {
        DeployScope::All => collect_upload_entries(local_root),
        DeployScope::GitTracked => {
            let files = run_git_lines(local_root, &["ls-files"])?;
            build_entries_from_relative_paths(local_root, files)
        }
        DeployScope::GitWorking => {
            let files = run_git_lines(
                local_root,
                &["ls-files", "--cached", "--others", "--exclude-standard"],
            )?;
            build_entries_from_relative_paths(local_root, files)
        }
        DeployScope::GitModified => {
            let mut set = BTreeSet::new();
            // Modified/staged tracked files
            for f in run_git_lines(local_root, &["diff", "--name-only", "HEAD"])? {
                set.insert(f);
            }
            // Untracked files that are NOT ignored by .gitignore
            for f in run_git_lines(
                local_root,
                &["ls-files", "--others", "--exclude-standard"],
            )? {
                set.insert(f);
            }
            build_entries_from_relative_paths(local_root, set.into_iter().collect())
        }
        DeployScope::GitCommits => {
            if commits.is_empty() {
                return Err(anyhow!(
                    "--commits é obrigatório quando --scope git-commits"
                ));
            }
            let mut set = BTreeSet::new();
            for commit in commits {
                let files = run_git_lines(
                    local_root,
                    &[
                        "diff-tree",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        "--root",
                        commit.as_str(),
                    ],
                )?;
                for f in files {
                    set.insert(f);
                }
            }
            build_entries_from_relative_paths(local_root, set.into_iter().collect())
        }
    }
}

fn build_entries_from_relative_paths(
    local_root: &Path,
    rel_paths: Vec<String>,
) -> Result<Vec<UploadEntry>> {
    let mut entries = Vec::new();
    for rel in rel_paths {
        let rel_posix = rel.replace('\\', "/");
        let full = local_root.join(&rel_posix);
        // Skip deleted files or directories.
        if !full.is_file() {
            continue;
        }
        let size = std::fs::metadata(&full)?.len();
        entries.push(UploadEntry {
            local_file: full,
            relative_posix: rel_posix,
            size_bytes: size,
        });
    }
    entries.sort_by(|a, b| a.relative_posix.cmp(&b.relative_posix));
    Ok(entries)
}

fn run_local_hook(label: &str, cmd: &str, cwd: &Path, logger: &AuditLogger) -> Result<()> {
    let _ = logger.log("HOOK_LOCAL", &format!("[{label}] $ {cmd}"));
    println!("==> [{label}] {cmd}");

    let working_dir = if cwd.is_file() {
        cwd.parent().unwrap_or_else(|| Path::new("."))
    } else {
        cwd
    };

    #[cfg(windows)]
    let output = Command::new("cmd")
        .args(["/C", cmd])
        .current_dir(working_dir)
        .output()
        .with_context(|| format!("failed to run local hook '{label}'"))?;

    #[cfg(not(windows))]
    let output = Command::new("sh")
        .args(["-c", cmd])
        .current_dir(working_dir)
        .output()
        .with_context(|| format!("failed to run local hook '{label}'"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        print!("{stdout}");
        let _ = logger.log("LOCAL_OUT", stdout.trim());
    }
    if !stderr.trim().is_empty() {
        eprint!("{stderr}");
        let _ = logger.log("LOCAL_ERR", stderr.trim());
    }

    if !output.status.success() {
        return Err(anyhow!(
            "hook local '{label}' falhou com código {:?}",
            output.status.code()
        ));
    }
    Ok(())
}

async fn ensure_remote_dir(
    sftp: &SftpSession,
    remote_dir: &str,
    created: &mut HashSet<String>,
) -> Result<()> {
    if created.contains(remote_dir) || remote_dir.is_empty() || remote_dir == "/" {
        return Ok(());
    }
    let mut current = String::new();
    let is_abs = remote_dir.starts_with('/');
    if is_abs {
        current.push('/');
    }
    for part in remote_dir.split('/').filter(|p| !p.is_empty()) {
        if !current.is_empty() && !current.ends_with('/') {
            current.push('/');
        }
        current.push_str(part);
        if !created.contains(&current) {
            // Ignore error if directory already exists.
            let _ = sftp.create_dir(&current).await;
            created.insert(current.clone());
        }
    }
    Ok(())
}

async fn upload_via_sftp(
    server: &Server,
    entries: &[UploadEntry],
    remote_root: &str,
    logger: &AuditLogger,
) -> Result<(usize, u64)> {
    let batch_started = std::time::Instant::now();
    let session = ssh::connect(server).await?;
    let channel = session
        .channel_open_session()
        .await
        .context("failed to open SSH session for SFTP")?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .context("failed to request SFTP subsystem")?;

    let sftp = SftpSession::new(channel.into_stream())
        .await
        .context("failed to initialize SFTP session")?;

    let remote_base = remote_root.trim_end_matches('/');
    let mut created_dirs = HashSet::new();
    ensure_remote_dir(&sftp, remote_base, &mut created_dirs).await?;

    let mut total_bytes = 0u64;
    for entry in entries {
        let file_started = std::time::Instant::now();
        let remote_file = format!("{remote_base}/{}", entry.relative_posix);
        if let Some(parent_idx) = remote_file.rfind('/') {
            let parent_dir = &remote_file[..parent_idx];
            ensure_remote_dir(&sftp, parent_dir, &mut created_dirs).await?;
        }

        let mut local_f = tokio::fs::File::open(&entry.local_file)
            .await
            .with_context(|| format!("failed to open local file {}", entry.local_file.display()))?;
        let mut remote = sftp
            .create(&remote_file)
            .await
            .with_context(|| format!("failed to create remote file {remote_file}"))?;
        let written = tokio::io::copy(&mut local_f, &mut remote)
            .await
            .with_context(|| format!("failed to write remote file {remote_file}"))?;
        remote.shutdown().await?;

        total_bytes += written;
        let _ = logger.log(
            "SFTP_META",
            &format!(
                "dir=upload server=\"{}\" src=\"{}\" dst=\"{}\" size_bytes={} duration_ms={}",
                server.alias,
                entry.relative_posix,
                remote_file,
                written,
                file_started.elapsed().as_millis()
            ),
        );
    }

    let _ = sftp.close().await;
    let _ = session
        .disconnect(Disconnect::ByApplication, "sftp upload complete", "en")
        .await;

    let _ = logger.log(
        "SFTP_SUMMARY",
        &format!(
            "dir=upload server=\"{}\" remote_root=\"{}\" file_count={} total_bytes={} duration_ms={}",
            server.alias,
            remote_root,
            entries.len(),
            total_bytes,
            batch_started.elapsed().as_millis()
        ),
    );
    Ok((entries.len(), total_bytes))
}

pub async fn run_deploy(
    db: &Database,
    app: &App,
    server: &Server,
    scope: DeployScope,
    commits: &[String],
    dry_run: bool,
    logger: &AuditLogger,
) -> Result<()> {
    let local_root = Path::new(&app.local_path);
    let entries = collect_scoped_entries(local_root, scope, commits)?;
    let total_bytes: u64 = entries.iter().map(|e| e.size_bytes).sum();

    if dry_run {
        let _ = logger.log(
            "DEPLOY",
            &format!(
                "[dry-run] app={} server={} scope={} files={} bytes={}",
                app.name,
                server.alias,
                scope,
                entries.len(),
                total_bytes
            ),
        );
        println!(
            "=== DRY-RUN: {} -> {} (scope={}) ===",
            app.name, server.alias, scope
        );
        println!(
            "1. pre_deploy_local:   {}",
            app.pre_deploy_local.as_deref().unwrap_or("(nenhum)")
        );
        println!(
            "2. pre_deploy_remote:  {}",
            app.pre_deploy_remote.as_deref().unwrap_or("(nenhum)")
        );
        println!(
            "3. upload ({}):      {} arquivos ({} bytes) de '{}' -> '{}'",
            app.deploy_method,
            entries.len(),
            total_bytes,
            app.local_path,
            app.remote_path
        );
        println!(
            "4. post_deploy_remote: {}",
            app.post_deploy_remote.as_deref().unwrap_or("(nenhum)")
        );
        println!(
            "5. post_deploy_local:  {}",
            app.post_deploy_local.as_deref().unwrap_or("(nenhum)")
        );
        return Ok(());
    }

    let deploy_id = db.start_deploy(app.id)?;
    let _ = logger.log(
        "DEPLOY",
        &format!(
            "started deploy_id={} app={} server={} scope={}",
            deploy_id, app.name, server.alias, scope
        ),
    );

    let outcome: Result<String> = async {
        // 1. pre_deploy_local
        if let Some(cmd) = app.pre_deploy_local.as_deref() {
            run_local_hook("pre_deploy_local", cmd, local_root, logger)?;
        }

        // Re-scan after pre_deploy_local in case build generated new artifacts.
        let entries = collect_scoped_entries(local_root, scope, commits)?;

        // 2. pre_deploy_remote
        if let Some(cmd) = app.pre_deploy_remote.as_deref() {
            println!("==> [pre_deploy_remote] {cmd}");
            let code = ssh::exec_command(server, cmd, logger).await?;
            if code != 0 {
                return Err(anyhow!("pre_deploy_remote falhou com código {code}"));
            }
        }

        // 3. Upload via SFTP
        println!(
            "==> [upload:{}] enviando {} arquivos para {}:{}...",
            app.deploy_method,
            entries.len(),
            server.alias,
            app.remote_path
        );
        let (count, bytes) = upload_via_sftp(server, &entries, &app.remote_path, logger).await?;

        // 4. post_deploy_remote
        if let Some(cmd) = app.post_deploy_remote.as_deref() {
            println!("==> [post_deploy_remote] {cmd}");
            let code = ssh::exec_command(server, cmd, logger).await?;
            if code != 0 {
                return Err(anyhow!("post_deploy_remote falhou com código {code}"));
            }
        }

        // 5. post_deploy_local
        if let Some(cmd) = app.post_deploy_local.as_deref() {
            run_local_hook("post_deploy_local", cmd, local_root, logger)?;
        }

        Ok(format!("uploaded {count} files ({bytes} bytes)"))
    }
    .await;

    match outcome {
        Ok(summary) => {
            db.finish_deploy(deploy_id, "success", &summary)?;
            let _ = logger.log(
                "DEPLOY",
                &format!("deploy_id={} success: {}", deploy_id, summary),
            );
            println!("Deploy '{}' concluído com sucesso ({})!", app.name, summary);
            Ok(())
        }
        Err(err) => {
            let msg = format!("{err:#}");
            let _ = db.finish_deploy(deploy_id, "failed", &msg);
            let _ = logger.log("DEPLOY", &format!("deploy_id={} failed: {}", deploy_id, msg));
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn collects_files_and_skips_git_directory() {
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".git/HEAD"), "ref: refs/heads/main").unwrap();
        fs::create_dir_all(dir.path().join("src")).unwrap();
        fs::write(dir.path().join("src/index.js"), "console.log('hi');").unwrap();
        fs::write(dir.path().join("package.json"), "{}").unwrap();

        let entries = collect_upload_entries(dir.path()).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.relative_posix.as_str()).collect();
        assert_eq!(names, vec!["package.json", "src/index.js"]);
    }

    #[test]
    fn git_scopes_respect_gitignore_modified_and_commits() {
        let dir = tempdir().unwrap();
        let root = dir.path();

        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(root)
                .status()
                .unwrap();
            assert!(status.success(), "git {:?} failed", args);
        };

        git(&["init"]);
        git(&["config", "user.email", "test@example.com"]);
        git(&["config", "user.name", "Test"]);

        fs::write(root.join(".gitignore"), ".env\n").unwrap();
        fs::write(root.join(".env"), "SECRET=123").unwrap();
        fs::write(root.join("app.txt"), "v1").unwrap();
        git(&["add", ".gitignore", "app.txt"]);
        git(&["commit", "-m", "initial"]);

        // 1. git-tracked must exclude .env
        let tracked = collect_scoped_entries(root, DeployScope::GitTracked, &[]).unwrap();
        let tracked_names: Vec<&str> = tracked.iter().map(|e| e.relative_posix.as_str()).collect();
        assert_eq!(tracked_names, vec![".gitignore", "app.txt"]);
        assert!(!tracked_names.contains(&".env"));

        // 2. Second commit touches extra.txt
        fs::write(root.join("extra.txt"), "v2").unwrap();
        git(&["add", "extra.txt"]);
        git(&["commit", "-m", "add extra"]);
        let hash = run_git_lines(root, &["rev-parse", "HEAD"]).unwrap()[0].clone();

        let from_commit =
            collect_scoped_entries(root, DeployScope::GitCommits, &[hash]).unwrap();
        let commit_names: Vec<&str> = from_commit
            .iter()
            .map(|e| e.relative_posix.as_str())
            .collect();
        assert_eq!(commit_names, vec!["extra.txt"]);

        // 3. Uncommitted modification + untracked non-ignored file
        fs::write(root.join("app.txt"), "v1-modified").unwrap();
        fs::write(root.join("new_file.txt"), "hello").unwrap();
        let modified = collect_scoped_entries(root, DeployScope::GitModified, &[]).unwrap();
        let mod_names: Vec<&str> = modified.iter().map(|e| e.relative_posix.as_str()).collect();
        assert_eq!(mod_names, vec!["app.txt", "new_file.txt"]);
        assert!(!mod_names.contains(&".env"));

        // 4. git-working includes tracked + untracked non-ignored files, excluding .env
        let working = collect_scoped_entries(root, DeployScope::GitWorking, &[]).unwrap();
        let work_names: Vec<&str> = working.iter().map(|e| e.relative_posix.as_str()).collect();
        assert_eq!(
            work_names,
            vec![".gitignore", "app.txt", "extra.txt", "new_file.txt"]
        );
        assert!(!work_names.contains(&".env"));
    }
}
