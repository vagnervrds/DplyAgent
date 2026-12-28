use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum AuthType {
    Password,
    SshKey,
    SshAgent,
    None,
}

impl AuthType {
    pub fn as_str(&self) -> &'static str {
        match self {
            AuthType::Password => "password",
            AuthType::SshKey => "ssh_key",
            AuthType::SshAgent => "ssh_agent",
            AuthType::None => "none",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "password" => AuthType::Password,
            "ssh_key" => AuthType::SshKey,
            "ssh_agent" => AuthType::SshAgent,
            _ => AuthType::None,
        }
    }
}

impl fmt::Display for AuthType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Server {
    pub id: i64,
    pub alias: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_type: AuthType,
    pub key_path: Option<String>,
    /// Reference key in OS keyring; never contains the raw secret.
    #[serde(skip_serializing)]
    pub credential_key: Option<String>,
    pub has_credential: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewServer {
    pub alias: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_type: AuthType,
    pub key_path: Option<String>,
    pub credential_key: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateServer {
    pub alias: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub auth_type: Option<AuthType>,
    pub key_path: Option<Option<String>>,
    pub credential_key: Option<Option<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct App {
    pub id: i64,
    pub name: String,
    pub server_id: i64,
    pub server_alias: String,
    pub local_path: String,
    pub remote_path: String,
    pub deploy_method: String,
    pub pre_deploy_local: Option<String>,
    pub pre_deploy_remote: Option<String>,
    pub post_deploy_remote: Option<String>,
    pub post_deploy_local: Option<String>,
    pub log_command: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct NewApp {
    pub name: String,
    pub server_id: i64,
    pub local_path: String,
    pub remote_path: String,
    pub deploy_method: String,
    pub pre_deploy_local: Option<String>,
    pub pre_deploy_remote: Option<String>,
    pub post_deploy_remote: Option<String>,
    pub post_deploy_local: Option<String>,
    pub log_command: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateApp {
    pub server_id: Option<i64>,
    pub local_path: Option<String>,
    pub remote_path: Option<String>,
    pub deploy_method: Option<String>,
    pub pre_deploy_local: Option<Option<String>>,
    pub pre_deploy_remote: Option<Option<String>>,
    pub post_deploy_remote: Option<Option<String>>,
    pub post_deploy_local: Option<Option<String>>,
    pub log_command: Option<Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum DeployScope {
    /// Full directory sync (skips .git).
    All,
    /// Only Git-tracked files (sanitized sync, excludes .env and .gitignore entries).
    GitTracked,
    /// All Git-tracked files plus untracked files not ignored by .gitignore.
    GitWorking,
    /// Only modified / uncommitted files in the Git working tree.
    GitModified,
    /// Only files touched by one or more specific Git commit hashes.
    GitCommits,
}

impl fmt::Display for DeployScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            DeployScope::All => "all",
            DeployScope::GitTracked => "git-tracked",
            DeployScope::GitWorking => "git-working",
            DeployScope::GitModified => "git-modified",
            DeployScope::GitCommits => "git-commits",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployRecord {
    pub id: i64,
    pub app_id: i64,
    pub status: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub summary: Option<String>,
}
