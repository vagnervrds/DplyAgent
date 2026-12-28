mod agent_guide;
mod cli;
mod db;
mod deploy;
mod gui;
mod logger;
mod models;
mod net_scan;
mod secrets;
mod sftp_ops;
mod ssh;
mod terminal;
mod updater;

use anyhow::{Context, Result, anyhow};
use clap::Parser;
use cli::{AppAction, AppAddArgs, AppEditArgs, Cli, Commands, ServerAction, ServerAddArgs, ServerEditArgs};
use db::Database;
use logger::AuditLogger;
use models::{AuthType, NewApp, NewServer, UpdateApp, UpdateServer};
use std::io::{self, Read};

fn main() -> Result<()> {
    updater::cleanup_old_executable();
    let cli = Cli::parse();
    let logger = AuditLogger::next_to_binary()?;

    if cli.agent {
        let _ = logger.log("CLI", "dply --agent");
        println!("{}", agent_guide::AGENT_GUIDE);
        return Ok(());
    }

    let Some(command) = cli.command else {
        let _ = logger.log("GUI", "launching lightweight GUI (no args)");
        return gui::run_gui();
    };

    if matches!(command, Commands::Ui) {
        let _ = logger.log("GUI", "launching lightweight GUI (dply ui)");
        return gui::run_gui();
    }

    let rt = tokio::runtime::Runtime::new().context("failed to initialize async runtime")?;
    rt.block_on(run_cli_command(command, &logger))
}

async fn run_cli_command(command: Commands, logger: &AuditLogger) -> Result<()> {
    let db = Database::open_default()?;

    match command {
        Commands::Ui => unreachable!(),
        Commands::Server { action } => handle_server(&db, logger, action).await,
        Commands::App { action } => handle_app(&db, logger, action),
        Commands::Exec { server, command } => {
            let srv = db
                .get_server_by_alias(&server)?
                .ok_or_else(|| anyhow!("servidor '{}' não encontrado", server))?;
            let cmd_str = command.join(" ");
            let code = ssh::exec_command(&srv, &cmd_str, logger).await?;
            if code != 0 {
                std::process::exit(code as i32);
            }
            Ok(())
        }
        Commands::Logs { app, follow } => {
            let app_cfg = db
                .get_app_by_name(&app)?
                .ok_or_else(|| anyhow!("aplicação '{}' não encontrada", app))?;
            let srv = db
                .get_server_by_alias(&app_cfg.server_alias)?
                .ok_or_else(|| anyhow!("servidor '{}' não encontrado", app_cfg.server_alias))?;
            let mut log_cmd = app_cfg
                .log_command
                .ok_or_else(|| anyhow!("aplicação '{}' não tem --log-command configurado", app))?;
            if follow && !log_cmd.contains(" -f") && !log_cmd.contains("--follow") {
                log_cmd.push_str(" -f");
            }
            let code = ssh::exec_command(&srv, &log_cmd, logger).await?;
            if code != 0 {
                std::process::exit(code as i32);
            }
            Ok(())
        }
        Commands::Ssh { server } => {
            let srv = db
                .get_server_by_alias(&server)?
                .ok_or_else(|| anyhow!("servidor '{}' não encontrado", server))?;
            let code = ssh::interactive_shell(&srv, logger).await?;
            if code != 0 {
                std::process::exit(code as i32);
            }
            Ok(())
        }
        Commands::Deploy {
            app,
            scope,
            commits,
            dry_run,
        } => {
            let app_cfg = db
                .get_app_by_name(&app)?
                .ok_or_else(|| anyhow!("aplicação '{}' não encontrada", app))?;
            let srv = db
                .get_server_by_alias(&app_cfg.server_alias)?
                .ok_or_else(|| anyhow!("servidor '{}' não encontrado", app_cfg.server_alias))?;
            deploy::run_deploy(&db, &app_cfg, &srv, scope, &commits, dry_run, logger).await
        }
        Commands::Pull {
            server,
            paths,
            json,
        } => {
            let srv = db
                .get_server_by_alias(&server)?
                .ok_or_else(|| anyhow!("servidor '{}' não encontrado", server))?;
            let (remote_sources, local_dest) = paths
                .split_last()
                .map(|(last, init)| (init, last.as_str()))
                .ok_or_else(|| anyhow!("informe ao menos um caminho remoto e o destino local"))?;
            let summary =
                sftp_ops::pull_paths(&srv, remote_sources, local_dest, logger).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                for f in &summary.files {
                    println!(
                        "  [pull] {}:{} -> {} ({} bytes, {} ms)",
                        srv.alias, f.source, f.destination, f.size_bytes, f.duration_ms
                    );
                }
                println!(
                    "Download SFTP concluído de '{}': {} arquivo(s), {} bytes em {} ms.",
                    srv.alias, summary.file_count, summary.total_bytes, summary.duration_ms
                );
            }
            Ok(())
        }
        Commands::Push {
            server,
            paths,
            json,
        } => {
            let srv = db
                .get_server_by_alias(&server)?
                .ok_or_else(|| anyhow!("servidor '{}' não encontrado", server))?;
            let (local_sources, remote_dest) = paths
                .split_last()
                .map(|(last, init)| (init, last.as_str()))
                .ok_or_else(|| anyhow!("informe ao menos um caminho local e o destino remoto"))?;
            let summary =
                sftp_ops::push_paths(&srv, local_sources, remote_dest, logger).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&summary)?);
            } else {
                for f in &summary.files {
                    println!(
                        "  [push] {} -> {}:{} ({} bytes, {} ms)",
                        f.source, srv.alias, f.destination, f.size_bytes, f.duration_ms
                    );
                }
                println!(
                    "Upload SFTP concluído para '{}': {} arquivo(s), {} bytes em {} ms.",
                    srv.alias, summary.file_count, summary.total_bytes, summary.duration_ms
                );
            }
            Ok(())
        }
        Commands::History { app, limit, json } => {
            let _ = logger.log("CLI", &format!("history {app}"));
            let app_cfg = db
                .get_app_by_name(&app)?
                .ok_or_else(|| anyhow!("aplicação '{}' não encontrada", app))?;
            let records = db.list_deploy_history(app_cfg.id, limit)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&records)?);
            } else if records.is_empty() {
                println!("Nenhum deploy registrado para '{}'.", app);
            } else {
                for r in records {
                    println!(
                        "#{} [{}] inicio={} fim={} {}",
                        r.id,
                        r.status,
                        r.started_at,
                        r.finished_at.as_deref().unwrap_or("-"),
                        r.summary.as_deref().unwrap_or("")
                    );
                }
            }
            Ok(())
        }
        Commands::Prompt { server, app } => {
            let _ = logger.log("CLI", "prompt");
            if let Some(app_name) = app {
                let app_cfg = db
                    .get_app_by_name(&app_name)?
                    .ok_or_else(|| anyhow!("aplicação '{}' não encontrada", app_name))?;
                println!("{}", agent_guide::build_app_prompt(&app_cfg));
            } else if let Some(srv_alias) = server {
                let srv = db
                    .get_server_by_alias(&srv_alias)?
                    .ok_or_else(|| anyhow!("servidor '{}' não encontrado", srv_alias))?;
                println!("{}", agent_guide::build_server_prompt(&srv));
            } else {
                println!("{}", agent_guide::build_general_prompt());
            }
            Ok(())
        }
        Commands::Update { check, json } => {
            let _ = logger.log("CLI", if check { "update --check" } else { "update" });
            let res = tokio::task::spawn_blocking(updater::check_for_update)
                .await
                .context("update check task panicked")??;

            if json && check {
                println!("{}", serde_json::to_string_pretty(&res)?);
                return Ok(());
            }

            if !res.update_available {
                if json {
                    println!("{}", serde_json::to_string_pretty(&res)?);
                } else {
                    println!(
                        "DplyAgent já está na versão mais recente (v{}, Build #{}, remoto: Build #{}).",
                        res.current_version, res.current_build, res.latest_build
                    );
                }
                return Ok(());
            }

            if check {
                println!(
                    "Nova atualização disponível! Atual: Build #{} -> Novo: Build #{} (publicado em {}).",
                    res.current_build, res.latest_build, res.published_at
                );
                if let Some(ref asset) = res.asset {
                    println!(
                        "Pacote para {}: {} ({:.2} MB, sha256={})",
                        res.platform_key,
                        asset.asset,
                        asset.size_bytes as f64 / (1024.0 * 1024.0),
                        asset.sha256
                    );
                }
                println!("Execute `dply update` para baixar e atualizar automaticamente.");
                return Ok(());
            }

            println!(
                "Baixando atualização Build #{} -> Build #{} para '{}'...",
                res.current_build, res.latest_build, res.platform_key
            );
            let res_clone = res.clone();
            let logger_clone = logger.clone();
            let updated_path = tokio::task::spawn_blocking(move || {
                let mut last_pct: u64 = 999;
                updater::apply_update_to_current_exe(&res_clone, &logger_clone, |done, total| {
                    if total > 0 {
                        let pct = (done * 100) / total;
                        if pct != last_pct && (pct % 10 == 0 || done == total) {
                            last_pct = pct;
                            println!(
                                "  Progresso: {:>3}% ({:.2} / {:.2} MB)",
                                pct,
                                done as f64 / (1024.0 * 1024.0),
                                total as f64 / (1024.0 * 1024.0)
                            );
                        }
                    }
                })
            })
            .await
            .context("update apply task panicked")??;

            if json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!(
                    "Atualização concluída com sucesso para o Build #{} em '{}'!",
                    res.latest_build,
                    updated_path.display()
                );
            }
            Ok(())
        }
        Commands::Export { file } => {
            if let Some(mut path) = file {
                if path.extension().is_none() {
                    path.set_extension("json");
                }
                let _ = logger.log("CLI", &format!("export {}", path.display()));
                let bundle = db.export_to_file(&path)?;
                println!(
                    "Exportado com sucesso: {} servidor(es) e {} aplicação(ões) em '{}'.",
                    bundle.servers.len(),
                    bundle.apps.len(),
                    path.display()
                );
            } else {
                let _ = logger.log("CLI", "export (stdout)");
                println!("{}", db.export_json_pretty()?);
            }
            Ok(())
        }
        Commands::Import {
            file,
            overwrite,
            json,
        } => {
            let _ = logger.log(
                "CLI",
                &format!("import {} (overwrite={overwrite})", file.display()),
            );
            let mut report = db.import_from_file(&file, overwrite)?;

            if !report.servers_missing_credentials.is_empty() {
                let mut still_missing = Vec::new();
                for alias in &report.servers_missing_credentials {
                    let key = secrets::credential_key_for_server(alias);
                    if matches!(secrets::get_secret(&key), Ok(Some(ref s)) if !s.is_empty()) {
                        let _ = db.update_server(
                            alias,
                            &UpdateServer {
                                credential_key: Some(Some(key)),
                                ..Default::default()
                            },
                        );
                    } else {
                        still_missing.push(alias.clone());
                    }
                }
                report.servers_missing_credentials = still_missing;
            }

            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "Importação concluída de '{}': servidores (+{} novos, ~{} atualizados, ={} mantidos), aplicações (+{} novas, ~{} atualizadas, ={} mantidas).",
                    file.display(),
                    report.servers_added,
                    report.servers_updated,
                    report.servers_skipped,
                    report.apps_added,
                    report.apps_updated,
                    report.apps_skipped
                );
                if !report.servers_missing_credentials.is_empty() {
                    println!(
                        "Nota de segurança: cadastre a senha/passphrase neste computador via GUI (Editar) ou `dply server edit <alias> --update-credential` para: {}.",
                        report.servers_missing_credentials.join(", ")
                    );
                }
            }
            Ok(())
        }
    }
}

fn read_secret(prompt: &str, from_stdin: bool) -> Result<String> {
    if from_stdin {
        let mut buf = String::new();
        io::stdin()
            .read_to_string(&mut buf)
            .context("failed to read credential from stdin")?;
        Ok(buf.trim_end_matches(&['\r', '\n'][..]).to_string())
    } else {
        rpassword::prompt_password(prompt).context("failed to read credential interactively")
    }
}

async fn handle_server(db: &Database, logger: &AuditLogger, action: ServerAction) -> Result<()> {
    match action {
        ServerAction::Add(args) => add_server(db, logger, args),
        ServerAction::List { json } => {
            let _ = logger.log("CLI", "server list");
            let servers = db.list_servers()?;
            if json {
                println!("{}", serde_json::to_string_pretty(&servers)?);
            } else if servers.is_empty() {
                println!("Nenhum servidor cadastrado.");
            } else {
                for s in servers {
                    println!(
                        "{:<16} {:<24} port={:<5} user={:<12} auth={}",
                        s.alias, s.host, s.port, s.username, s.auth_type
                    );
                }
            }
            Ok(())
        }
        ServerAction::Edit(args) => edit_server(db, logger, args),
        ServerAction::Remove { alias } => {
            let _ = logger.log("CLI", &format!("server remove {alias}"));
            match db.remove_server(&alias)? {
                Some(removed) => {
                    if let Some(cred_key) = removed.credential_key {
                        secrets::delete_secret(&cred_key)?;
                    }
                    println!("Servidor '{}' removido.", alias);
                    Ok(())
                }
                None => Err(anyhow!("servidor '{}' não encontrado", alias)),
            }
        }
        ServerAction::Test { alias } => {
            let srv = db
                .get_server_by_alias(&alias)?
                .ok_or_else(|| anyhow!("servidor '{}' não encontrado", alias))?;
            ssh::test_connection(&srv, logger).await?;
            println!("Conexão SSH com '{}' bem-sucedida!", alias);
            Ok(())
        }
    }
}

fn add_server(db: &Database, logger: &AuditLogger, args: ServerAddArgs) -> Result<()> {
    let _ = logger.log(
        "CLI",
        &format!(
            "server add {} (host={}, port={}, user={}, auth={})",
            args.alias, args.host, args.port, args.user, args.auth
        ),
    );

    let credential_key = match args.auth {
        AuthType::Password => {
            let secret = read_secret("Senha SSH: ", args.password_stdin)?;
            if secret.is_empty() {
                return Err(anyhow!("senha não pode ser vazia para --auth password"));
            }
            let key = secrets::credential_key_for_server(&args.alias);
            secrets::set_secret(&key, &secret)?;
            Some(key)
        }
        AuthType::SshKey => {
            if args.key_path.is_none() {
                return Err(anyhow!("--key-path é obrigatório quando --auth ssh-key"));
            }
            let passphrase = read_secret(
                "Passphrase da chave SSH (deixe vazio se não houver): ",
                args.password_stdin,
            )?;
            if passphrase.is_empty() {
                None
            } else {
                let key = secrets::credential_key_for_server(&args.alias);
                secrets::set_secret(&key, &passphrase)?;
                Some(key)
            }
        }
        AuthType::SshAgent | AuthType::None => None,
    };

    let server = db.add_server(&NewServer {
        alias: args.alias,
        host: args.host,
        port: args.port,
        username: args.user,
        auth_type: args.auth,
        key_path: args.key_path,
        credential_key,
    })?;

    println!(
        "Servidor '{}' cadastrado ({}@{}:{}, auth={}).",
        server.alias, server.username, server.host, server.port, server.auth_type
    );
    Ok(())
}

fn edit_server(db: &Database, logger: &AuditLogger, args: ServerEditArgs) -> Result<()> {
    let _ = logger.log("CLI", &format!("server edit {}", args.alias));

    let existing = db
        .get_server_by_alias(&args.alias)?
        .ok_or_else(|| anyhow!("servidor '{}' não encontrado", args.alias))?;

    let new_alias = args
        .rename
        .as_deref()
        .map(str::trim)
        .map(ToOwned::to_owned);
    if let Some(ref alias) = new_alias {
        if alias.is_empty() {
            return Err(anyhow!("novo alias do servidor não pode ser vazio"));
        }
    }

    let target_alias = new_alias.as_deref().unwrap_or(&args.alias);
    let mut old_key_to_delete: Option<String> = None;

    let credential_key = if args.update_credential {
        let secret = read_secret(
            "Nova credencial (senha/passphrase, vazio para remover): ",
            args.password_stdin,
        )?;
        let key = secrets::credential_key_for_server(target_alias);
        if secret.is_empty() {
            secrets::delete_secret(&key)?;
            if let Some(old_key) = existing.credential_key.as_deref() {
                if old_key != key {
                    old_key_to_delete = Some(old_key.to_string());
                }
            }
            Some(None)
        } else {
            secrets::set_secret(&key, &secret)?;
            if let Some(old_key) = existing.credential_key.as_deref() {
                if old_key != key {
                    old_key_to_delete = Some(old_key.to_string());
                }
            }
            Some(Some(key))
        }
    } else if target_alias != args.alias {
        if let Some(old_key) = existing.credential_key.as_deref() {
            let new_key = secrets::credential_key_for_server(target_alias);
            if old_key != new_key {
                if let Some(secret) = secrets::get_secret(old_key)? {
                    secrets::set_secret(&new_key, &secret)?;
                    old_key_to_delete = Some(old_key.to_string());
                    Some(Some(new_key))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let updated = db.update_server(
        &args.alias,
        &UpdateServer {
            alias: new_alias,
            host: args.host,
            port: args.port,
            username: args.user,
            auth_type: args.auth,
            key_path: args.key_path.map(Some),
            credential_key,
        },
    )?;

    if let Some(old_key) = old_key_to_delete {
        let _ = secrets::delete_secret(&old_key);
    }

    println!(
        "Servidor '{}' atualizado ({}@{}:{}, auth={}).",
        updated.alias, updated.username, updated.host, updated.port, updated.auth_type
    );
    Ok(())
}

fn handle_app(db: &Database, logger: &AuditLogger, action: AppAction) -> Result<()> {
    match action {
        AppAction::Add(args) => add_app(db, logger, args),
        AppAction::List { server, json } => {
            let _ = logger.log("CLI", "app list");
            let apps = db.list_apps(server.as_deref())?;
            if json {
                println!("{}", serde_json::to_string_pretty(&apps)?);
            } else if apps.is_empty() {
                println!("Nenhuma aplicação cadastrada.");
            } else {
                for a in apps {
                    println!(
                        "{:<16} server={:<12} local={} -> remote={}",
                        a.name, a.server_alias, a.local_path, a.remote_path
                    );
                }
            }
            Ok(())
        }
        AppAction::Show { name, json } => {
            let _ = logger.log("CLI", &format!("app show {name}"));
            let app = db
                .get_app_by_name(&name)?
                .ok_or_else(|| anyhow!("aplicação '{}' não encontrada", name))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&app)?);
            } else {
                println!("Aplicação:           {}", app.name);
                println!("Servidor:            {}", app.server_alias);
                println!("Caminho local:       {}", app.local_path);
                println!("Caminho remoto:      {}", app.remote_path);
                println!("Método de deploy:    {}", app.deploy_method);
                println!(
                    "Pre-deploy local:    {}",
                    app.pre_deploy_local.as_deref().unwrap_or("-")
                );
                println!(
                    "Pre-deploy remoto:   {}",
                    app.pre_deploy_remote.as_deref().unwrap_or("-")
                );
                println!(
                    "Post-deploy remoto:  {}",
                    app.post_deploy_remote.as_deref().unwrap_or("-")
                );
                println!(
                    "Post-deploy local:   {}",
                    app.post_deploy_local.as_deref().unwrap_or("-")
                );
                println!(
                    "Comando de logs:     {}",
                    app.log_command.as_deref().unwrap_or("-")
                );
            }
            Ok(())
        }
        AppAction::Edit(args) => edit_app(db, logger, args),
        AppAction::Remove { name } => {
            let _ = logger.log("CLI", &format!("app remove {name}"));
            if db.remove_app(&name)? {
                println!("Aplicação '{}' removida.", name);
                Ok(())
            } else {
                Err(anyhow!("aplicação '{}' não encontrada", name))
            }
        }
    }
}

fn add_app(db: &Database, logger: &AuditLogger, args: AppAddArgs) -> Result<()> {
    let _ = logger.log(
        "CLI",
        &format!("app add {} (server={})", args.name, args.server),
    );
    let server = db
        .get_server_by_alias(&args.server)?
        .ok_or_else(|| anyhow!("servidor '{}' não encontrado", args.server))?;

    let app = db.add_app(&NewApp {
        name: args.name,
        server_id: server.id,
        local_path: args.local_path,
        remote_path: args.remote_path,
        deploy_method: args.method,
        pre_deploy_local: args.pre_deploy_local,
        pre_deploy_remote: args.pre_deploy_remote,
        post_deploy_remote: args.post_deploy_remote,
        post_deploy_local: args.post_deploy_local,
        log_command: args.log_command,
    })?;

    println!(
        "Aplicação '{}' cadastrada no servidor '{}'.",
        app.name, app.server_alias
    );
    Ok(())
}

fn edit_app(db: &Database, logger: &AuditLogger, args: AppEditArgs) -> Result<()> {
    let _ = logger.log("CLI", &format!("app edit {}", args.name));
    let server_id = if let Some(alias) = args.server {
        let srv = db
            .get_server_by_alias(&alias)?
            .ok_or_else(|| anyhow!("servidor '{}' não encontrado", alias))?;
        Some(srv.id)
    } else {
        None
    };

    let updated = db.update_app(
        &args.name,
        &UpdateApp {
            server_id,
            local_path: args.local_path,
            remote_path: args.remote_path,
            deploy_method: args.method,
            pre_deploy_local: args.pre_deploy_local.map(Some),
            pre_deploy_remote: args.pre_deploy_remote.map(Some),
            post_deploy_remote: args.post_deploy_remote.map(Some),
            post_deploy_local: args.post_deploy_local.map(Some),
            log_command: args.log_command.map(Some),
        },
    )?;

    println!(
        "Aplicação '{}' atualizada (servidor '{}').",
        updated.name, updated.server_alias
    );
    Ok(())
}
