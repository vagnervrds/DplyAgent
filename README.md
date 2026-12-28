<p align="center">
  <img src="assets/icon.png" alt="DplyAgent" width="110" />
</p>

<h1 align="center">DplyAgent</h1>

<p align="center">
  <strong>Fast, secure VPS deployments with your AI agent in the driver's seat — without ever exposing your credentials.</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-2024-orange?logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Platforms-Linux%20%7C%20Windows%20%7C%20macOS-blue" alt="Platforms" />
  <img src="https://img.shields.io/badge/License-MIT-green" alt="MIT License" />
  <img src="https://img.shields.io/badge/PRs-welcome-brightgreen" alt="PRs welcome" />
</p>

<p align="center">
  🇺🇸 <strong>English</strong> &nbsp;|&nbsp; 🇧🇷 <a href="README.pt-BR.md">Português</a>
</p>

<p align="center">
  <a href="#-the-problem-and-solution">Why?</a> •
  <a href="#-features">Features</a> •
  <a href="#-how-it-works-with-ai-agents">AI Agents</a> •
  <a href="#-cli-commands">Commands</a> •
  <a href="#-download-and-build">Download & Build</a> •
  <a href="#-contributing">Contributing</a>
</p>

---

**DplyAgent** is a single-binary Rust tool combining a **lightweight graphical interface** and a **full-featured CLI** to deploy and manage applications on VPS servers over SSH/SFTP — designed from the ground up to work alongside AI agents **without ever exposing passwords, private keys, or tokens in chats or logs**.

---

## 💡 The Problem and Solution

Using AI agents in your editor or terminal dramatically speeds up development, but when it is time to ship to production you face a dilemma: handle every deploy manually, or risk exposing server credentials in the AI's context.

**DplyAgent** solves this by separating **who stores the secret** from **who runs the operation**:

```mermaid
flowchart LR
    User["👤 You (GUI / Terminal)"] -->|Registers credentials| Vault["🔐 OS Native Keyring"]
    AI["🤖 AI Agent (CLI)"] -->|"Uses aliases only<br/>(dply deploy, exec, logs)"| Bin["⚡ DplyAgent"]
    Vault -.->|Secure in-memory read| Bin
    Bin -->|SSH / SFTP| VPS["🖥️ VPS Server"]
```

- **You** register servers, credentials, and applications through the GUI (or interactive terminal). Secrets stay protected inside your **OS native keyring**.
- **Your AI agent** operates the same binary via CLI using *aliases* only (`dply deploy my-api`, `dply exec prod-1 -- ...`, `dply logs my-api`), **never seeing or handling credentials**.

---

## 🎯 Who Is It For?

- **Developers using AI coding agents** (Cursor, Claude Code, Codex, Antigravity, etc.) who want to safely delegate deploys, log inspection, and VPS maintenance.
- **Indie hackers, freelancers, and lean teams** running multiple projects on VPS servers who want consistent builds, hooks, and uploads without heavy CI/CD pipelines.
- **Anyone who values speed and simplicity:** a single native executable (no Electron, no Node, no external OpenSSL) that works equally well via GUI or terminal automation.

---

## ✨ Features

- **Single binary (GUI + CLI simultaneously):**
  - Run the executable with no arguments (or `dply ui`) to launch the **lightweight GUI** — manage servers, apps, and hooks, run one-click deploys, inspect logs, browse and transfer files over **SFTP**, scan local network hosts, and run quick commands.
  - Pass any subcommand in the terminal (`dply deploy`, `dply exec`, `dply logs`, etc.) to run in **headless CLI mode**, ideal for AI agents and scripts.
  - Powered by **SQLite in WAL mode**, so GUI and CLI work concurrently without lock conflicts.
- **Protected credentials:**
  - Passwords and passphrases live exclusively in the **OS native keyring** (Windows Credential Manager, macOS Keychain, Linux Secret Service).
  - No read command or log file ever prints credentials.
- **AI-First experience:**
  - `dply --agent` outputs a compact, structured manual teaching any AI agent how to discover servers/apps and operate DplyAgent safely.
  - `dply prompt` (and the **"Copy AI Prompt"** buttons in the GUI at General, Server, and App levels) generates a ready-to-paste prompt with the exact binary path and commands.
  - Structured `--json` output for reliable parsing by AI agents and scripts.
- **Git-aware smart deploys (`--scope`):**
  - `all`: uploads the entire local directory (ignoring `.git`).
  - `git-tracked`: uploads only Git-tracked files — avoids leaking `.env` or `.gitignore` entries.
  - `git-modified`: uploads only uncommitted modified files.
  - `git-commits --commits <id1,id2>`: uploads only files changed in specific commits.
- **Full pipeline with Hooks, Dry-Run, and History:**
  - Run commands before and after upload both locally and remotely, preview the deploy plan with `--dry-run`, and review past deploys with `dply history`.
- **Complete VPS operations:**
  - Execute remote commands (`dply exec`), stream live logs (`dply logs -f`), open interactive SSH sessions in your native terminal (`dply ssh`), and manage files via SFTP in the GUI.
- **Automatic local audit trail:**
  - Every CLI/agent action and server response is logged to `<binary_dir>/log/log.log` with automatic **1 MB** rotation and retention of the last **5 files** (never logging credentials).

---

## 🤖 How It Works with AI Agents

After registering your server via the GUI (or terminal), simply ask your AI agent:

- *"Deploy this application using DplyAgent"*
- *"Check the latest production logs on server `prod-1`"*
- *"Set up this new API on server `prod-1` using DplyAgent"*

The agent runs `dply --agent` (or uses the prompt copied from the GUI) and operates autonomously:
1. Discovers configured servers and apps (`dply server list --json`, `dply app list --json`).
2. Runs `dply deploy`, `dply exec`, `dply logs`, and `dply history` using aliases only.
3. Verifies the outcome — with full local audit logging and zero credential exposure.

---

## ⌨️ CLI Commands

> **Tip:** Release binaries are named `dply_linux`, `dply_macos`, and `dply_win.exe`. The examples below use `dply` for brevity — feel free to rename the binary or add it to your `PATH`.

### Graphical Interface & AI Guide
```bash
dply                                            # Launch the graphical user interface (GUI)
dply ui                                         # Launch the GUI explicitly
dply --agent                                    # Print the structured manual for AI agents
dply prompt [--server <alias>] [--app <name>]   # Generate a ready-to-paste prompt for your AI agent
dply export [backup.json]                       # Export servers and applications to JSON (never exports credentials)
dply import <backup.json> [--overwrite]         # Import servers and applications from a JSON file
```

### Servers
```bash
dply server add <alias> --host <ip> --user <username> [--port 22] [--auth password|ssh-key|ssh-agent|none] [--key-path <path>]
dply server list [--json]                       # List registered servers (never prints credentials)
dply server edit <alias>                        # Edit host, port, user, or credential
dply server remove <alias>                      # Remove server and delete its credential from the keyring
dply server test <alias>                        # Test SSH connectivity and authentication
```

**Supported authentication methods (`--auth`):**
- `password`: password stored in the OS native keyring.
- `ssh-key`: private key file (`id_ed25519`, `.pem`, etc.), with optional passphrase stored in the OS keyring.
- `ssh-agent`: delegates authentication to the system SSH agent.
- `none`: connect without a credential stored in DplyAgent.

### Applications
```bash
dply app add <name> --server <alias> --local-path <local_dir> --remote-path <remote_dir>
dply app list [--server <alias>] [--json]
dply app show <name> [--json]                   # Show application configuration and hooks
dply app edit <name>                            # Edit paths, server, log command, and hooks
dply app remove <name>                          # Remove application
```

### Deploy, Logs, History & Remote Execution
```bash
dply deploy <app> [--scope all|git-tracked|git-modified|git-commits] [--commits <h1,h2>] [--dry-run]
dply history <app> [--limit 20] [--json]        # Show deploy history for an application
dply logs <app> [-f|--follow]                   # View or follow application logs
dply exec <server> -- <command>                 # Run a remote command over SSH
dply ssh <server>                               # Open an interactive SSH session in the native terminal
```

### Deploy Hooks
Each application supports 4 configurable stages:

| Stage | Runs On | Example |
| --- | --- | --- |
| `pre_deploy_local` | Local machine | `npm run build`, `cargo build --release` |
| `pre_deploy_remote` | VPS server | Backup current release, stop service |
| `post_deploy_remote` | VPS server | Run migrations, `systemctl restart app`, `docker compose up -d` |
| `post_deploy_local` | Local machine | Clean temporary files, send notification |

---

## 🛠️ Tech Stack

Built 100% in **Rust** (edition 2024) for a single, fast executable with zero runtime dependencies:

- **CLI:** `clap`
- **GUI:** `eframe` / `egui`
- **SSH / SFTP:** `russh` + `russh-sftp` on `tokio`
- **Local database:** `rusqlite` (embedded SQLite in WAL mode)
- **Credential vault:** `keyring` + `rpassword`

---

## 📦 Download and Build

### Download Prebuilt Binaries
Grab the latest prebuilt binary for **Linux (`dply_linux`)**, **macOS (`dply_macos`)**, or **Windows (`dply_win.exe`)** from the **[Releases](https://github.com/vagnervrds/DplyAgent/releases/latest)** page.

### Build from Source

**Prerequisites:** [Rust](https://www.rust-lang.org/tools/install) (current stable toolchain supporting Rust 2024).

```bash
git clone https://github.com/vagnervrds/DplyAgent.git
cd DplyAgent
cargo build --release
```
The compiled binary will be placed at `target/release/dply` (or `target\release\dply.exe` on Windows).

### Build with Helper Scripts
The repository includes helper scripts that build in release mode and output a single binary per OS into `dist/`:

- **Linux / macOS:**
  ```bash
  ./scripts/build.sh
  # Outputs dist/dply_linux or dist/dply_macos
  ```
- **Windows (PowerShell):**
  ```powershell
  .\scripts\build.ps1
  # Outputs dist\dply_win.exe
  ```

---

## 🤝 Contributing

This is an open project and **contributions of every kind are welcome** — code, bug fixes, feature ideas, UI/UX improvements, documentation, translations, or testing across platforms.

How to contribute:
1. **Fork** the repository.
2. Create a branch for your change (`git checkout -b feat/my-improvement`).
3. Make your changes and verify locally (`cargo test` / `cargo build --release`).
4. Open a **Pull Request** describing what changed and why.

Feel free to open an *Issue* if you find a bug or want to discuss an idea before implementing it.

---

## 📄 License

Distributed under the **[MIT](LICENSE)** License — you are free to use, copy, modify, distribute, and incorporate this project for **any purpose** (personal, educational, or commercial).
