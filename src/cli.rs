use crate::models::{AuthType, DeployScope};
use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "dply",
    version,
    about = "DplyAgent — CLI + lightweight GUI for VPS deployment via SSH, designed for AI agents."
)]
pub struct Cli {
    /// Print a compact, structured guide teaching AI agents how to discover and use DplyAgent.
    #[arg(long)]
    pub agent: bool,

    #[command(subcommand)]
    pub command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Manage VPS servers and their credentials.
    Server {
        #[command(subcommand)]
        action: ServerAction,
    },
    /// Manage applications linked to servers.
    App {
        #[command(subcommand)]
        action: AppAction,
    },
    /// Execute a command on a server via SSH (all output is logged).
    Exec {
        /// Server alias.
        server: String,
        /// Command and arguments to execute remotely.
        #[arg(required = true, last = true)]
        command: Vec<String>,
    },
    /// View or follow logs for a registered application.
    Logs {
        /// Application name.
        app: String,
        /// Follow log output continuously (appends -f when applicable).
        #[arg(short, long)]
        follow: bool,
    },
    /// Open an interactive SSH shell in the native OS terminal.
    Ssh {
        /// Server alias.
        server: String,
    },
    /// Deploy an application (hooks -> SFTP upload -> hooks).
    Deploy {
        /// Application name.
        app: String,
        /// Which files to upload: all, git-tracked, git-working (tracked + untracked non-ignored), git-modified, or git-commits.
        #[arg(long, value_enum, default_value_t = DeployScope::All)]
        scope: DeployScope,
        /// Comma-separated commit hashes (required when --scope git-commits).
        #[arg(long, value_delimiter = ',')]
        commits: Vec<String>,
        /// Show the full deploy plan without executing hooks or uploading files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Download one or more files, directories, or wildcard patterns from a server via SFTP.
    #[command(visible_alias = "download")]
    Pull {
        /// Server alias.
        server: String,
        /// One or more remote source paths (files, folders, or globs like /out/*.dmg) followed by the local destination path.
        #[arg(required = true, num_args = 2..)]
        paths: Vec<String>,
        /// Output transfer metadata summary as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Upload one or more local files or directories to a server via SFTP.
    #[command(visible_alias = "upload")]
    Push {
        /// Server alias.
        server: String,
        /// One or more local source paths (files or folders) followed by the remote destination path.
        #[arg(required = true, num_args = 2..)]
        paths: Vec<String>,
        /// Output transfer metadata summary as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show deploy history for an application.
    History {
        /// Application name.
        app: String,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// Generate a ready-to-paste AI agent prompt with the dynamic CLI binary path.
    Prompt {
        /// Focus the prompt on a specific server alias.
        #[arg(long, conflicts_with = "app")]
        server: Option<String>,
        /// Focus the prompt on a specific application name.
        #[arg(long, conflicts_with = "server")]
        app: Option<String>,
    },
    /// Export all registered servers and applications to a portable JSON file (never exports credentials).
    Export {
        /// Destination JSON file path (omit to print JSON to stdout).
        file: Option<std::path::PathBuf>,
    },
    /// Import servers and applications from an exported JSON file.
    Import {
        /// Source JSON file path.
        file: std::path::PathBuf,
        /// Overwrite existing servers and applications with matching alias/name (preserves local keyring credentials).
        #[arg(long)]
        overwrite: bool,
        /// Output import summary as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check for new builds on GitHub Releases and self-update this binary.
    Update {
        /// Only check if a newer build is available without downloading or replacing the binary.
        #[arg(long)]
        check: bool,
        /// Output update check result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Launch the lightweight graphical user interface.
    Ui,
}

#[derive(Debug, Subcommand)]
pub enum ServerAction {
    /// Register a new server.
    Add(ServerAddArgs),
    /// List registered servers (never prints credentials).
    List {
        /// Output as JSON (recommended for AI agents).
        #[arg(long)]
        json: bool,
    },
    /// Edit an existing server.
    Edit(ServerEditArgs),
    /// Remove a server and delete its stored credential from the OS keyring.
    Remove { alias: String },
    /// Test SSH connectivity and authentication for a server.
    Test { alias: String },
}

#[derive(Debug, Args)]
pub struct ServerAddArgs {
    pub alias: String,
    #[arg(long)]
    pub host: String,
    #[arg(long, default_value_t = 22)]
    pub port: u16,
    #[arg(long)]
    pub user: String,
    #[arg(long, value_enum, default_value_t = AuthType::SshKey)]
    pub auth: AuthType,
    /// Path to private SSH key file (used with --auth ssh-key).
    #[arg(long)]
    pub key_path: Option<String>,
    /// Read password/passphrase from stdin instead of interactive prompt (not recommended; use only when explicitly authorized).
    #[arg(long)]
    pub password_stdin: bool,
}

#[derive(Debug, Args)]
pub struct ServerEditArgs {
    pub alias: String,
    /// Rename the server alias.
    #[arg(long)]
    pub rename: Option<String>,
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long)]
    pub port: Option<u16>,
    #[arg(long)]
    pub user: Option<String>,
    #[arg(long, value_enum)]
    pub auth: Option<AuthType>,
    #[arg(long)]
    pub key_path: Option<String>,
    /// Prompt to update the stored password/passphrase in the OS keyring.
    #[arg(long)]
    pub update_credential: bool,
    /// Read new password/passphrase from stdin (requires --update-credential; not recommended).
    #[arg(long)]
    pub password_stdin: bool,
}

#[derive(Debug, Subcommand)]
pub enum AppAction {
    /// Register a new application linked to a server.
    Add(AppAddArgs),
    /// List registered applications.
    List {
        /// Filter by server alias.
        #[arg(long)]
        server: Option<String>,
        /// Output as JSON (recommended for AI agents).
        #[arg(long)]
        json: bool,
    },
    /// Show detailed configuration for an application.
    Show {
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Edit an existing application.
    Edit(AppEditArgs),
    /// Remove an application.
    Remove { name: String },
}

#[derive(Debug, Args)]
pub struct AppAddArgs {
    pub name: String,
    /// Alias of the server this application belongs to.
    #[arg(long)]
    pub server: String,
    #[arg(long)]
    pub local_path: String,
    #[arg(long)]
    pub remote_path: String,
    #[arg(long, default_value = "sftp")]
    pub method: String,
    #[arg(long)]
    pub pre_deploy_local: Option<String>,
    #[arg(long)]
    pub pre_deploy_remote: Option<String>,
    #[arg(long)]
    pub post_deploy_remote: Option<String>,
    #[arg(long)]
    pub post_deploy_local: Option<String>,
    #[arg(long)]
    pub log_command: Option<String>,
}

#[derive(Debug, Args)]
pub struct AppEditArgs {
    pub name: String,
    #[arg(long)]
    pub server: Option<String>,
    #[arg(long)]
    pub local_path: Option<String>,
    #[arg(long)]
    pub remote_path: Option<String>,
    #[arg(long)]
    pub method: Option<String>,
    #[arg(long)]
    pub pre_deploy_local: Option<String>,
    #[arg(long)]
    pub pre_deploy_remote: Option<String>,
    #[arg(long)]
    pub post_deploy_remote: Option<String>,
    #[arg(long)]
    pub post_deploy_local: Option<String>,
    #[arg(long)]
    pub log_command: Option<String>,
}
