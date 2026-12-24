use crate::logger::AuditLogger;
use crate::models::{AuthType, Server};
use crate::secrets;
use anyhow::{Context, Result, anyhow};
use crossterm::terminal::{self, disable_raw_mode, enable_raw_mode};
use russh::client::{self, Handle};
use russh::keys::{PrivateKeyWithHashAlg, load_secret_key};
use russh::{ChannelMsg, Disconnect};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;

pub struct ClientHandler;

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::ssh_key::PublicKey,
    ) -> std::result::Result<bool, Self::Error> {
        // TODO: Add known_hosts verification / TOFU prompt in a future hardening pass.
        Ok(true)
    }
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        if let Some(base) = directories::BaseDirs::new() {
            return base.home_dir().join(rest);
        }
    }
    PathBuf::from(path)
}

pub async fn connect(server: &Server) -> Result<Handle<ClientHandler>> {
    connect_with_secret_override(server, None).await
}

pub async fn connect_with_secret_override(
    server: &Server,
    secret_override: Option<&str>,
) -> Result<Handle<ClientHandler>> {
    let config = Arc::new(client::Config {
        inactivity_timeout: Some(Duration::from_secs(300)),
        ..Default::default()
    });

    let addr = (server.host.as_str(), server.port);
    let mut session = client::connect(config, addr, ClientHandler)
        .await
        .with_context(|| format!("failed to connect to {}:{}", server.host, server.port))?;

    let authenticated = match server.auth_type {
        AuthType::Password => {
            let password = if let Some(s) = secret_override {
                s.to_string()
            } else {
                let key = server
                    .credential_key
                    .as_deref()
                    .ok_or_else(|| anyhow!("server '{}' has no password stored in OS keyring", server.alias))?;
                secrets::get_secret(key)?
                    .ok_or_else(|| anyhow!("password not found in OS keyring for '{}'", server.alias))?
            };
            session
                .authenticate_password(&server.username, password)
                .await
                .context("SSH password authentication failed")?
                .success()
        }
        AuthType::SshKey => {
            let key_path_str = server
                .key_path
                .as_deref()
                .ok_or_else(|| anyhow!("server '{}' is missing key_path", server.alias))?;
            let key_path = expand_tilde(key_path_str);
            let passphrase = if let Some(s) = secret_override {
                if s.is_empty() { None } else { Some(s.to_string()) }
            } else {
                match server.credential_key.as_deref() {
                    Some(k) => secrets::get_secret(k)?,
                    None => None,
                }
            };
            let key_pair = load_secret_key(&key_path, passphrase.as_deref())
                .with_context(|| format!("failed to load SSH private key from {}", key_path.display()))?;
            let best_hash = session
                .best_supported_rsa_hash()
                .await
                .ok()
                .flatten()
                .flatten();
            session
                .authenticate_publickey(
                    &server.username,
                    PrivateKeyWithHashAlg::new(Arc::new(key_pair), best_hash),
                )
                .await
                .context("SSH public key authentication failed")?
                .success()
        }
        AuthType::SshAgent => {
            return Err(anyhow!(
                "auth_type 'ssh_agent' is not yet supported on this platform; use 'ssh-key' or 'password'"
            ));
        }
        AuthType::None => session
            .authenticate_none(&server.username)
            .await
            .context("SSH none authentication failed")?
            .success(),
    };

    if !authenticated {
        return Err(anyhow!(
            "authentication rejected by server '{}' ({}@{}:{})",
            server.alias,
            server.username,
            server.host,
            server.port
        ));
    }

    Ok(session)
}

pub async fn test_connection(server: &Server, logger: &AuditLogger) -> Result<()> {
    test_connection_with_secret(server, None, logger).await
}

pub async fn test_connection_with_secret(
    server: &Server,
    secret_override: Option<&str>,
    logger: &AuditLogger,
) -> Result<()> {
    let _ = logger.log(
        "SSH",
        &format!(
            "testing connection to '{}' ({}@{}:{})",
            server.alias, server.username, server.host, server.port
        ),
    );
    let session = connect_with_secret_override(server, secret_override).await?;
    let _ = session
        .disconnect(Disconnect::ByApplication, "connection test complete", "en")
        .await;
    let _ = logger.log("SSH", &format!("connection test succeeded for '{}'", server.alias));
    Ok(())
}

pub async fn exec_command(server: &Server, command: &str, logger: &AuditLogger) -> Result<u32> {
    let _ = logger.log("EXEC", &format!("[{}] $ {}", server.alias, command));

    let session = connect(server).await?;
    let mut channel = session
        .channel_open_session()
        .await
        .context("failed to open SSH session channel")?;
    channel
        .exec(true, command)
        .await
        .context("failed to execute remote command")?;

    let mut exit_code: u32 = 0;
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();

    while let Some(msg) = channel.wait().await {
        match msg {
            ChannelMsg::Data { data } => {
                let text = String::from_utf8_lossy(&data);
                let _ = stdout.write_all(&data);
                let _ = stdout.flush();
                let trimmed = text.trim_end_matches(&['\r', '\n'][..]);
                if !trimmed.is_empty() {
                    let _ = logger.log("SERVER_OUT", &format!("[{}] {}", server.alias, trimmed));
                }
            }
            ChannelMsg::ExtendedData { data, .. } => {
                let text = String::from_utf8_lossy(&data);
                let _ = stderr.write_all(&data);
                let _ = stderr.flush();
                let trimmed = text.trim_end_matches(&['\r', '\n'][..]);
                if !trimmed.is_empty() {
                    let _ = logger.log("SERVER_ERR", &format!("[{}] {}", server.alias, trimmed));
                }
            }
            ChannelMsg::ExitStatus { exit_status } => {
                exit_code = exit_status;
            }
            ChannelMsg::Close => break,
            _ => {}
        }
    }

    let _ = session
        .disconnect(Disconnect::ByApplication, "exec complete", "en")
        .await;
    let _ = logger.log(
        "EXEC",
        &format!("[{}] exit_status={}", server.alias, exit_code),
    );
    Ok(exit_code)
}

pub async fn interactive_shell(server: &Server, logger: &AuditLogger) -> Result<u32> {
    let _ = logger.log("SSH", &format!("[{}] opening interactive shell", server.alias));

    let session = connect(server).await?;
    let mut channel = session
        .channel_open_session()
        .await
        .context("failed to open SSH session channel")?;

    let (cols, rows) = terminal::size().unwrap_or((120, 30));
    channel
        .request_pty(false, "xterm-256color", cols as u32, rows as u32, 0, 0, &[])
        .await
        .context("failed to request PTY")?;
    channel
        .request_shell(false)
        .await
        .context("failed to request interactive shell")?;

    enable_raw_mode().context("failed to enable terminal raw mode")?;
    let result = run_shell_loop(&mut channel).await;
    let _ = disable_raw_mode();

    let _ = session
        .disconnect(Disconnect::ByApplication, "shell closed", "en")
        .await;
    let _ = logger.log("SSH", &format!("[{}] interactive shell closed", server.alias));

    result
}

async fn run_shell_loop(channel: &mut russh::Channel<client::Msg>) -> Result<u32> {
    let mut stdin = tokio::io::stdin();
    let mut stdout = io::stdout();
    let mut buf = [0u8; 1024];
    let mut exit_code = 0u32;

    loop {
        tokio::select! {
            read_res = stdin.read(&mut buf) => {
                match read_res {
                    Ok(0) => {
                        let _ = channel.eof().await;
                        break;
                    }
                    Ok(n) => {
                        channel.data(&buf[..n]).await?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        stdout.write_all(&data)?;
                        stdout.flush()?;
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        stdout.write_all(&data)?;
                        stdout.flush()?;
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        exit_code = exit_status;
                    }
                    Some(ChannelMsg::Close) | None => break,
                    _ => {}
                }
            }
        }
    }

    Ok(exit_code)
}
