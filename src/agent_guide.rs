use crate::models::{App, Server};
use std::path::Path;

pub fn binary_path_display() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "dply".to_string())
}

pub fn build_general_prompt() -> String {
    let bin = binary_path_display();
    format!(
        r#"Use DplyAgent to manage my VPS servers and run deployments without ever needing to see my credentials.
CLI binary path on this machine: "{bin}"

Start by running:
- "{bin}" --agent
- "{bin}" server list --json
- "{bin}" app list --json

Core commands:
- Register a new app linked to a server: "{bin}" app add <name> --server <alias> --local-path <local_dir> --remote-path <remote_dir> [--pre-deploy-local "<cmd>"] [--pre-deploy-remote "<cmd>"] [--post-deploy-remote "<cmd>"] [--post-deploy-local "<cmd>"] [--log-command "<cmd>"]
- Edit an existing app: "{bin}" app edit <name> [same flags]
- Sanitized deploy (Git-tracked files): "{bin}" deploy <app> --scope git-tracked
- Working-tree deploy (tracked + untracked non-ignored): "{bin}" deploy <app> --scope git-working
- Incremental deploy (modified files): "{bin}" deploy <app> --scope git-modified
- Commit-based deploy: "{bin}" deploy <app> --scope git-commits --commits <hash1,hash2>
- Dry-run deploy plan: "{bin}" deploy <app> --dry-run
- Run remote command: "{bin}" exec <server> -- <command>
- Download remote files/folders/globs via SFTP: "{bin}" pull <server> <remote_src>... <local_dest> [--json]
- Upload local files/folders via SFTP: "{bin}" push <server> <local_src>... <remote_dest> [--json]
- Follow logs: "{bin}" logs <app> -f
"#
    )
}

pub fn build_server_prompt(server: &Server) -> String {
    let bin = binary_path_display();
    format!(
        r#"Use DplyAgent to operate server "{alias}" ({user}@{host}:{port}). Credentials are already stored securely in the OS keyring.
CLI binary path on this machine: "{bin}"

Ready-to-use commands for this server:
- Test SSH connection: "{bin}" server test {alias}
- List apps on this server: "{bin}" app list --server {alias} --json
- Register a new app on this server: "{bin}" app add <name> --server {alias} --local-path <local_dir> --remote-path <remote_dir> [--pre-deploy-local "<cmd>"] [--pre-deploy-remote "<cmd>"] [--post-deploy-remote "<cmd>"] [--post-deploy-local "<cmd>"] [--log-command "<cmd>"]
- Run remote command: "{bin}" exec {alias} -- <command>
- Full CLI guide: "{bin}" --agent
"#,
        alias = server.alias,
        user = server.username,
        host = server.host,
        port = server.port,
    )
}

pub fn has_git_repo(local_path: &str) -> bool {
    let root = Path::new(local_path);
    if root.join(".git").exists() {
        return true;
    }
    // Also check parent directories in case local_path is a subfolder of a Git repo.
    let mut cur = root.parent();
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return true;
        }
        cur = dir.parent();
    }
    false
}

pub fn build_app_prompt(app: &App) -> String {
    let bin = binary_path_display();
    let git_notice = if has_git_repo(&app.local_path) {
        "Git status: Git repository detected. Prefer `--scope git-tracked` (sanitized sync) or `--scope git-modified` for incremental deploys."
    } else {
        "WARNING: No Git repository was detected in this project. Alert the user and suggest initializing Git (`git init` + `.gitignore` excluding `.env`, keys, and build artifacts) to enable version control and sanitized/incremental deploys instead of uploading everything every time."
    };

    format!(
        r#"Use DplyAgent to deploy and manage application "{name}" on server "{server}" (local: "{local}" -> remote: "{remote}"). Credentials are already configured.
CLI binary path on this machine: "{bin}"
{git_notice}

Ready-to-use commands for this application:
- Inspect config & hooks: "{bin}" app show {name} --json
- Dry-run deploy: "{bin}" deploy {name} --scope git-tracked --dry-run
- Sanitized deploy (Git-tracked): "{bin}" deploy {name} --scope git-tracked
- Incremental deploy (modified): "{bin}" deploy {name} --scope git-modified
- Commit-based deploy: "{bin}" deploy {name} --scope git-commits --commits <hash1,hash2>
- Full deploy (all files): "{bin}" deploy {name} --scope all
- Follow logs: "{bin}" logs {name} -f
- Deploy history: "{bin}" history {name} --json
- Run remote command on server: "{bin}" exec {server} -- <command>
"#,
        name = app.name,
        server = app.server_alias,
        local = app.local_path,
        remote = app.remote_path,
    )
}

pub const AGENT_GUIDE: &str = r#"# DplyAgent — AI Agent Guide

You are operating **DplyAgent (`dply`)**, a single-binary CLI for VPS deployment and server management over SSH.

## Security Rules (IMPORTANT)
1. **Never** ask the user to paste passwords or private keys in chat when they can register them directly in their own terminal or GUI.
2. To register a server with a password or passphrase, **instruct the user** to run in their terminal (or use the GUI):
   `dply server add <alias> --host <ip> --user <username> --auth password`
   (Credentials are stored in the OS native keyring, never in plaintext in SQLite.)
3. Only if the user **explicitly authorizes** it, `--password-stdin` is available for non-interactive registration (not recommended).
4. Read commands (`list`, `show`) **never** expose credentials.

## 1. Discovery (always start here)
Before asking the user what is configured, run:
- `dply server list --json` -> list registered servers (aliases, host, port, username, auth_type).
- `dply app list --json` -> list registered apps and their `local_path` / `remote_path` / `server_alias`.
- Match `local_path` against the current working directory to find the active project's app.

## 2. Server Management
- Add: `dply server add <alias> --host <host> --user <user> [--port 22] [--auth password|ssh-key|ssh-agent|none] [--key-path <path>]`
- Test connection: `dply server test <alias>`
- Edit: `dply server edit <alias> [--rename <new_alias>] [--host ...] [--port ...] [--user ...] [--auth ...] [--key-path ...] [--update-credential]`
- Remove: `dply server remove <alias>`

## 3. Application Management (always linked to a server)
- Add:
  `dply app add <name> --server <alias> --local-path <local_dir> --remote-path <remote_dir> [--pre-deploy-local "<cmd>"] [--pre-deploy-remote "<cmd>"] [--post-deploy-remote "<cmd>"] [--post-deploy-local "<cmd>"] [--log-command "<cmd>"]`
- Show: `dply app show <name> --json`
- Edit: `dply app edit <name> [same flags]`
- Remove: `dply app remove <name>`

## 4. Deploy, Remote Exec, Logs & SSH
- Dry-run deploy (recommended before first deploy):
  `dply deploy <name> --scope git-tracked --dry-run`
- Deploy scopes:
  - `--scope git-tracked` (sanitized sync, respects `.gitignore`, excludes `.env`)
  - `--scope git-working` (all tracked + untracked non-ignored files, excludes `.gitignore` entries)
  - `--scope git-modified` (only uncommitted modified/new files)
  - `--scope git-commits --commits <hash1,hash2>` (files from specific commits)
  - `--scope all` (full directory sync, skips `.git`)
- Deploy history: `dply history <name> --json`
- Run remote command (setup services, install deps, inspect server):
  `dply exec <alias> -- <command>`
- SFTP multi-file / directory / glob transfer (logs metadata only, never file contents):
  `dply pull <alias> <remote_src1> [remote_src2 ...] <local_dest> [--json]`
  `dply push <alias> <local_src1> [local_src2 ...] <remote_dest> [--json]`
- Follow app logs: `dply logs <name> [--follow]`
- Open interactive SSH shell (for human use): `dply ssh <alias>`
- Export / import servers & applications JSON (never exports credentials):
  `dply export [backup.json]`
  `dply import <backup.json> [--overwrite] [--json]`
- Self-update from GitHub Releases: `dply update [--check] [--json]`

## 5. Audit Logging
All CLI actions and server outputs are logged to `<binary_dir>/log/log.log` (1MB rotation, retaining the last 5 files, with automatic secret redaction).
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn sample_app(local_path: String) -> App {
        App {
            id: 1,
            name: "web".into(),
            server_id: 1,
            server_alias: "prod".into(),
            local_path,
            remote_path: "/var/www/web".into(),
            deploy_method: "sftp".into(),
            pre_deploy_local: None,
            pre_deploy_remote: None,
            post_deploy_remote: None,
            post_deploy_local: None,
            log_command: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn app_prompt_warns_when_git_is_missing_and_confirms_when_present() {
        let dir = tempdir().unwrap();
        let app = sample_app(dir.path().display().to_string());

        let prompt_no_git = build_app_prompt(&app);
        assert!(prompt_no_git.contains("WARNING: No Git repository was detected"));

        fs::create_dir_all(dir.path().join(".git")).unwrap();
        let prompt_with_git = build_app_prompt(&app);
        assert!(prompt_with_git.contains("Git repository detected"));
    }
}
