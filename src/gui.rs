use crate::agent_guide;
use crate::db::Database;
use crate::deploy;
use crate::logger::AuditLogger;
use crate::models::{
    App, AuthType, DeployScope, ExportBundle, ImportReport, NewApp, NewServer, Server, UpdateApp,
    UpdateServer,
};
use crate::net_scan::{self, DiscoveredSsh};
use crate::secrets;
use crate::sftp_ops::{self, RemoteEntry};
use crate::ssh;
use crate::terminal;
use crate::updater::{self, UpdateCheckResult};
use anyhow::Result;
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TestState {
    Idle,
    Testing,
    Ok,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    En,
    PtBr,
}

impl Lang {
    fn t<'a>(self, en: &'a str, pt: &'a str) -> &'a str {
        match self {
            Lang::En => en,
            Lang::PtBr => pt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Servers,
    Apps,
    Sftp,
    ConsoleLogs,
    GitGuide,
}

enum BgEvent {
    Status(String),
    Error(String),
    TestResult { target: String, ok: bool, msg: String },
    SftpEntries(String, Vec<RemoteEntry>),
    ConsoleOutput(String),
    ScanResults(String, Vec<DiscoveredSsh>),
    UpdateCheckDone {
        silent: bool,
        result: std::result::Result<UpdateCheckResult, String>,
    },
    UpdateProgress {
        build: u64,
        downloaded: u64,
        total: u64,
    },
    UpdateApplied {
        build: u64,
        result: std::result::Result<PathBuf, String>,
    },
    ExportFilePicked(std::result::Result<Option<PathBuf>, String>),
    ImportFilePicked(std::result::Result<Option<PathBuf>, String>),
}

#[derive(Debug, Clone)]
struct PendingImportConflict {
    path: PathBuf,
    bundle: ExportBundle,
    srv_conflicts: Vec<String>,
    app_conflicts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FallbackFileMode {
    Export,
    Import,
}

#[derive(Debug, Clone)]
enum UpdateUiState {
    Idle,
    Checking,
    UpToDate { build: u64 },
    Available(UpdateCheckResult),
    Downloading {
        build: u64,
        downloaded: u64,
        total: u64,
    },
    RestartReady {
        build: u64,
        exe_path: PathBuf,
    },
}

#[cfg(windows)]
fn hide_console_if_double_clicked() {
    unsafe extern "system" {
        fn GetConsoleProcessList(lpdwProcessList: *mut u32, dwProcessCount: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    let mut pids = [0u32; 2];
    let count = unsafe { GetConsoleProcessList(pids.as_mut_ptr(), 2) };
    // Count == 1 means Windows spawned a dedicated console just for this double-clicked exe.
    if count == 1 {
        unsafe {
            FreeConsole();
        }
    }
}

const APP_ID: &str = "dplyagent";
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

#[cfg(target_os = "linux")]
fn ensure_linux_desktop_entry() {
    let Some(base) = directories::BaseDirs::new() else {
        return;
    };
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    let _ = ensure_linux_desktop_entry_in(base.data_local_dir(), &exe_path);
}

#[cfg(target_os = "linux")]
fn ensure_linux_desktop_entry_in(data_dir: &std::path::Path, exe_path: &std::path::Path) -> Result<()> {
    let icon_dir = data_dir.join("icons/hicolor/512x512/apps");
    let apps_dir = data_dir.join("applications");
    std::fs::create_dir_all(&icon_dir)?;
    std::fs::create_dir_all(&apps_dir)?;

    let icon_path = icon_dir.join(format!("{APP_ID}.png"));
    let icon_needs_write = match std::fs::read(&icon_path) {
        Ok(existing) => existing != APP_ICON_PNG,
        Err(_) => true,
    };
    if icon_needs_write {
        std::fs::write(&icon_path, APP_ICON_PNG)?;
    }

    let escaped_exe = exe_path
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    let desktop_content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=DplyAgent\n\
         Comment=VPS Deploy & AI Broker\n\
         Exec=\"{escaped_exe}\"\n\
         Icon={}\n\
         Terminal=false\n\
         Categories=Development;Utility;\n\
         StartupWMClass={APP_ID}\n",
        icon_path.display()
    );

    let desktop_path = apps_dir.join(format!("{APP_ID}.desktop"));
    let desktop_needs_write = match std::fs::read_to_string(&desktop_path) {
        Ok(existing) => existing != desktop_content,
        Err(_) => true,
    };
    if desktop_needs_write {
        std::fs::write(&desktop_path, desktop_content)?;
    }

    if icon_needs_write || desktop_needs_write {
        let _ = Command::new("update-desktop-database")
            .arg(&apps_dir)
            .output();
    }
    Ok(())
}

pub fn run_gui() -> Result<()> {
    #[cfg(windows)]
    hide_console_if_double_clicked();

    #[cfg(target_os = "linux")]
    ensure_linux_desktop_entry();

    let mut viewport = egui::ViewportBuilder::default()
        .with_app_id(APP_ID)
        .with_inner_size([780.0, 480.0])
        .with_min_inner_size([640.0, 400.0])
        .with_title("DplyAgent — VPS Deploy & AI Broker");

    if let Ok(icon) = eframe::icon_data::from_png_bytes(APP_ICON_PNG) {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "DplyAgent",
        options,
        Box::new(|cc| {
            let mut gui = DplyGui::new();
            gui.trigger_update_check(true, Some(cc.egui_ctx.clone()));
            Ok(Box::new(gui))
        }),
    )
    .map_err(|e| anyhow::anyhow!("failed to launch GUI: {e}"))
}

struct DplyGui {
    lang: Lang,
    tab: Tab,
    status: String,
    servers: Vec<Server>,
    apps: Vec<App>,
    tx: Sender<BgEvent>,
    rx: Receiver<BgEvent>,
    rt: tokio::runtime::Runtime,

    // Server form
    srv_editing: Option<String>,
    srv_alias: String,
    srv_host: String,
    srv_port: String,
    srv_user: String,
    srv_auth: AuthType,
    srv_key_path: String,
    srv_secret: String,

    // App form
    app_editing: Option<String>,
    app_name: String,
    app_server_alias: String,
    app_local_path: String,
    app_remote_path: String,
    app_pre_local: String,
    app_pre_remote: String,
    app_post_remote: String,
    app_post_local: String,
    app_log_cmd: String,

    // SFTP state (Dual-Pane: Local + Remote)
    sftp_local_path: String,
    sftp_local_entries: Vec<RemoteEntry>,
    sftp_server_alias: String,
    sftp_path: String,
    sftp_entries: Vec<RemoteEntry>,

    // Console & Logs state
    console_server_alias: String,
    console_cmd: String,
    console_output: String,
    audit_log_content: String,
    audit_log_auto_refresh: bool,
    audit_log_last_refresh: Instant,
    audit_log_scroll_to_bottom: bool,

    // Git Guide state
    git_version: Option<String>,
    git_user_name: String,
    git_user_email: String,

    // Network SSH scanner state
    scan_ports: String,
    scan_running: bool,
    scan_results: Vec<DiscoveredSsh>,

    // Visual SSH test feedback ("__form__" for form, or server alias)
    test_states: HashMap<String, TestState>,

    // Pending confirmation to remove a server with linked apps: (server_alias, linked_app_names)
    confirm_remove_server: Option<(String, Vec<String>)>,

    // Export / Import JSON state
    file_dialog_open: bool,
    pending_import_conflict: Option<PendingImportConflict>,
    fallback_file_modal: Option<(FallbackFileMode, String)>,

    // GitHub self-update state
    update_state: UpdateUiState,
    pending_close_for_restart: bool,
}

impl DplyGui {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
        let mut gui = Self {
            lang: Lang::PtBr,
            tab: Tab::Servers,
            status: "Ready / Pronto.".into(),
            servers: Vec::new(),
            apps: Vec::new(),
            tx,
            rx,
            rt,

            srv_editing: None,
            srv_alias: String::new(),
            srv_host: String::new(),
            srv_port: "22".into(),
            srv_user: "root".into(),
            srv_auth: AuthType::Password,
            srv_key_path: String::new(),
            srv_secret: String::new(),

            app_editing: None,
            app_name: String::new(),
            app_server_alias: String::new(),
            app_local_path: String::new(),
            app_remote_path: "/var/www/app".into(),
            app_pre_local: String::new(),
            app_pre_remote: String::new(),
            app_post_remote: String::new(),
            app_post_local: String::new(),
            app_log_cmd: String::new(),

            sftp_local_path: std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| ".".into()),
            sftp_local_entries: Vec::new(),
            sftp_server_alias: String::new(),
            sftp_path: "/".into(),
            sftp_entries: Vec::new(),

            console_server_alias: String::new(),
            console_cmd: "uname -a".into(),
            console_output: String::new(),
            audit_log_content: String::new(),
            audit_log_auto_refresh: true,
            audit_log_last_refresh: Instant::now(),
            audit_log_scroll_to_bottom: true,

            git_version: None,
            git_user_name: String::new(),
            git_user_email: String::new(),

            scan_ports: "22".into(),
            scan_running: false,
            scan_results: Vec::new(),
            test_states: HashMap::new(),
            confirm_remove_server: None,
            file_dialog_open: false,
            pending_import_conflict: None,
            fallback_file_modal: None,
            update_state: UpdateUiState::Idle,
            pending_close_for_restart: false,
        };
        gui.reload_data();
        gui.refresh_local_sftp();
        gui.refresh_audit_log();
        gui.refresh_git_status();
        gui
    }

    fn refresh_local_sftp(&mut self) {
        let path = PathBuf::from(self.sftp_local_path.trim());
        let mut entries = Vec::new();
        if let Ok(rd) = std::fs::read_dir(&path) {
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let meta = e.metadata();
                let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
                let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                entries.push(RemoteEntry { name, is_dir, size });
            }
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        self.sftp_local_entries = entries;
    }

    fn log_gui_error(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.status = msg.clone();
        if let Ok(logger) = AuditLogger::next_to_binary() {
            let _ = logger.log("GUI-ERROR", &msg);
        }
        self.refresh_audit_log();
    }

    fn reload_data(&mut self) {
        match Database::open_default() {
            Ok(db) => self.reload_data_from(&db),
            Err(e) => self.log_gui_error(format!("Error opening database: {e:#}")),
        }
    }

    fn reload_data_from(&mut self, db: &Database) {
        match db.list_servers() {
            Ok(srvs) => {
                let sync_alias = |current: &mut String, srvs: &[Server]| {
                    if current.is_empty() || !srvs.iter().any(|s| s.alias == *current) {
                        *current = srvs.first().map(|s| s.alias.clone()).unwrap_or_default();
                    }
                };
                sync_alias(&mut self.app_server_alias, &srvs);
                sync_alias(&mut self.sftp_server_alias, &srvs);
                sync_alias(&mut self.console_server_alias, &srvs);

                if let Some(editing) = &self.srv_editing {
                    if !srvs.iter().any(|s| s.alias == *editing) {
                        self.clear_server_form();
                    }
                }
                self.servers = srvs;
            }
            Err(e) => self.log_gui_error(format!("Error listing servers: {e:#}")),
        }
        match db.list_apps(None) {
            Ok(apps) => {
                if let Some(editing) = &self.app_editing {
                    if !apps.iter().any(|a| a.name == *editing) {
                        self.clear_app_form();
                    }
                }
                self.apps = apps;
            }
            Err(e) => self.log_gui_error(format!("Error listing applications: {e:#}")),
        }
    }

    fn on_tab_changed(&mut self) {
        self.reload_data();
        match self.tab {
            Tab::Sftp => self.refresh_local_sftp(),
            Tab::ConsoleLogs => {
                self.refresh_audit_log();
                self.audit_log_scroll_to_bottom = true;
            }
            Tab::GitGuide => self.refresh_git_status(),
            Tab::Servers | Tab::Apps => {}
        }
    }

    fn refresh_audit_log(&mut self) {
        self.audit_log_last_refresh = Instant::now();
        if let Ok(logger) = AuditLogger::next_to_binary() {
            let path = logger.active_log_path();
            let content = std::fs::read_to_string(&path)
                .unwrap_or_else(|_| format!("(Nenhum log encontrado em {})", path.display()));
            if content != self.audit_log_content {
                self.audit_log_content = content;
                if self.audit_log_auto_refresh {
                    self.audit_log_scroll_to_bottom = true;
                }
            }
        }
    }

    fn refresh_git_status(&mut self) {
        self.git_version = Command::new("git")
            .arg("--version")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

        if self.git_user_name.is_empty() {
            if let Ok(out) = Command::new("git")
                .args(["config", "--global", "user.name"])
                .output()
            {
                if out.status.success() {
                    self.git_user_name = String::from_utf8_lossy(&out.stdout).trim().to_string();
                }
            }
        }
        if self.git_user_email.is_empty() {
            if let Ok(out) = Command::new("git")
                .args(["config", "--global", "user.email"])
                .output()
            {
                if out.status.success() {
                    self.git_user_email = String::from_utf8_lossy(&out.stdout).trim().to_string();
                }
            }
        }
    }

    fn open_native_ssh_terminal(&mut self, alias: &str) {
        let exe = agent_guide::binary_path_display();
        let alias_owned = alias.to_string();
        let tx = self.tx.clone();
        self.status = format!("Opening native SSH terminal for '{alias}'...");

        std::thread::spawn(move || {
            match terminal::open_ssh_terminal(&exe, &alias_owned) {
                Ok(term_name) => {
                    let _ = tx.send(BgEvent::Status(format!(
                        "Native SSH terminal opened for '{alias_owned}' ({term_name})."
                    )));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(format!(
                        "Failed to open native terminal: {e}"
                    )));
                }
            }
        });
    }

    fn clear_server_form(&mut self) {
        self.srv_editing = None;
        self.srv_alias.clear();
        self.srv_host.clear();
        self.srv_port = "22".into();
        self.srv_user = "root".into();
        self.srv_auth = AuthType::Password;
        self.srv_key_path.clear();
        self.srv_secret.clear();
        self.test_states.remove("__form__");
    }

    fn clear_app_form(&mut self) {
        self.app_editing = None;
        self.app_name.clear();
        self.app_local_path.clear();
        self.app_remote_path = "/var/www/app".into();
        self.app_pre_local.clear();
        self.app_pre_remote.clear();
        self.app_post_remote.clear();
        self.app_post_local.clear();
        self.app_log_cmd.clear();
    }

    fn poll_events(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                BgEvent::Status(msg) => {
                    self.status = msg;
                    self.refresh_audit_log();
                }
                BgEvent::Error(msg) => {
                    self.log_gui_error(msg);
                }
                BgEvent::TestResult { target, ok, msg } => {
                    self.test_states.insert(
                        target,
                        if ok { TestState::Ok } else { TestState::Failed },
                    );
                    if ok {
                        self.status = msg;
                        self.refresh_audit_log();
                    } else {
                        self.log_gui_error(msg);
                    }
                }
                BgEvent::SftpEntries(path, entries) => {
                    self.sftp_path = path;
                    self.sftp_entries = entries;
                    self.status = "Diretório SFTP atualizado.".into();
                }
                BgEvent::ConsoleOutput(out) => {
                    self.console_output = out;
                    self.refresh_audit_log();
                }
                BgEvent::ScanResults(subnet, results) => {
                    self.scan_running = false;
                    self.status = format!(
                        "Scan {subnet}: {} SSH host(s) found.",
                        results.len()
                    );
                    self.scan_results = results;
                }
                BgEvent::UpdateCheckDone { silent, result } => match result {
                    Ok(info) => {
                        if info.update_available {
                            self.status = match self.lang {
                                Lang::En => format!(
                                    "New update available on GitHub: Build #{} (current: #{})!",
                                    info.latest_build, info.current_build
                                ),
                                Lang::PtBr => format!(
                                    "Nova atualização disponível no GitHub: Build #{} (atual: #{})!",
                                    info.latest_build, info.current_build
                                ),
                            };
                            self.update_state = UpdateUiState::Available(info);
                        } else {
                            self.update_state = UpdateUiState::UpToDate {
                                build: info.current_build,
                            };
                            if !silent {
                                self.status = match self.lang {
                                    Lang::En => format!(
                                        "You are already on the latest version (Build #{}).",
                                        info.current_build
                                    ),
                                    Lang::PtBr => format!(
                                        "Você já está na versão mais recente (Build #{}).",
                                        info.current_build
                                    ),
                                };
                            }
                        }
                    }
                    Err(err) => {
                        self.update_state = UpdateUiState::Idle;
                        if !silent {
                            self.log_gui_error(match self.lang {
                                Lang::En => format!("Update check failed: {err}"),
                                Lang::PtBr => format!("Falha ao verificar atualização: {err}"),
                            });
                        }
                    }
                },
                BgEvent::UpdateProgress {
                    build,
                    downloaded,
                    total,
                } => {
                    self.update_state = UpdateUiState::Downloading {
                        build,
                        downloaded,
                        total,
                    };
                }
                BgEvent::UpdateApplied { build, result } => match result {
                    Ok(exe_path) => {
                        self.refresh_audit_log();
                        if Command::new(&exe_path).spawn().is_ok() {
                            self.pending_close_for_restart = true;
                            self.status = match self.lang {
                                Lang::En => format!("Updated to Build #{build}! Restarting..."),
                                Lang::PtBr => {
                                    format!("Atualizado para o Build #{build}! Reiniciando...")
                                }
                            };
                        } else {
                            self.status = match self.lang {
                                Lang::En => format!(
                                    "Updated to Build #{build}! Click Restart to launch the new version."
                                ),
                                Lang::PtBr => format!(
                                    "Atualizado para o Build #{build}! Clique em Reiniciar para abrir a nova versão."
                                ),
                            };
                            self.update_state = UpdateUiState::RestartReady { build, exe_path };
                        }
                    }
                    Err(err) => {
                        self.update_state = UpdateUiState::Idle;
                        self.log_gui_error(match self.lang {
                            Lang::En => format!("Update failed: {err}"),
                            Lang::PtBr => format!("Falha na atualização: {err}"),
                        });
                    }
                },
                BgEvent::ExportFilePicked(res) => {
                    self.file_dialog_open = false;
                    match res {
                        Ok(Some(path)) => self.perform_export_to_path(&path),
                        Ok(None) => {
                            self.status = self
                                .lang
                                .t("Export cancelled.", "Exportação cancelada.")
                                .into();
                        }
                        Err(_) => {
                            let default_path = std::env::current_dir()
                                .unwrap_or_else(|_| PathBuf::from("."))
                                .join("dplyagent-backup.json")
                                .display()
                                .to_string();
                            self.fallback_file_modal =
                                Some((FallbackFileMode::Export, default_path));
                        }
                    }
                }
                BgEvent::ImportFilePicked(res) => {
                    self.file_dialog_open = false;
                    match res {
                        Ok(Some(path)) => self.prepare_import_from_path(&path),
                        Ok(None) => {
                            self.status = self
                                .lang
                                .t("Import cancelled.", "Importação cancelada.")
                                .into();
                        }
                        Err(_) => {
                            let default_path = std::env::current_dir()
                                .unwrap_or_else(|_| PathBuf::from("."))
                                .join("dplyagent-backup.json")
                                .display()
                                .to_string();
                            self.fallback_file_modal =
                                Some((FallbackFileMode::Import, default_path));
                        }
                    }
                }
            }
        }
    }
}

impl eframe::App for DplyGui {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();
        if self.pending_close_for_restart {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let lang = self.lang;

        let prev_tab = self.tab;
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("DplyAgent");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Servers, lang.t("Servers", "Servidores"));
                ui.selectable_value(&mut self.tab, Tab::Apps, lang.t("Applications", "Aplicações"));
                ui.selectable_value(&mut self.tab, Tab::Sftp, "SFTP");
                ui.selectable_value(&mut self.tab, Tab::ConsoleLogs, lang.t("Console & Logs", "Console & Logs"));
                ui.selectable_value(&mut self.tab, Tab::GitGuide, lang.t("Git Guide", "Guia Git"));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.selectable_value(&mut self.lang, Lang::PtBr, "PT-BR");
                    ui.selectable_value(&mut self.lang, Lang::En, "EN");
                    ui.separator();
                    if ui.button(lang.t("📋 AI Prompt (General)", "📋 Prompt IA (Geral)")).clicked() {
                        ctx.copy_text(agent_guide::build_general_prompt());
                        self.status = lang
                            .t("General AI prompt copied (in English)!", "Prompt geral para IA copiado (em inglês)!")
                            .into();
                    }
                });
            });
        });

        if self.tab != prev_tab {
            self.on_tab_changed();
        }

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(format!(
                        "Build #{} | {}",
                        env!("DPLY_BUILD_NUMBER"),
                        env!("DPLY_BUILD_DATE")
                    ));
                    ui.separator();
                    self.ui_update_controls(ui, ctx);
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Servers => self.ui_servers(ui, ctx),
            Tab::Apps => self.ui_apps(ui, ctx),
            Tab::Sftp => self.ui_sftp(ui, ctx),
            Tab::ConsoleLogs => self.ui_console_logs(ui, ctx),
            Tab::GitGuide => self.ui_git_guide(ui, ctx),
        });

        self.ui_confirm_remove_server_modal(ctx);
        self.ui_confirm_import_conflict_modal(ctx);
        self.ui_fallback_file_path_modal(ctx);
    }
}

impl DplyGui {
    fn trigger_update_check(&mut self, silent: bool, egui_ctx: Option<egui::Context>) {
        if matches!(
            self.update_state,
            UpdateUiState::Checking | UpdateUiState::Downloading { .. }
        ) {
            return;
        }
        self.update_state = UpdateUiState::Checking;
        if !silent {
            self.status = self
                .lang
                .t(
                    "Checking GitHub Releases for updates...",
                    "Verificando atualizações no GitHub Releases...",
                )
                .into();
        }
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = updater::check_for_update().map_err(|e| format!("{e:#}"));
            let _ = tx.send(BgEvent::UpdateCheckDone { silent, result });
            if let Some(ctx) = egui_ctx {
                ctx.request_repaint();
            }
        });
    }

    fn trigger_apply_update(&mut self, info: UpdateCheckResult, egui_ctx: egui::Context) {
        let target_build = info.latest_build;
        let total = info.asset.as_ref().map(|a| a.size_bytes).unwrap_or(0);
        self.update_state = UpdateUiState::Downloading {
            build: target_build,
            downloaded: 0,
            total,
        };
        self.status = match self.lang {
            Lang::En => format!("Downloading Build #{target_build} from GitHub..."),
            Lang::PtBr => format!("Baixando Build #{target_build} do GitHub..."),
        };

        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let logger = AuditLogger::next_to_binary()
                .or_else(|_| AuditLogger::in_dir(std::env::temp_dir().join("dply_logs")))
                .expect("failed to initialize audit logger");
            let mut last_sent = Instant::now();
            let result = updater::apply_update_to_current_exe(&info, &logger, |done, tot| {
                if done == tot || last_sent.elapsed() >= Duration::from_millis(60) {
                    last_sent = Instant::now();
                    let _ = tx.send(BgEvent::UpdateProgress {
                        build: target_build,
                        downloaded: done,
                        total: tot,
                    });
                    egui_ctx.request_repaint();
                }
            })
            .map_err(|e| format!("{e:#}"));

            let _ = tx.send(BgEvent::UpdateApplied {
                build: target_build,
                result,
            });
            egui_ctx.request_repaint();
        });
    }

    fn ui_update_controls(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;
        let state = self.update_state.clone();

        match state {
            UpdateUiState::Idle => {
                if ui
                    .small_button(lang.t("🔄 Check Update", "🔄 Verificar atualização"))
                    .on_hover_text(lang.t(
                        "Check GitHub Releases for a newer build",
                        "Consultar o GitHub Releases por um build mais recente",
                    ))
                    .clicked()
                {
                    self.trigger_update_check(false, Some(ctx.clone()));
                }
            }
            UpdateUiState::UpToDate { build } => {
                if ui
                    .small_button(lang.t("✔ Up to date", "✔ Atualizado"))
                    .on_hover_text(match lang {
                        Lang::En => format!("Build #{build} is the latest version. Click to check again."),
                        Lang::PtBr => format!("Build #{build} já é a versão mais recente. Clique para verificar novamente."),
                    })
                    .clicked()
                {
                    self.trigger_update_check(false, Some(ctx.clone()));
                }
            }
            UpdateUiState::Checking => {
                ui.add_enabled(
                    false,
                    egui::Button::new(lang.t("⏳ Checking...", "⏳ Verificando...")).small(),
                );
                ui.spinner();
            }
            UpdateUiState::Available(info) => {
                let size_mb = info
                    .asset
                    .as_ref()
                    .map(|a| a.size_bytes as f64 / (1024.0 * 1024.0))
                    .unwrap_or(0.0);
                let btn_label = match lang {
                    Lang::En => format!("⬆ Update to Build #{} ({:.1} MB)", info.latest_build, size_mb),
                    Lang::PtBr => format!("⬆ Atualizar p/ Build #{} ({:.1} MB)", info.latest_build, size_mb),
                };
                let tooltip = match lang {
                    Lang::En => format!(
                        "Published: {}\n{}\nDownloads from GitHub, verifies SHA-256, replaces binary and restarts.",
                        info.published_at,
                        info.notes.as_deref().unwrap_or("")
                    ),
                    Lang::PtBr => format!(
                        "Publicado em: {}\n{}\nBaixa do GitHub, valida SHA-256, substitui o executável e reinicia automaticamente.",
                        info.published_at,
                        info.notes.as_deref().unwrap_or("")
                    ),
                };
                let green_btn = egui::Button::new(
                    egui::RichText::new(btn_label)
                        .color(egui::Color32::WHITE)
                        .strong(),
                )
                .fill(egui::Color32::from_rgb(28, 138, 68))
                .small();

                if ui.add(green_btn).on_hover_text(tooltip).clicked() {
                    self.trigger_apply_update(info, ctx.clone());
                }
            }
            UpdateUiState::Downloading {
                build,
                downloaded,
                total,
            } => {
                let frac = if total > 0 {
                    (downloaded as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.5
                };
                let text = if total > 0 {
                    format!(
                        "Build #{build}: {:.0}% ({:.1}/{:.1} MB)",
                        frac * 100.0,
                        downloaded as f64 / (1024.0 * 1024.0),
                        total as f64 / (1024.0 * 1024.0)
                    )
                } else {
                    format!(
                        "Build #{build}: {:.1} MB",
                        downloaded as f64 / (1024.0 * 1024.0)
                    )
                };
                ui.add(
                    egui::ProgressBar::new(frac)
                        .desired_width(190.0)
                        .text(text),
                );
                ctx.request_repaint_after(Duration::from_millis(80));
            }
            UpdateUiState::RestartReady { build, exe_path } => {
                let label = match lang {
                    Lang::En => format!("🚀 Restart into Build #{build}"),
                    Lang::PtBr => format!("🚀 Reiniciar no Build #{build}"),
                };
                let btn = egui::Button::new(
                    egui::RichText::new(label)
                        .color(egui::Color32::WHITE)
                        .strong(),
                )
                .fill(egui::Color32::from_rgb(28, 138, 68))
                .small();
                if ui.add(btn).clicked() && Command::new(&exe_path).spawn().is_ok() {
                    self.pending_close_for_restart = true;
                }
            }
        }
    }

    fn ui_confirm_remove_server_modal(&mut self, ctx: &egui::Context) {
        let Some((alias, linked_apps)) = self.confirm_remove_server.clone() else {
            return;
        };
        let lang = self.lang;
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;

        egui::Window::new(lang.t("Confirm Server Removal", "Confirmar Remoção de Servidor"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!(
                    "{} '{}' {} {} {}:",
                    lang.t("Server", "O servidor"),
                    alias,
                    lang.t("still has", "ainda possui"),
                    linked_apps.len(),
                    lang.t("linked application(s)", "aplicação(ões) vinculada(s)"),
                ));
                ui.add_space(4.0);
                for app_name in &linked_apps {
                    ui.label(format!("• {app_name}"));
                }
                ui.add_space(6.0);
                ui.label(lang.t(
                    "Do you want to remove the server AND all linked applications?",
                    "Deseja remover o servidor E todas as aplicações vinculadas?",
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .button(
                            egui::RichText::new(lang.t(
                                "🗑 Remove server & apps",
                                "🗑 Remover servidor e aplicações",
                            ))
                            .color(egui::Color32::LIGHT_RED),
                        )
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button(lang.t("Cancel", "Cancelar")).clicked() {
                        cancel = true;
                    }
                });
            });

        if confirm {
            self.confirm_remove_server = None;
            match Database::open_default() {
                Ok(db) => match db.remove_server_cascade(&alias) {
                    Ok(Some((rem, removed_apps))) => {
                        if let Some(k) = rem.credential_key {
                            if let Err(e) = secrets::delete_secret(&k) {
                                self.log_gui_error(format!(
                                    "Server '{alias}' removed, but failed to delete credential: {e:#}"
                                ));
                            }
                        }
                        let msg = format!(
                            "Server '{}' and {} linked app(s) ({}) removed.",
                            alias,
                            removed_apps.len(),
                            removed_apps.join(", ")
                        );
                        if let Ok(logger) = AuditLogger::next_to_binary() {
                            let _ = logger.log("GUI", &msg);
                        }
                        self.status = msg;
                        self.reload_data();
                        self.refresh_audit_log();
                    }
                    Ok(None) => self.reload_data(),
                    Err(e) => self.log_gui_error(format!("Error removing server '{alias}': {e:#}")),
                },
                Err(e) => self.log_gui_error(format!("Error opening database: {e:#}")),
            }
        } else if cancel || !open {
            self.confirm_remove_server = None;
        }
    }

    fn trigger_export_json_dialog(&mut self, egui_ctx: egui::Context) {
        if self.file_dialog_open {
            return;
        }
        self.file_dialog_open = true;
        let lang = self.lang;
        self.status = lang
            .t(
                "Select destination file to export JSON...",
                "Selecione o destino para salvar o arquivo JSON...",
            )
            .into();
        let title = lang
            .t(
                "Export Servers & Applications (JSON)",
                "Exportar Servidores e Aplicações (JSON)",
            )
            .to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = pick_save_json_file(&title, "dplyagent-backup.json");
            let _ = tx.send(BgEvent::ExportFilePicked(res));
            egui_ctx.request_repaint();
        });
    }

    fn trigger_import_json_dialog(&mut self, egui_ctx: egui::Context) {
        if self.file_dialog_open {
            return;
        }
        self.file_dialog_open = true;
        let lang = self.lang;
        self.status = lang
            .t(
                "Select JSON file to import...",
                "Selecione o arquivo JSON para importar...",
            )
            .into();
        let title = lang
            .t(
                "Import Servers & Applications (JSON)",
                "Importar Servidores e Aplicações (JSON)",
            )
            .to_string();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let res = pick_open_json_file(&title);
            let _ = tx.send(BgEvent::ImportFilePicked(res));
            egui_ctx.request_repaint();
        });
    }

    fn perform_export_to_path(&mut self, raw_path: &Path) {
        match Database::open_default() {
            Ok(db) => self.perform_export_from_db(&db, raw_path),
            Err(e) => self.log_gui_error(format!("Error opening database: {e:#}")),
        }
    }

    fn perform_export_from_db(&mut self, db: &Database, raw_path: &Path) {
        let mut path = raw_path.to_path_buf();
        if path.extension().is_none() {
            path.set_extension("json");
        }
        match db.export_to_file(&path) {
            Ok(bundle) => {
                let audit_msg = format!(
                    "Exported {} server(s) and {} app(s) to '{}'.",
                    bundle.servers.len(),
                    bundle.apps.len(),
                    path.display()
                );
                if let Ok(logger) = AuditLogger::next_to_binary() {
                    let _ = logger.log("GUI", &audit_msg);
                }
                self.status = match self.lang {
                    Lang::En => format!(
                        "Exported {} server(s) and {} application(s) to '{}'.",
                        bundle.servers.len(),
                        bundle.apps.len(),
                        path.display()
                    ),
                    Lang::PtBr => format!(
                        "Exportado com sucesso: {} servidor(es) e {} aplicação(ões) em '{}'.",
                        bundle.servers.len(),
                        bundle.apps.len(),
                        path.display()
                    ),
                };
                self.refresh_audit_log();
            }
            Err(e) => {
                let msg = match self.lang {
                    Lang::En => format!("Failed to export JSON: {e:#}"),
                    Lang::PtBr => format!("Falha ao exportar JSON: {e:#}"),
                };
                self.log_gui_error(msg);
            }
        }
    }

    fn prepare_import_from_path(&mut self, path: &Path) {
        match Database::open_default() {
            Ok(db) => self.prepare_import_into_db(&db, path, true),
            Err(e) => self.log_gui_error(format!("Error opening database: {e:#}")),
        }
    }

    fn prepare_import_into_db(&mut self, db: &Database, path: &Path, check_os_keyring: bool) {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                let msg = match self.lang {
                    Lang::En => format!("Failed to read '{}': {e}", path.display()),
                    Lang::PtBr => format!("Falha ao ler '{}': {e}", path.display()),
                };
                self.log_gui_error(msg);
                return;
            }
        };

        let bundle = match ExportBundle::from_json_str(&raw) {
            Ok(b) => b,
            Err(e) => {
                let msg = match self.lang {
                    Lang::En => format!("Invalid JSON file '{}': {e:#}", path.display()),
                    Lang::PtBr => format!("Arquivo JSON inválido '{}': {e:#}", path.display()),
                };
                self.log_gui_error(msg);
                return;
            }
        };

        match db.find_bundle_conflicts(&bundle) {
            Ok((srv_conflicts, app_conflicts)) => {
                if srv_conflicts.is_empty() && app_conflicts.is_empty() {
                    self.apply_import_into_db(db, &bundle, path, false, check_os_keyring);
                } else {
                    self.pending_import_conflict = Some(PendingImportConflict {
                        path: path.to_path_buf(),
                        bundle,
                        srv_conflicts,
                        app_conflicts,
                    });
                }
            }
            Err(e) => {
                let msg = match self.lang {
                    Lang::En => format!("Invalid export data: {e:#}"),
                    Lang::PtBr => format!("Dados de importação inválidos: {e:#}"),
                };
                self.log_gui_error(msg);
            }
        }
    }

    fn format_import_status(&self, report: &ImportReport) -> String {
        match self.lang {
            Lang::En => {
                let mut msg = format!(
                    "Imported JSON: servers (+{} added, ~{} updated, ={} kept), apps (+{} added, ~{} updated, ={} kept).",
                    report.servers_added,
                    report.servers_updated,
                    report.servers_skipped,
                    report.apps_added,
                    report.apps_updated,
                    report.apps_skipped,
                );
                if !report.servers_missing_credentials.is_empty() {
                    msg.push_str(&format!(
                        " Set password via Edit for: {}.",
                        report.servers_missing_credentials.join(", ")
                    ));
                }
                msg
            }
            Lang::PtBr => {
                let mut msg = format!(
                    "JSON importado: servidores (+{} novos, ~{} atualizados, ={} mantidos), aplicações (+{} novas, ~{} atualizadas, ={} mantidas).",
                    report.servers_added,
                    report.servers_updated,
                    report.servers_skipped,
                    report.apps_added,
                    report.apps_updated,
                    report.apps_skipped,
                );
                if !report.servers_missing_credentials.is_empty() {
                    msg.push_str(&format!(
                        " Cadastre a senha em Editar para: {}.",
                        report.servers_missing_credentials.join(", ")
                    ));
                }
                msg
            }
        }
    }

    fn apply_import_into_db(
        &mut self,
        db: &Database,
        bundle: &ExportBundle,
        source_path: &Path,
        overwrite: bool,
        check_os_keyring: bool,
    ) {
        match db.import_bundle(bundle, overwrite) {
            Ok(mut report) => {
                if check_os_keyring && !report.servers_missing_credentials.is_empty() {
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

                let audit_msg = format!(
                    "Imported JSON from '{}' (overwrite={}): +{} / ~{} servers, +{} / ~{} apps.",
                    source_path.display(),
                    overwrite,
                    report.servers_added,
                    report.servers_updated,
                    report.apps_added,
                    report.apps_updated
                );
                if let Ok(logger) = AuditLogger::next_to_binary() {
                    let _ = logger.log("GUI", &audit_msg);
                }

                self.reload_data_from(db);
                self.status = self.format_import_status(&report);
                self.refresh_audit_log();
            }
            Err(e) => {
                let msg = match self.lang {
                    Lang::En => format!("Failed to import JSON: {e:#}"),
                    Lang::PtBr => format!("Falha ao importar JSON: {e:#}"),
                };
                self.log_gui_error(msg);
            }
        }
    }

    fn ui_export_import_bar(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;
        ui.horizontal_wrapped(|ui| {
            let export_btn = ui
                .add_enabled(
                    !self.file_dialog_open,
                    egui::Button::new(lang.t("📤 Export JSON", "📤 Exportar JSON")),
                )
                .on_hover_text(lang.t(
                    "Export all servers and applications to a portable JSON file (never exposes OS keyring passwords).",
                    "Exporta todos os servidores e aplicações para um arquivo JSON portável (sem expor senhas do cofre do SO).",
                ));
            if export_btn.clicked() {
                self.trigger_export_json_dialog(ctx.clone());
            }

            let import_btn = ui
                .add_enabled(
                    !self.file_dialog_open,
                    egui::Button::new(lang.t("📥 Import JSON", "📥 Importar JSON")),
                )
                .on_hover_text(lang.t(
                    "Import servers and applications from a JSON file exported on another computer.",
                    "Importa servidores e aplicações de um arquivo JSON exportado em outro computador.",
                ));
            if import_btn.clicked() {
                self.trigger_import_json_dialog(ctx.clone());
            }
        });
    }

    fn ui_confirm_import_conflict_modal(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_import_conflict.clone() else {
            return;
        };
        let lang = self.lang;
        let mut open = true;
        let mut action_overwrite: Option<bool> = None;
        let mut cancel = false;

        egui::Window::new(lang.t("Import JSON — Existing Items Found", "Importar JSON — Itens Já Existentes"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(match lang {
                    Lang::En => format!(
                        "File '{}' contains {} server(s) and {} application(s).",
                        pending.path.display(),
                        pending.bundle.servers.len(),
                        pending.bundle.apps.len()
                    ),
                    Lang::PtBr => format!(
                        "O arquivo '{}' contém {} servidor(es) e {} aplicação(ões).",
                        pending.path.display(),
                        pending.bundle.servers.len(),
                        pending.bundle.apps.len()
                    ),
                });
                ui.add_space(4.0);

                if !pending.srv_conflicts.is_empty() {
                    ui.label(format!(
                        "{}: {}",
                        lang.t("Existing server(s)", "Servidor(es) já cadastrado(s)"),
                        pending.srv_conflicts.join(", ")
                    ));
                }
                if !pending.app_conflicts.is_empty() {
                    ui.label(format!(
                        "{}: {}",
                        lang.t("Existing application(s)", "Aplicação(ões) já cadastrada(s)"),
                        pending.app_conflicts.join(", ")
                    ));
                }

                ui.add_space(6.0);
                ui.weak(lang.t(
                    "Note: Overwriting updates host/paths/hooks while preserving passwords already saved in this computer's OS keyring.",
                    "Nota: Sobrescrever atualiza host, caminhos e hooks preservando as senhas já salvas no cofre deste computador.",
                ));
                ui.add_space(8.0);

                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button(lang.t(
                            "🔄 Overwrite existing & add new",
                            "🔄 Sobrescrever existentes e adicionar novos",
                        ))
                        .clicked()
                    {
                        action_overwrite = Some(true);
                    }
                    if ui
                        .button(lang.t(
                            "➕ Add new only (keep existing)",
                            "➕ Apenas adicionar novos (manter existentes)",
                        ))
                        .clicked()
                    {
                        action_overwrite = Some(false);
                    }
                    if ui.button(lang.t("Cancel", "Cancelar")).clicked() {
                        cancel = true;
                    }
                });
            });

        if let Some(overwrite) = action_overwrite {
            self.pending_import_conflict = None;
            match Database::open_default() {
                Ok(db) => {
                    self.apply_import_into_db(&db, &pending.bundle, &pending.path, overwrite, true)
                }
                Err(e) => self.log_gui_error(format!("Error opening database: {e:#}")),
            }
        } else if cancel || !open {
            self.pending_import_conflict = None;
        }
    }

    fn ui_fallback_file_path_modal(&mut self, ctx: &egui::Context) {
        let Some((mode, mut path_input)) = self.fallback_file_modal.clone() else {
            return;
        };
        let lang = self.lang;
        let mut open = true;
        let mut confirm = false;
        let mut cancel = false;

        let title = match mode {
            FallbackFileMode::Export => lang.t("Export JSON File", "Exportar Arquivo JSON"),
            FallbackFileMode::Import => lang.t("Import JSON File", "Importar Arquivo JSON"),
        };

        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(lang.t("JSON file path:", "Caminho do arquivo JSON:"));
                ui.add(egui::TextEdit::singleline(&mut path_input).desired_width(420.0));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let action_label = match mode {
                        FallbackFileMode::Export => lang.t("📤 Save JSON", "📤 Salvar JSON"),
                        FallbackFileMode::Import => lang.t("📥 Import JSON", "📥 Importar JSON"),
                    };
                    if ui.button(action_label).clicked() {
                        confirm = true;
                    }
                    if ui.button(lang.t("Cancel", "Cancelar")).clicked() {
                        cancel = true;
                    }
                });
            });

        if confirm {
            self.fallback_file_modal = None;
            let trimmed = path_input.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                match mode {
                    FallbackFileMode::Export => self.perform_export_to_path(&p),
                    FallbackFileMode::Import => self.prepare_import_from_path(&p),
                }
            }
        } else if cancel || !open {
            self.fallback_file_modal = None;
        } else {
            self.fallback_file_modal = Some((mode, path_input));
        }
    }

    fn ui_servers(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;
        ui.columns(2, |cols| {
            // Left column: registered servers list + LAN SSH scanner
            cols[0].heading(lang.t("VPS Servers", "Servidores VPS"));
            cols[0].add_space(4.0);
            self.ui_export_import_bar(&mut cols[0], ctx);
            cols[0].add_space(4.0);

            cols[0].horizontal(|ui| {
                ui.label(lang.t("Ports:", "Portas:"));
                ui.add(
                    egui::TextEdit::singleline(&mut self.scan_ports)
                        .desired_width(80.0)
                        .hint_text("22, 2222"),
                );
                let btn_label = if self.scan_running {
                    lang.t("🔍 Scanning...", "🔍 Buscando...")
                } else {
                    lang.t("🔍 Scan Network SSH", "🔍 Buscar SSH na Rede")
                };
                if ui.add_enabled(!self.scan_running, egui::Button::new(btn_label)).clicked() {
                    let ports = net_scan::parse_ports(&self.scan_ports);
                    let tx = self.tx.clone();
                    self.scan_running = true;
                    self.scan_results.clear();
                    self.status = format!("Scanning local network on ports {:?}...", ports);
                    self.rt.spawn(async move {
                        match net_scan::scan_local_subnet(&ports).await {
                            Ok((subnet, found)) => {
                                let _ = tx.send(BgEvent::ScanResults(subnet, found));
                            }
                            Err(e) => {
                                let _ = tx.send(BgEvent::ScanResults(String::new(), Vec::new()));
                                let _ = tx.send(BgEvent::Error(format!("Network scan error: {e:#}")));
                            }
                        }
                    });
                }
            });

            if !self.scan_results.is_empty() {
                cols[0].add_space(4.0);
                cols[0].group(|ui| {
                    ui.label(lang.t(
                        "Found on network (click to fill form):",
                        "Encontrados na rede (clique para preencher):",
                    ));
                    let found_clone = self.scan_results.clone();
                    for item in found_clone {
                        let label = match &item.banner {
                            Some(b) => format!("{}:{} — {}", item.ip, item.port, b),
                            None => format!("{}:{}", item.ip, item.port),
                        };
                        if ui.button(label).clicked() {
                            self.srv_editing = None;
                            self.srv_host = item.ip.to_string();
                            self.srv_port = item.port.to_string();
                            if self.srv_alias.is_empty() {
                                self.srv_alias = format!("lan-{}", item.ip.octets()[3]);
                            }
                            self.status = format!("Filled {}:{} into server form.", item.ip, item.port);
                        }
                    }
                });
            }
            cols[0].add_space(6.0);

            egui::ScrollArea::vertical().show(&mut cols[0], |ui| {
                let servers_clone = self.servers.clone();
                if servers_clone.is_empty() {
                    ui.label(lang.t("No servers registered yet.", "Nenhum servidor cadastrado ainda."));
                }
                for s in servers_clone {
                    ui.group(|ui| {
                        ui.strong(&s.alias);
                        ui.label(format!("{}@{}:{} ({})", s.username, s.host, s.port, s.auth_type));
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(lang.t("✎ Edit", "✎ Editar")).clicked() {
                                self.srv_editing = Some(s.alias.clone());
                                self.srv_alias = s.alias.clone();
                                self.srv_host = s.host.clone();
                                self.srv_port = s.port.to_string();
                                self.srv_user = s.username.clone();
                                self.srv_auth = s.auth_type;
                                self.srv_key_path = s.key_path.clone().unwrap_or_default();
                                self.srv_secret.clear();
                                self.test_states.remove("__form__");
                            }
                            let srv_state = self
                                .test_states
                                .get(&s.alias)
                                .copied()
                                .unwrap_or(TestState::Idle);
                            if test_status_button(ui, srv_state, lang.t("Test SSH", "Testar SSH"), lang).clicked() {
                                let srv = s.clone();
                                let tx = self.tx.clone();
                                self.test_states.insert(srv.alias.clone(), TestState::Testing);
                                self.status = format!("Testing SSH connection to '{}'...", srv.alias);
                                self.rt.spawn(async move {
                                    let logger = AuditLogger::next_to_binary();
                                    let res = match logger {
                                        Ok(l) => ssh::test_connection(&srv, &l).await,
                                        Err(e) => Err(e),
                                    };
                                    let (ok, msg) = match res {
                                        Ok(()) => (true, format!("SSH connection to '{}' OK!", srv.alias)),
                                        Err(e) => (false, format!("SSH failed for '{}': {e:#}", srv.alias)),
                                    };
                                    let _ = tx.send(BgEvent::TestResult {
                                        target: srv.alias,
                                        ok,
                                        msg,
                                    });
                                });
                            }
                            if ui.button(lang.t(">_ Terminal", ">_ Terminal")).clicked() {
                                self.open_native_ssh_terminal(&s.alias);
                            }
                            if ui.button(lang.t("📋 Prompt", "📋 Prompt")).clicked() {
                                ctx.copy_text(agent_guide::build_server_prompt(&s));
                                self.status = format!("AI prompt for '{}' copied (in English)!", s.alias);
                            }
                            if ui.button(lang.t("🗑 Remove", "🗑 Remover")).clicked() {
                                match Database::open_default() {
                                    Ok(db) => match db.list_apps(Some(&s.alias)) {
                                        Ok(linked) if !linked.is_empty() => {
                                            let names: Vec<String> =
                                                linked.into_iter().map(|a| a.name).collect();
                                            self.confirm_remove_server =
                                                Some((s.alias.clone(), names));
                                        }
                                        Ok(_) => match db.remove_server(&s.alias) {
                                            Ok(Some(rem)) => {
                                                if let Some(k) = rem.credential_key {
                                                    if let Err(e) = secrets::delete_secret(&k) {
                                                        self.log_gui_error(format!(
                                                            "Server '{}' removed, but failed to delete credential: {e:#}",
                                                            s.alias
                                                        ));
                                                    }
                                                }
                                                let msg = format!("Server '{}' removed.", s.alias);
                                                if let Ok(logger) = AuditLogger::next_to_binary() {
                                                    let _ = logger.log("GUI", &msg);
                                                }
                                                self.status = msg;
                                                self.reload_data();
                                                self.refresh_audit_log();
                                            }
                                            Ok(None) => self.reload_data(),
                                            Err(e) => self.log_gui_error(format!("Error: {e:#}")),
                                        },
                                        Err(e) => self.log_gui_error(format!(
                                            "Error checking linked apps for '{}': {e:#}",
                                            s.alias
                                        )),
                                    },
                                    Err(e) => self.log_gui_error(format!(
                                        "Error opening database: {e:#}"
                                    )),
                                }
                            }
                        });
                    });
                }
            });

            // Right column: add / edit server form
            let title = match &self.srv_editing {
                Some(a) => format!("{}: {a}", lang.t("Edit Server", "Editar Servidor")),
                None => lang.t("New Server", "Novo Servidor").into(),
            };
            cols[1].heading(title);
            cols[1].add_space(6.0);

            egui::Grid::new("server_form").num_columns(2).spacing([10.0, 8.0]).show(&mut cols[1], |ui| {
                ui.label(lang.t("Alias:", "Alias:"));
                ui.add_enabled(
                    self.srv_editing.is_none(),
                    egui::TextEdit::singleline(&mut self.srv_alias).desired_width(f32::INFINITY),
                );
                ui.end_row();

                ui.label(lang.t("Host / IP:", "Host / IP:"));
                ui.add(egui::TextEdit::singleline(&mut self.srv_host).desired_width(f32::INFINITY));
                ui.end_row();

                ui.label(lang.t("Port:", "Porta:"));
                ui.add(egui::TextEdit::singleline(&mut self.srv_port).desired_width(f32::INFINITY));
                ui.end_row();

                ui.label(lang.t("Username:", "Usuário:"));
                ui.add(egui::TextEdit::singleline(&mut self.srv_user).desired_width(f32::INFINITY));
                ui.end_row();

                ui.label(lang.t("Authentication:", "Autenticação:"));
                egui::ComboBox::from_id_salt("srv_auth_combo")
                    .selected_text(self.srv_auth.as_str())
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.srv_auth, AuthType::Password, lang.t("password (Password)", "password (Senha)"));
                        ui.selectable_value(&mut self.srv_auth, AuthType::SshKey, lang.t("ssh_key (Key File)", "ssh_key (Arquivo de Chave)"));
                        ui.selectable_value(&mut self.srv_auth, AuthType::SshAgent, "ssh_agent");
                        ui.selectable_value(&mut self.srv_auth, AuthType::None, lang.t("none (No credentials)", "none (Sem credenciais)"));
                    });
                ui.end_row();

                if self.srv_auth == AuthType::SshKey {
                    ui.label(lang.t("Key File Path:", "Caminho da Chave:"));
                    ui.add(egui::TextEdit::singleline(&mut self.srv_key_path).desired_width(f32::INFINITY));
                    ui.end_row();
                }

                if self.srv_auth == AuthType::Password || self.srv_auth == AuthType::SshKey {
                    let label = if self.srv_auth == AuthType::Password {
                        lang.t("Password:", "Senha:")
                    } else {
                        lang.t("Passphrase (optional):", "Passphrase (opcional):")
                    };
                    let tooltip = lang.t(
                        "Stored securely in your operating system's native credential vault. It is never saved in plaintext and cannot be read by AI agents.",
                        "Salva com segurança no cofre nativo do sistema operacional. Nunca fica em texto plano e não é legível pelo agente de IA.",
                    );
                    ui.label(label).on_hover_text(tooltip);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.srv_secret)
                            .password(true)
                            .desired_width(f32::INFINITY),
                    )
                    .on_hover_text(tooltip);
                    ui.end_row();
                }
            });

            cols[1].add_space(8.0);
            cols[1].horizontal(|ui| {
                if ui.button(lang.t("Save Server", "Salvar Servidor")).clicked() {
                    let port: u16 = self.srv_port.parse().unwrap_or(22);
                    let key_path = if self.srv_key_path.trim().is_empty() {
                        None
                    } else {
                        Some(self.srv_key_path.trim().to_string())
                    };
                    match Database::open_default() {
                        Ok(db) => {
                            let cred_key = if !self.srv_secret.is_empty() {
                                let k = secrets::credential_key_for_server(self.srv_alias.trim());
                                if let Err(e) = secrets::set_secret(&k, &self.srv_secret) {
                                    self.log_gui_error(format!("Erro no cofre do SO: {e:#}"));
                                    return;
                                }
                                Some(k)
                            } else {
                                None
                            };

                            let res = if let Some(alias) = &self.srv_editing {
                                db.update_server(
                                    alias,
                                    &UpdateServer {
                                        alias: None,
                                        host: Some(self.srv_host.trim().to_string()),
                                        port: Some(port),
                                        username: Some(self.srv_user.trim().to_string()),
                                        auth_type: Some(self.srv_auth),
                                        key_path: Some(key_path),
                                        credential_key: cred_key.map(Some),
                                    },
                                )
                            } else {
                                db.add_server(&NewServer {
                                    alias: self.srv_alias.trim().to_string(),
                                    host: self.srv_host.trim().to_string(),
                                    port,
                                    username: self.srv_user.trim().to_string(),
                                    auth_type: self.srv_auth,
                                    key_path,
                                    credential_key: cred_key,
                                })
                            };

                            match res {
                                Ok(s) => {
                                    self.status = format!("Server '{}' saved!", s.alias);
                                    self.clear_server_form();
                                    self.reload_data();
                                }
                                Err(e) => self.log_gui_error(format!("Error saving server: {e:#}")),
                            }
                        }
                        Err(e) => self.log_gui_error(format!("Error opening database: {e:#}")),
                    }
                }
                let form_state = self
                    .test_states
                    .get("__form__")
                    .copied()
                    .unwrap_or(TestState::Idle);
                if test_status_button(
                    ui,
                    form_state,
                    lang.t("Test Connection", "Testar Conexão"),
                    lang,
                )
                .clicked()
                {
                    let host = self.srv_host.trim().to_string();
                    let user = self.srv_user.trim().to_string();
                    if host.is_empty() || user.is_empty() {
                        self.test_states.insert("__form__".into(), TestState::Failed);
                        self.log_gui_error(lang.t(
                            "Fill in Host and Username before testing.",
                            "Preencha Host e Usuário antes de testar.",
                        ));
                    } else {
                        let port: u16 = self.srv_port.parse().unwrap_or(22);
                        let alias = if self.srv_alias.trim().is_empty() {
                            host.clone()
                        } else {
                            self.srv_alias.trim().to_string()
                        };
                        let key_path = if self.srv_key_path.trim().is_empty() {
                            None
                        } else {
                            Some(self.srv_key_path.trim().to_string())
                        };
                        let secret_override = if self.srv_secret.is_empty() {
                            None
                        } else {
                            Some(self.srv_secret.clone())
                        };
                        let cred_key = self
                            .srv_editing
                            .as_ref()
                            .map(|a| secrets::credential_key_for_server(a));
                        let temp_srv = Server {
                            id: 0,
                            alias: alias.clone(),
                            host,
                            port,
                            username: user,
                            auth_type: self.srv_auth,
                            key_path,
                            credential_key: cred_key,
                            has_credential: secret_override.is_some(),
                            created_at: String::new(),
                            updated_at: String::new(),
                        };
                        let tx = self.tx.clone();
                        self.test_states.insert("__form__".into(), TestState::Testing);
                        self.status = format!("Testing SSH connection to '{alias}'...");
                        self.rt.spawn(async move {
                            let res = match AuditLogger::next_to_binary() {
                                Ok(l) => {
                                    ssh::test_connection_with_secret(
                                        &temp_srv,
                                        secret_override.as_deref(),
                                        &l,
                                    )
                                    .await
                                }
                                Err(e) => Err(e),
                            };
                            let (ok, msg) = match res {
                                Ok(()) => (true, format!("SSH connection to '{alias}' OK!")),
                                Err(e) => (false, format!("SSH failed for '{alias}': {e:#}")),
                            };
                            let _ = tx.send(BgEvent::TestResult {
                                target: "__form__".into(),
                                ok,
                                msg,
                            });
                        });
                    }
                }
                if ui.button(lang.t("Clear", "Limpar")).clicked() {
                    self.clear_server_form();
                }
            });
        });
    }

    fn ui_apps(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;
        ui.columns(2, |cols| {
            // Left column: registered applications list
            cols[0].heading(lang.t("Applications", "Aplicações"));
            cols[0].add_space(4.0);
            self.ui_export_import_bar(&mut cols[0], ctx);
            cols[0].add_space(6.0);

            egui::ScrollArea::vertical()
                .id_salt("apps_list_scroll")
                .auto_shrink([false, false])
                .show(&mut cols[0], |ui| {
                let apps_clone = self.apps.clone();
                if apps_clone.is_empty() {
                    ui.label(lang.t("No applications registered yet.", "Nenhuma aplicação cadastrada."));
                }
                for a in apps_clone {
                    ui.group(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&a.name);
                            ui.label(
                                egui::RichText::new(format!(
                                    "({}: {})",
                                    lang.t("Server", "Servidor"),
                                    a.server_alias
                                ))
                                .weak(),
                            );
                        });
                        ui.label(format!("{} -> {}", a.local_path, a.remote_path));
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(lang.t("✎ Edit", "✎ Editar")).clicked() {
                                self.app_editing = Some(a.name.clone());
                                self.app_name = a.name.clone();
                                self.app_server_alias = a.server_alias.clone();
                                self.app_local_path = a.local_path.clone();
                                self.app_remote_path = a.remote_path.clone();
                                self.app_pre_local = a.pre_deploy_local.clone().unwrap_or_default();
                                self.app_pre_remote = a.pre_deploy_remote.clone().unwrap_or_default();
                                self.app_post_remote = a.post_deploy_remote.clone().unwrap_or_default();
                                self.app_post_local = a.post_deploy_local.clone().unwrap_or_default();
                                self.app_log_cmd = a.log_command.clone().unwrap_or_default();
                            }
                            if ui.button("Dry-Run").clicked() {
                                self.trigger_deploy(a.clone(), DeployScope::GitTracked, true);
                            }
                            if ui.button("Deploy (Git)").clicked() {
                                self.trigger_deploy(a.clone(), DeployScope::GitTracked, false);
                            }
                            if ui.button("Deploy (Mod)").clicked() {
                                self.trigger_deploy(a.clone(), DeployScope::GitModified, false);
                            }
                            if ui.button(lang.t("Deploy (All)", "Deploy (Tudo)")).clicked() {
                                self.trigger_deploy(a.clone(), DeployScope::All, false);
                            }
                            if ui.button(lang.t("📋 Prompt", "📋 Prompt")).clicked() {
                                ctx.copy_text(agent_guide::build_app_prompt(&a));
                                self.status = format!("AI prompt for '{}' copied (in English)!", a.name);
                            }
                            if ui.button(lang.t("🗑 Remove", "🗑 Remover")).clicked() {
                                match Database::open_default() {
                                    Ok(db) => match db.remove_app(&a.name) {
                                        Ok(_) => {
                                            let msg = format!("App '{}' removed.", a.name);
                                            if let Ok(logger) = AuditLogger::next_to_binary() {
                                                let _ = logger.log("GUI", &msg);
                                            }
                                            self.status = msg;
                                            self.reload_data();
                                            self.refresh_audit_log();
                                        }
                                        Err(e) => self.log_gui_error(format!(
                                            "Error removing application '{}': {e:#}",
                                            a.name
                                        )),
                                    },
                                    Err(e) => self.log_gui_error(format!(
                                        "Error opening database: {e:#}"
                                    )),
                                }
                            }
                        });
                    });
                }
            });

            // Right column: add / edit application form
            let title = match &self.app_editing {
                Some(n) => format!("{}: {n}", lang.t("Edit Application", "Editar Aplicação")),
                None => lang.t("New Application", "Nova Aplicação").into(),
            };
            cols[1].heading(title);
            cols[1].add_space(6.0);

            let opt_str = |s: &str| {
                let t = s.trim();
                if t.is_empty() { None } else { Some(t.to_string()) }
            };

            egui::ScrollArea::vertical()
                .id_salt("app_form_scroll")
                .auto_shrink([false, false])
                .show(&mut cols[1], |ui| {
                egui::Grid::new("app_form").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label(lang.t("Name:", "Nome:"));
                    ui.add_enabled(
                        self.app_editing.is_none(),
                        egui::TextEdit::singleline(&mut self.app_name).desired_width(f32::INFINITY),
                    );
                    ui.end_row();

                    ui.label(lang.t("Server:", "Servidor:"));
                    egui::ComboBox::from_id_salt("app_srv_combo")
                        .width(ui.available_width().max(140.0))
                        .wrap_mode(egui::TextWrapMode::Truncate)
                        .selected_text(&self.app_server_alias)
                        .show_ui(ui, |ui| {
                            for s in &self.servers {
                                ui.selectable_value(&mut self.app_server_alias, s.alias.clone(), &s.alias);
                            }
                        });
                    ui.end_row();

                    ui.label(lang.t("Local Folder:", "Pasta Local:"));
                    ui.add(egui::TextEdit::singleline(&mut self.app_local_path).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(lang.t("Remote Folder:", "Pasta Remota:"));
                    ui.add(egui::TextEdit::singleline(&mut self.app_remote_path).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(lang.t("Pre-deploy Local:", "Pre-deploy Local:"));
                    ui.add(egui::TextEdit::singleline(&mut self.app_pre_local).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(lang.t("Pre-deploy Remote:", "Pre-deploy Remoto:"));
                    ui.add(egui::TextEdit::singleline(&mut self.app_pre_remote).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(lang.t("Post-deploy Remote:", "Post-deploy Remoto:"));
                    ui.add(egui::TextEdit::singleline(&mut self.app_post_remote).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(lang.t("Post-deploy Local:", "Post-deploy Local:"));
                    ui.add(egui::TextEdit::singleline(&mut self.app_post_local).desired_width(f32::INFINITY));
                    ui.end_row();

                    ui.label(lang.t("Log Command:", "Comando de Logs:"));
                    ui.add(egui::TextEdit::singleline(&mut self.app_log_cmd).desired_width(f32::INFINITY));
                    ui.end_row();
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(lang.t("Save Application", "Salvar Aplicação")).clicked() {
                        match Database::open_default() {
                            Ok(db) => {
                                let srv_id = match db.get_server_by_alias(&self.app_server_alias) {
                                    Ok(Some(s)) => s.id,
                                    Ok(None) => {
                                        self.log_gui_error(lang.t(
                                            "Select a valid server before saving.",
                                            "Selecione um servidor válido antes de salvar.",
                                        ));
                                        return;
                                    }
                                    Err(e) => {
                                        self.log_gui_error(format!(
                                            "Error looking up server '{}': {e:#}",
                                            self.app_server_alias
                                        ));
                                        return;
                                    }
                                };

                                let res = if let Some(name) = &self.app_editing {
                                    db.update_app(
                                        name,
                                        &UpdateApp {
                                            server_id: Some(srv_id),
                                            local_path: Some(self.app_local_path.trim().to_string()),
                                            remote_path: Some(self.app_remote_path.trim().to_string()),
                                            deploy_method: Some("sftp".into()),
                                            pre_deploy_local: Some(opt_str(&self.app_pre_local)),
                                            pre_deploy_remote: Some(opt_str(&self.app_pre_remote)),
                                            post_deploy_remote: Some(opt_str(&self.app_post_remote)),
                                            post_deploy_local: Some(opt_str(&self.app_post_local)),
                                            log_command: Some(opt_str(&self.app_log_cmd)),
                                        },
                                    )
                                } else {
                                    db.add_app(&NewApp {
                                        name: self.app_name.trim().to_string(),
                                        server_id: srv_id,
                                        local_path: self.app_local_path.trim().to_string(),
                                        remote_path: self.app_remote_path.trim().to_string(),
                                        deploy_method: "sftp".into(),
                                        pre_deploy_local: opt_str(&self.app_pre_local),
                                        pre_deploy_remote: opt_str(&self.app_pre_remote),
                                        post_deploy_remote: opt_str(&self.app_post_remote),
                                        post_deploy_local: opt_str(&self.app_post_local),
                                        log_command: opt_str(&self.app_log_cmd),
                                    })
                                };

                                match res {
                                    Ok(a) => {
                                        self.status = format!("Application '{}' saved!", a.name);
                                        self.clear_app_form();
                                        self.reload_data();
                                    }
                                    Err(e) => self.log_gui_error(format!(
                                        "Error saving application: {e:#}"
                                    )),
                                }
                            }
                            Err(e) => self.log_gui_error(format!("Error opening database: {e:#}")),
                        }
                    }
                    if ui.button(lang.t("Clear", "Limpar")).clicked() {
                        self.clear_app_form();
                    }
                });
            });
        });
    }

    fn trigger_deploy(&mut self, app: App, scope: DeployScope, dry_run: bool) {
        let Some(srv) = self.servers.iter().find(|s| s.alias == app.server_alias).cloned() else {
            self.log_gui_error(format!("Servidor '{}' não encontrado.", app.server_alias));
            return;
        };
        let tx = self.tx.clone();
        self.status = format!(
            "Executando {} de '{}' ({})...",
            if dry_run { "dry-run" } else { "deploy" },
            app.name,
            scope
        );
        std::thread::spawn(move || {
            let res = (|| -> Result<()> {
                let rt = tokio::runtime::Runtime::new()?;
                let db = Database::open_default()?;
                let logger = AuditLogger::next_to_binary()?;
                rt.block_on(deploy::run_deploy(
                    &db,
                    &app,
                    &srv,
                    scope,
                    &[],
                    dry_run,
                    &logger,
                ))
            })();
            match res {
                Ok(()) => {
                    let _ = tx.send(BgEvent::Status(format!(
                        "Deploy '{}' ({}) finalizado com sucesso!",
                        app.name, scope
                    )));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(format!(
                        "Erro no deploy '{}': {e:#}",
                        app.name
                    )));
                }
            }
        });
    }

    fn ui_sftp(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;

        // Support drag-and-drop of files from OS onto the SFTP tab for instant upload.
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            if let Some(srv) = self.servers.iter().find(|s| s.alias == self.sftp_server_alias).cloned() {
                for file in dropped {
                    if let Some(local_path) = file.path {
                        if local_path.is_file() {
                            self.spawn_sftp_upload(srv.clone(), local_path);
                        }
                    }
                }
            }
        }

        ui.horizontal(|ui| {
            ui.heading(lang.t("SFTP File Manager (Dual-Pane)", "Gerenciador SFTP (2 Painéis)"));
            ui.separator();
            ui.weak(lang.t(
                "Tip: drag & drop files from your OS to upload to the remote folder.",
                "Dica: arraste arquivos do Windows para cá para enviar à pasta remota.",
            ));
        });
        ui.add_space(4.0);

        ui.columns(2, |cols| {
            // LEFT PANE: LOCAL MACHINE
            cols[0].group(|ui| {
                ui.strong(lang.t("💻 Local Machine", "💻 Máquina Local"));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.sftp_local_path)
                            .desired_width(ui.available_width() - 120.0),
                    );
                    if ui.button(lang.t("Open", "Abrir")).clicked() {
                        self.refresh_local_sftp();
                    }
                    if ui.button(".. ⬆").clicked() {
                        let cur = PathBuf::from(self.sftp_local_path.trim());
                        if let Some(parent) = cur.parent() {
                            self.sftp_local_path = parent.display().to_string();
                            self.refresh_local_sftp();
                        }
                    }
                });
                ui.separator();

                let avail_h = ui.available_height().max(180.0);
                egui::ScrollArea::vertical()
                    .id_salt("sftp_local_scroll")
                    .max_height(avail_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let local_entries = self.sftp_local_entries.clone();
                        for entry in local_entries {
                            ui.horizontal(|ui| {
                                let full_local =
                                    PathBuf::from(self.sftp_local_path.trim()).join(&entry.name);
                                let full_local_str = full_local.display().to_string();

                                if entry.is_dir {
                                    let resp = ui.selectable_label(false, format!("📁  {}", entry.name));
                                    if resp.clicked() {
                                        self.sftp_local_path = full_local_str.clone();
                                        self.refresh_local_sftp();
                                    }
                                    resp.context_menu(|ui| {
                                        if ui.button(lang.t("📁 Open folder", "📁 Abrir pasta")).clicked() {
                                            self.sftp_local_path = full_local_str.clone();
                                            self.refresh_local_sftp();
                                            ui.close_menu();
                                        }
                                        if ui.button(lang.t("📋 Copy path", "📋 Copiar endereço")).clicked() {
                                            ctx.copy_text(full_local_str.clone());
                                            self.status = format!("Copied: {full_local_str}");
                                            ui.close_menu();
                                        }
                                    });
                                } else {
                                    let resp = ui.selectable_label(false, format!("📄  {}", entry.name));
                                    if resp.double_clicked() {
                                        if let Err(e) = open_with_os_default(&full_local) {
                                            self.log_gui_error(format!("Failed to open file: {e:#}"));
                                        } else {
                                            self.status = format!("Opened {}", entry.name);
                                        }
                                    }
                                    resp.context_menu(|ui| {
                                        if ui.button(lang.t("📂 Open with default app", "📂 Abrir com programa padrão")).clicked() {
                                            if let Err(e) = open_with_os_default(&full_local) {
                                                self.log_gui_error(format!("Failed to open file: {e:#}"));
                                            }
                                            ui.close_menu();
                                        }
                                        if ui.button(lang.t("📋 Copy path", "📋 Copiar endereço")).clicked() {
                                            ctx.copy_text(full_local_str.clone());
                                            self.status = format!("Copied: {full_local_str}");
                                            ui.close_menu();
                                        }
                                        if ui.button(lang.t("➡ Upload to remote folder", "➡ Enviar para pasta remota")).clicked() {
                                            if let Some(srv) = self
                                                .servers
                                                .iter()
                                                .find(|s| s.alias == self.sftp_server_alias)
                                                .cloned()
                                            {
                                                self.spawn_sftp_upload(srv, full_local.clone());
                                            }
                                            ui.close_menu();
                                        }
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button(lang.t("➡ Upload", "➡ Enviar"))
                                                .clicked()
                                            {
                                                if let Some(srv) = self
                                                    .servers
                                                    .iter()
                                                    .find(|s| s.alias == self.sftp_server_alias)
                                                    .cloned()
                                                {
                                                    self.spawn_sftp_upload(srv, full_local.clone());
                                                }
                                            }
                                            ui.weak(format!("{} B", entry.size));
                                        },
                                    );
                                }
                            });
                        }
                    });
            });

            // RIGHT PANE: REMOTE SERVER
            cols[1].group(|ui| {
                ui.horizontal(|ui| {
                    ui.strong(lang.t("🌐 Remote Server:", "🌐 Servidor Remoto:"));
                    egui::ComboBox::from_id_salt("sftp_srv_combo")
                        .selected_text(&self.sftp_server_alias)
                        .show_ui(ui, |ui| {
                            for s in &self.servers {
                                ui.selectable_value(
                                    &mut self.sftp_server_alias,
                                    s.alias.clone(),
                                    &s.alias,
                                );
                            }
                        });
                });
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.sftp_path)
                            .desired_width(ui.available_width() - 120.0),
                    );
                    if ui.button(lang.t("List", "Listar")).clicked() {
                        self.fetch_sftp_dir(self.sftp_path.clone());
                    }
                    if ui.button(".. ⬆").clicked() {
                        let parent = self
                            .sftp_path
                            .trim_end_matches('/')
                            .rsplit_once('/')
                            .map(|(p, _)| if p.is_empty() { "/" } else { p })
                            .unwrap_or("/")
                            .to_string();
                        self.fetch_sftp_dir(parent);
                    }
                });
                ui.separator();

                let avail_h = ui.available_height().max(180.0);
                egui::ScrollArea::vertical()
                    .id_salt("sftp_remote_scroll")
                    .max_height(avail_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let entries = self.sftp_entries.clone();
                        for entry in entries {
                            ui.horizontal(|ui| {
                                let remote_full = format!(
                                    "{}/{}",
                                    self.sftp_path.trim_end_matches('/'),
                                    entry.name
                                );

                                if entry.is_dir {
                                    let resp = ui.selectable_label(false, format!("📁  {}", entry.name));
                                    if resp.clicked() {
                                        self.fetch_sftp_dir(remote_full.clone());
                                    }
                                    resp.context_menu(|ui| {
                                        if ui.button(lang.t("📁 Open folder", "📁 Abrir pasta")).clicked() {
                                            self.fetch_sftp_dir(remote_full.clone());
                                            ui.close_menu();
                                        }
                                        if ui.button(lang.t("📋 Copy remote path", "📋 Copiar endereço remoto")).clicked() {
                                            ctx.copy_text(remote_full.clone());
                                            self.status = format!("Copied: {remote_full}");
                                            ui.close_menu();
                                        }
                                    });
                                } else {
                                    let resp = ui.selectable_label(false, format!("📄  {}", entry.name));
                                    if resp.double_clicked() {
                                        if let Some(srv) = self
                                            .servers
                                            .iter()
                                            .find(|s| s.alias == self.sftp_server_alias)
                                            .cloned()
                                        {
                                            self.spawn_sftp_download_and_open(
                                                srv,
                                                remote_full.clone(),
                                                entry.name.clone(),
                                            );
                                        }
                                    }
                                    resp.context_menu(|ui| {
                                        if ui.button(lang.t("📂 Download & open (temp)", "📂 Baixar e abrir (temp)")).clicked() {
                                            if let Some(srv) = self
                                                .servers
                                                .iter()
                                                .find(|s| s.alias == self.sftp_server_alias)
                                                .cloned()
                                            {
                                                self.spawn_sftp_download_and_open(
                                                    srv,
                                                    remote_full.clone(),
                                                    entry.name.clone(),
                                                );
                                            }
                                            ui.close_menu();
                                        }
                                        if ui.button(lang.t("📋 Copy remote path", "📋 Copiar endereço remoto")).clicked() {
                                            ctx.copy_text(remote_full.clone());
                                            self.status = format!("Copied: {remote_full}");
                                            ui.close_menu();
                                        }
                                        if ui.button(lang.t("⬅ Download to local folder", "⬅ Baixar para pasta local")).clicked() {
                                            if let Some(srv) = self
                                                .servers
                                                .iter()
                                                .find(|s| s.alias == self.sftp_server_alias)
                                                .cloned()
                                            {
                                                let local =
                                                    PathBuf::from(self.sftp_local_path.trim())
                                                        .join(&entry.name);
                                                self.spawn_sftp_download(srv, remote_full.clone(), local);
                                            }
                                            ui.close_menu();
                                        }
                                        ui.separator();
                                        if ui.button(lang.t("🗑 Delete remote file", "🗑 Apagar arquivo remoto")).clicked() {
                                            if let Some(srv) = self
                                                .servers
                                                .iter()
                                                .find(|s| s.alias == self.sftp_server_alias)
                                                .cloned()
                                            {
                                                self.spawn_sftp_delete(srv, remote_full.clone());
                                            }
                                            ui.close_menu();
                                        }
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button(lang.t("⬅ Download", "⬅ Baixar"))
                                                .clicked()
                                            {
                                                if let Some(srv) = self
                                                    .servers
                                                    .iter()
                                                    .find(|s| s.alias == self.sftp_server_alias)
                                                    .cloned()
                                                {
                                                    let local =
                                                        PathBuf::from(self.sftp_local_path.trim())
                                                            .join(&entry.name);
                                                    self.spawn_sftp_download(srv, remote_full.clone(), local);
                                                }
                                            }
                                            ui.weak(format!("{} B", entry.size));
                                        },
                                    );
                                }
                            });
                        }
                    });
            });
        });
    }

    fn spawn_sftp_upload(&mut self, srv: Server, local: PathBuf) {
        let fname = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "upload.bin".into());
        let remote_dir = self.sftp_path.clone();
        let remote = format!("{}/{}", remote_dir.trim_end_matches('/'), fname);
        let tx = self.tx.clone();
        self.status = format!("Uploading {} -> {}...", fname, remote);
        self.rt.spawn(async move {
            let res = async {
                let logger = AuditLogger::next_to_binary()?;
                let n = sftp_ops::upload_single_file(&srv, &local, &remote, &logger).await?;
                let entries = sftp_ops::list_remote_dir(&srv, &remote_dir).await?;
                Ok::<(u64, Vec<RemoteEntry>), anyhow::Error>((n, entries))
            }
            .await;
            match res {
                Ok((n, entries)) => {
                    let _ = tx.send(BgEvent::SftpEntries(remote_dir, entries));
                    let _ = tx.send(BgEvent::Status(format!("Upload complete ({n} bytes).")));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(format!("SFTP upload error: {e:#}")));
                }
            }
        });
    }

    fn spawn_sftp_download(&mut self, srv: Server, remote: String, local: PathBuf) {
        let tx = self.tx.clone();
        self.status = format!("Downloading {} -> {}...", remote, local.display());
        self.rt.spawn(async move {
            let res = async {
                let logger = AuditLogger::next_to_binary()?;
                sftp_ops::download_single_file(&srv, &remote, &local, &logger).await
            }
            .await;
            match res {
                Ok(n) => {
                    let _ = tx.send(BgEvent::Status(format!(
                        "Download complete ({n} bytes) -> {}",
                        local.display()
                    )));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(format!("SFTP download error: {e:#}")));
                }
            }
        });
    }

    fn spawn_sftp_download_and_open(&mut self, srv: Server, remote: String, file_name: String) {
        let temp_file = std::env::temp_dir()
            .join("dplyagent_preview")
            .join(&file_name);
        let tx = self.tx.clone();
        self.status = format!("Downloading {} to temp & opening...", file_name);
        self.rt.spawn(async move {
            let res = async {
                let logger = AuditLogger::next_to_binary()?;
                let n = sftp_ops::download_single_file(&srv, &remote, &temp_file, &logger).await?;
                open_with_os_default(&temp_file)?;
                Ok::<u64, anyhow::Error>(n)
            }
            .await;
            match res {
                Ok(n) => {
                    let _ = tx.send(BgEvent::Status(format!(
                        "Opened '{}' ({n} bytes) from temp.",
                        file_name
                    )));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(format!(
                        "Failed to open '{}': {e:#}",
                        file_name
                    )));
                }
            }
        });
    }

    fn spawn_sftp_delete(&mut self, srv: Server, remote: String) {
        let remote_dir = self.sftp_path.clone();
        let tx = self.tx.clone();
        self.status = format!("Deleting remote file {}...", remote);
        self.rt.spawn(async move {
            let res = async {
                let logger = AuditLogger::next_to_binary()?;
                sftp_ops::remove_remote_file(&srv, &remote, &logger).await?;
                let entries = sftp_ops::list_remote_dir(&srv, &remote_dir).await?;
                Ok::<Vec<RemoteEntry>, anyhow::Error>(entries)
            }
            .await;
            match res {
                Ok(entries) => {
                    let _ = tx.send(BgEvent::SftpEntries(remote_dir, entries));
                    let _ = tx.send(BgEvent::Status(format!("Deleted remote file: {remote}")));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(format!("SFTP delete error: {e:#}")));
                }
            }
        });
    }

    fn fetch_sftp_dir(&mut self, path: String) {
        let Some(srv) = self.servers.iter().find(|s| s.alias == self.sftp_server_alias).cloned() else {
            self.log_gui_error("Selecione um servidor para navegar no SFTP.");
            return;
        };
        let tx = self.tx.clone();
        self.status = format!("Listando {}:{}...", srv.alias, path);
        self.rt.spawn(async move {
            match sftp_ops::list_remote_dir(&srv, &path).await {
                Ok(entries) => {
                    let _ = tx.send(BgEvent::SftpEntries(path, entries));
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(format!("Erro SFTP: {e:#}")));
                }
            }
        });
    }

    fn ui_console_logs(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        const LOG_AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
        if self.audit_log_auto_refresh {
            if self.audit_log_last_refresh.elapsed() >= LOG_AUTO_REFRESH_INTERVAL {
                self.refresh_audit_log();
            }
            ctx.request_repaint_after(LOG_AUTO_REFRESH_INTERVAL);
        }

        let lang = self.lang;
        ui.heading(lang.t("Quick Console & Audit Log (log/log.log)", "Console Rápido & Auditoria (log/log.log)"));
        ui.horizontal(|ui| {
            ui.label(lang.t("Server:", "Servidor:"));
            egui::ComboBox::from_id_salt("console_srv_combo")
                .selected_text(&self.console_server_alias)
                .show_ui(ui, |ui| {
                    for s in &self.servers {
                        ui.selectable_value(&mut self.console_server_alias, s.alias.clone(), &s.alias);
                    }
                });
            ui.text_edit_singleline(&mut self.console_cmd);
            if ui.button(lang.t("Run", "Executar")).clicked() {
                if let Some(srv) = self.servers.iter().find(|s| s.alias == self.console_server_alias).cloned() {
                    let cmd = self.console_cmd.clone();
                    let tx = self.tx.clone();
                    self.status = format!("Executando em '{}': {}...", srv.alias, cmd);
                    self.rt.spawn(async move {
                        let res = async {
                            let logger = AuditLogger::next_to_binary()?;
                            ssh::exec_command(&srv, &cmd, &logger).await
                        }
                        .await;
                        match res {
                            Ok(code) => {
                                let _ = tx.send(BgEvent::ConsoleOutput(format!(
                                    "Comando finalizado (exit_code={code}). Veja o log abaixo."
                                )));
                            }
                            Err(e) => {
                                let msg = format!("Erro ao executar comando: {e:#}");
                                let _ = tx.send(BgEvent::ConsoleOutput(msg.clone()));
                                let _ = tx.send(BgEvent::Error(msg));
                            }
                        }
                    });
                }
            }
            if ui.button(lang.t("Open Native Terminal", "Abrir Terminal Nativo")).clicked() {
                let alias = self.console_server_alias.clone();
                if !alias.is_empty() {
                    self.open_native_ssh_terminal(&alias);
                }
            }
        });

        if !self.console_output.is_empty() {
            ui.label(&self.console_output);
        }

        ui.separator();
        ui.horizontal(|ui| {
            ui.strong(lang.t("Local Audit Log (log/log.log):", "Log de Auditoria Local (log/log.log):"));
            if ui.button(lang.t("Refresh Log", "Atualizar Log")).clicked() {
                self.refresh_audit_log();
                self.audit_log_scroll_to_bottom = true;
            }
            let was_auto = self.audit_log_auto_refresh;
            ui.checkbox(
                &mut self.audit_log_auto_refresh,
                lang.t("Auto-refresh (Auto-scroll)", "Atualizar sempre (Auto-scroll)"),
            );
            if self.audit_log_auto_refresh && !was_auto {
                self.refresh_audit_log();
                self.audit_log_scroll_to_bottom = true;
            }
        });

        let should_scroll_bottom = self.audit_log_scroll_to_bottom;
        egui::ScrollArea::vertical()
            .id_salt("audit_log_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(self.audit_log_auto_refresh)
            .show(ui, |ui| {
                let avail_h = ui.available_height().max(180.0);
                ui.add_sized(
                    [ui.available_width(), avail_h],
                    egui::TextEdit::multiline(&mut self.audit_log_content)
                        .font(egui::TextStyle::Monospace),
                );
                if should_scroll_bottom {
                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                }
            });
        if should_scroll_bottom {
            self.audit_log_scroll_to_bottom = false;
        }
    }

    fn ui_git_guide(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;
        ui.heading(lang.t(
            "Dynamic Git Setup & Configuration Guide",
            "Guia Dinâmico de Instalação e Configuração do Git",
        ));
        ui.add_space(6.0);

        ui.horizontal(|ui| {
            match &self.git_version {
                Some(v) => ui.colored_label(
                    egui::Color32::LIGHT_GREEN,
                    format!("{}: {v}", lang.t("Git installed", "Git instalado")),
                ),
                None => ui.colored_label(
                    egui::Color32::LIGHT_RED,
                    lang.t("Git not detected on this machine.", "Git não detectado nesta máquina."),
                ),
            };
            if ui.button(lang.t("Check again", "Verificar novamente")).clicked() {
                self.refresh_git_status();
            }
        });

        ui.separator();
        ui.strong(lang.t("1. Quick Install:", "1. Instalação Rápida:"));
        let install_cmd = if cfg!(windows) {
            "winget install --id Git.Git -e --source winget"
        } else if cfg!(target_os = "macos") {
            "brew install git"
        } else {
            "sudo apt update && sudo apt install -y git"
        };
        ui.horizontal(|ui| {
            ui.monospace(install_cmd);
            if ui.button(lang.t("Copy install command", "Copiar comando de instalação")).clicked() {
                ctx.copy_text(install_cmd.to_string());
                self.status = lang
                    .t("Git install command copied!", "Comando de instalação do Git copiado!")
                    .into();
            }
        });

        ui.separator();
        ui.strong(lang.t(
            "2. Configure your Name & Email (fill in your real details below):",
            "2. Configure seu Nome e E-mail (preencha seus dados reais abaixo):",
        ));
        egui::Grid::new("git_cfg_grid").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label(lang.t("Your Name:", "Seu Nome:"));
            ui.add(
                egui::TextEdit::singleline(&mut self.git_user_name)
                    .hint_text(lang.t("e.g. Jane Doe", "Ex: Maria Silva")),
            );
            ui.end_row();

            ui.label(lang.t("Your Email:", "Seu E-mail:"));
            ui.add(
                egui::TextEdit::singleline(&mut self.git_user_email)
                    .hint_text(lang.t("e.g. jane@example.com", "Ex: maria@email.com")),
            );
            ui.end_row();
        });

        let name = self.git_user_name.trim().to_string();
        let email = self.git_user_email.trim().to_string();
        let valid = !name.is_empty() && email.contains('@');

        if valid {
            let cmd = format!(
                "git config --global user.name \"{name}\" && git config --global user.email \"{email}\""
            );
            ui.add_space(6.0);
            ui.label(lang.t("Ready-to-run command with your details:", "Comando pronto com seus dados:"));
            ui.monospace(&cmd);

            ui.horizontal(|ui| {
                if ui.button(lang.t("Apply to Git Now", "Aplicar Agora no Git")).clicked() {
                    let r1 = Command::new("git")
                        .args(["config", "--global", "user.name", &name])
                        .status();
                    let r2 = Command::new("git")
                        .args(["config", "--global", "user.email", &email])
                        .status();
                    match (r1, r2) {
                        (Ok(s1), Ok(s2)) if s1.success() && s2.success() => {
                            self.status = format!("Git configured for {name} <{email}>!");
                        }
                        _ => {
                            self.log_gui_error(lang.t(
                                "Failed to run git config. Make sure Git is installed.",
                                "Falha ao executar git config. Verifique se o Git está instalado.",
                            ));
                        }
                    }
                }
                if ui.button(lang.t("Copy Command", "Copiar Comando")).clicked() {
                    ctx.copy_text(cmd);
                    self.status = lang
                        .t("git config command copied!", "Comando git config copiado!")
                        .into();
                }
            });
        } else {
            ui.colored_label(
                egui::Color32::YELLOW,
                lang.t(
                    "Enter your name and a valid email above to generate/apply the command.",
                    "Preencha seu nome e um e-mail válido acima para gerar/aplicar o comando.",
                ),
            );
        }
    }
}

fn open_with_os_default(path: &std::path::Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::ptr;

        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: *mut std::ffi::c_void,
                lpOperation: *const u16,
                lpFile: *const u16,
                lpParameters: *const u16,
                lpDirectory: *const u16,
                nShowCmd: i32,
            ) -> isize;
        }

        let to_wide = |s: &OsStr| -> Vec<u16> {
            s.encode_wide().chain(std::iter::once(0)).collect()
        };
        let op = to_wide(OsStr::new("open"));
        let file = to_wide(path.as_os_str());
        let code = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                op.as_ptr(),
                file.as_ptr(),
                ptr::null(),
                ptr::null(),
                1,
            )
        };
        if code > 32 {
            Ok(())
        } else {
            Err(anyhow::anyhow!("ShellExecuteW failed with code {code}"))
        }
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn()?;
        Ok(())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open").arg(path).spawn()?;
        Ok(())
    }
}

fn test_status_button(
    ui: &mut egui::Ui,
    state: TestState,
    idle_label: &str,
    lang: Lang,
) -> egui::Response {
    match state {
        TestState::Idle => ui.button(format!("⚡ {idle_label}")),
        TestState::Testing => ui.add_enabled(
            false,
            egui::Button::new(lang.t("⏳ Testing...", "⏳ Testando...")),
        ),
        TestState::Ok => ui.add(
            egui::Button::new(
                egui::RichText::new(lang.t("✓ Connected", "✓ Conectado"))
                    .color(egui::Color32::WHITE),
            )
            .fill(egui::Color32::from_rgb(34, 139, 34)),
        ),
        TestState::Failed => ui.add(
            egui::Button::new(
                egui::RichText::new(lang.t("✗ Failed", "✗ Falhou")).color(egui::Color32::WHITE),
            )
            .fill(egui::Color32::from_rgb(185, 45, 45)),
        ),
    }
}

fn pick_save_json_file(title: &str, default_name: &str) -> std::result::Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        win32_file_dialog(title, Some(default_name), true)
    }
    #[cfg(target_os = "macos")]
    {
        let escaped_title = title.replace('\\', "\\\\").replace('"', "\\\"");
        let escaped_name = default_name.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            r#"POSIX path of (choose file name with prompt "{escaped_title}" default name "{escaped_name}")"#
        );
        match Command::new("osascript").args(["-e", &script]).output() {
            Ok(out) if out.status.success() => {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if p.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(PathBuf::from(p)))
                }
            }
            Ok(_) => Ok(None),
            Err(e) => Err(format!("osascript unavailable: {e}")),
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_file_dialog(title, Some(default_name), true)
    }
}

fn pick_open_json_file(title: &str) -> std::result::Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        win32_file_dialog(title, None, false)
    }
    #[cfg(target_os = "macos")]
    {
        let escaped_title = title.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            r#"POSIX path of (choose file with prompt "{escaped_title}" of type {{"json", "public.json"}})"#
        );
        match Command::new("osascript").args(["-e", &script]).output() {
            Ok(out) if out.status.success() => {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if p.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(PathBuf::from(p)))
                }
            }
            Ok(_) => Ok(None),
            Err(e) => Err(format!("osascript unavailable: {e}")),
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        linux_file_dialog(title, None, false)
    }
}

#[cfg(windows)]
fn win32_file_dialog(
    title: &str,
    default_name: Option<&str>,
    save: bool,
) -> std::result::Result<Option<PathBuf>, String> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::ptr;

    #[repr(C)]
    #[allow(non_snake_case)]
    struct OPENFILENAMEW {
        lStructSize: u32,
        hwndOwner: *mut std::ffi::c_void,
        hInstance: *mut std::ffi::c_void,
        lpstrFilter: *const u16,
        lpstrCustomFilter: *mut u16,
        nMaxCustFilter: u32,
        nFilterIndex: u32,
        lpstrFile: *mut u16,
        nMaxFile: u32,
        lpstrFileTitle: *mut u16,
        nMaxFileTitle: u32,
        lpstrInitialDir: *const u16,
        lpstrTitle: *const u16,
        Flags: u32,
        nFileOffset: u16,
        nFileExtension: u16,
        lpstrDefExt: *const u16,
        lCustData: isize,
        lpfnHook: *mut std::ffi::c_void,
        lpTemplateName: *const u16,
        pvReserved: *mut std::ffi::c_void,
        dwReserved: u32,
        FlagsEx: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(lpofn: *mut OPENFILENAMEW) -> i32;
        fn GetSaveFileNameW(lpofn: *mut OPENFILENAMEW) -> i32;
        fn CommDlgExtendedError() -> u32;
    }

    const OFN_OVERWRITEPROMPT: u32 = 0x0000_0002;
    const OFN_NOCHANGEDIR: u32 = 0x0000_0008;
    const OFN_PATHMUSTEXIST: u32 = 0x0000_0800;
    const OFN_FILEMUSTEXIST: u32 = 0x0000_1000;
    const OFN_EXPLORER: u32 = 0x0008_0000;

    let filter: Vec<u16> = "JSON (*.json)\0*.json\0All Files (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title_wide: Vec<u16> = format!("{title}\0").encode_utf16().collect();
    let def_ext: Vec<u16> = "json\0".encode_utf16().collect();

    let mut file_buf = vec![0u16; 4096];
    if let Some(name) = default_name {
        let encoded: Vec<u16> = name.encode_utf16().collect();
        let len = encoded.len().min(file_buf.len() - 1);
        file_buf[..len].copy_from_slice(&encoded[..len]);
    }

    let flags = if save {
        OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR
    } else {
        OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR
    };

    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: ptr::null_mut(),
        hInstance: ptr::null_mut(),
        lpstrFilter: filter.as_ptr(),
        lpstrCustomFilter: ptr::null_mut(),
        nMaxCustFilter: 0,
        nFilterIndex: 1,
        lpstrFile: file_buf.as_mut_ptr(),
        nMaxFile: file_buf.len() as u32,
        lpstrFileTitle: ptr::null_mut(),
        nMaxFileTitle: 0,
        lpstrInitialDir: ptr::null(),
        lpstrTitle: title_wide.as_ptr(),
        Flags: flags,
        nFileOffset: 0,
        nFileExtension: 0,
        lpstrDefExt: def_ext.as_ptr(),
        lCustData: 0,
        lpfnHook: ptr::null_mut(),
        lpTemplateName: ptr::null(),
        pvReserved: ptr::null_mut(),
        dwReserved: 0,
        FlagsEx: 0,
    };

    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut ofn)
        } else {
            GetOpenFileNameW(&mut ofn)
        }
    };

    if ok != 0 {
        let end = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        let path_os = OsString::from_wide(&file_buf[..end]);
        Ok(Some(PathBuf::from(path_os)))
    } else {
        let err_code = unsafe { CommDlgExtendedError() };
        if err_code == 0 {
            Ok(None)
        } else {
            Err(format!("Win32 file dialog failed with error 0x{err_code:x}"))
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn linux_file_dialog(
    title: &str,
    default_name: Option<&str>,
    save: bool,
) -> std::result::Result<Option<PathBuf>, String> {
    if Command::new("zenity")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        let mut cmd = Command::new("zenity");
        cmd.arg("--file-selection")
            .arg(format!("--title={title}"))
            .arg("--file-filter=JSON (*.json) | *.json")
            .arg("--file-filter=* | *");
        if save {
            cmd.arg("--save").arg("--confirm-overwrite");
            if let Some(name) = default_name {
                cmd.arg(format!("--filename={name}"));
            }
        }
        return match cmd.output() {
            Ok(out) if out.status.success() => {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if p.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(PathBuf::from(p)))
                }
            }
            Ok(_) => Ok(None),
            Err(e) => Err(format!("zenity failed: {e}")),
        };
    }

    if Command::new("kdialog")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        let start = default_name
            .map(|n| format!("./{n}"))
            .unwrap_or_else(|| ".".to_string());
        let mode_arg = if save {
            "--getsavefilename"
        } else {
            "--getopenfilename"
        };
        return match Command::new("kdialog")
            .args([mode_arg, &start, "*.json", "--title", title])
            .output()
        {
            Ok(out) if out.status.success() => {
                let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if p.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(PathBuf::from(p)))
                }
            }
            Ok(_) => Ok(None),
            Err(e) => Err(format!("kdialog failed: {e}")),
        };
    }

    Err("no native Linux file dialog helper (zenity/kdialog) installed".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn new_test_gui() -> DplyGui {
        let (tx, rx) = mpsc::channel();
        let rt = tokio::runtime::Runtime::new().unwrap();
        DplyGui {
            lang: Lang::PtBr,
            tab: Tab::Apps,
            status: String::new(),
            servers: Vec::new(),
            apps: Vec::new(),
            tx,
            rx,
            rt,
            srv_editing: None,
            srv_alias: String::new(),
            srv_host: String::new(),
            srv_port: "22".into(),
            srv_user: "root".into(),
            srv_auth: AuthType::Password,
            srv_key_path: String::new(),
            srv_secret: String::new(),
            app_editing: None,
            app_name: String::new(),
            app_server_alias: String::new(),
            app_local_path: String::new(),
            app_remote_path: "/var/www/app".into(),
            app_pre_local: String::new(),
            app_pre_remote: String::new(),
            app_post_remote: String::new(),
            app_post_local: String::new(),
            app_log_cmd: String::new(),
            sftp_local_path: ".".into(),
            sftp_local_entries: Vec::new(),
            sftp_server_alias: String::new(),
            sftp_path: "/".into(),
            sftp_entries: Vec::new(),
            console_server_alias: String::new(),
            console_cmd: String::new(),
            console_output: String::new(),
            audit_log_content: String::new(),
            audit_log_auto_refresh: true,
            audit_log_last_refresh: Instant::now(),
            audit_log_scroll_to_bottom: true,
            git_version: None,
            git_user_name: String::new(),
            git_user_email: String::new(),
            scan_ports: "22".into(),
            scan_running: false,
            scan_results: Vec::new(),
            test_states: HashMap::new(),
            confirm_remove_server: None,
            file_dialog_open: false,
            pending_import_conflict: None,
            fallback_file_modal: None,
            update_state: UpdateUiState::Idle,
            pending_close_for_restart: false,
        }
    }

    #[test]
    fn reload_data_from_picks_up_external_db_changes() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("gui_reload.db")).unwrap();

        let srv = db
            .add_server(&NewServer {
                alias: "prod-vps".into(),
                host: "10.0.0.1".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::None,
                key_path: None,
                credential_key: None,
            })
            .unwrap();
        db.add_app(&NewApp {
            name: "loja".into(),
            server_id: srv.id,
            local_path: "./loja".into(),
            remote_path: "/var/www/loja".into(),
            deploy_method: "sftp".into(),
            pre_deploy_local: None,
            pre_deploy_remote: None,
            post_deploy_remote: None,
            post_deploy_local: None,
            log_command: None,
        })
        .unwrap();

        let mut gui = new_test_gui();
        gui.reload_data_from(&db);
        assert_eq!(gui.servers.len(), 1);
        assert_eq!(gui.apps.len(), 1);
        assert_eq!(gui.app_server_alias, "prod-vps");
        assert_eq!(gui.apps[0].remote_path, "/var/www/loja");

        // Simulate external AI agent modifying app and renaming server in SQLite.
        db.update_server(
            "prod-vps",
            &UpdateServer {
                alias: Some("prod-vps-2".into()),
                ..Default::default()
            },
        )
        .unwrap();
        db.update_app(
            "loja",
            &UpdateApp {
                remote_path: Some("/srv/loja-v2".into()),
                ..Default::default()
            },
        )
        .unwrap();

        gui.reload_data_from(&db);
        assert_eq!(gui.servers[0].alias, "prod-vps-2");
        assert_eq!(gui.app_server_alias, "prod-vps-2");
        assert_eq!(gui.sftp_server_alias, "prod-vps-2");
        assert_eq!(gui.console_server_alias, "prod-vps-2");
        assert_eq!(gui.apps[0].server_alias, "prod-vps-2");
        assert_eq!(gui.apps[0].remote_path, "/srv/loja-v2");
    }

    #[test]
    fn ui_apps_renders_server_name_without_wrapping_single_chars() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("gui_apps_layout.db")).unwrap();
        let srv = db
            .add_server(&NewServer {
                alias: "servidor-producao".into(),
                host: "10.0.0.5".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::None,
                key_path: None,
                credential_key: None,
            })
            .unwrap();
        db.add_app(&NewApp {
            name: "meu-app".into(),
            server_id: srv.id,
            local_path: "/home/user/projects/meu-app".into(),
            remote_path: "/var/www/meu-app".into(),
            deploy_method: "sftp".into(),
            pre_deploy_local: None,
            pre_deploy_remote: None,
            post_deploy_remote: None,
            post_deploy_local: None,
            log_command: None,
        })
        .unwrap();

        let mut gui = new_test_gui();
        gui.reload_data_from(&db);

        let ctx = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(780.0, 480.0),
            )),
            ..Default::default()
        };

        let mut output = egui::FullOutput::default();
        for _ in 0..3 {
            output = ctx.run(raw_input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    gui.ui_apps(ui, ctx);
                });
            });
        }

        let mut found_server_shapes = 0;
        for clipped in &output.shapes {
            if let egui::Shape::Text(text_shape) = &clipped.shape {
                let text = text_shape.galley.text();
                if text.contains("servidor-producao") {
                    found_server_shapes += 1;
                    assert_eq!(
                        text_shape.galley.rows.len(),
                        1,
                        "server name galley should stay on a single line, got {} rows for {:?}",
                        text_shape.galley.rows.len(),
                        text
                    );
                }
            }
        }
        assert!(
            found_server_shapes >= 2,
            "expected server name in both app card and combo box, found {found_server_shapes}"
        );
    }

    #[test]
    fn embedded_icon_png_loads_correctly() {
        let icon = eframe::icon_data::from_png_bytes(APP_ICON_PNG).expect("icon.png should decode");
        assert_eq!(icon.width, 512);
        assert_eq!(icon.height, 512);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_desktop_entry_creates_icon_and_desktop_file() {
        let dir = tempdir().unwrap();
        let exe = dir.path().join("dply_linux");
        ensure_linux_desktop_entry_in(dir.path(), &exe).unwrap();

        let icon_path = dir.path().join("icons/hicolor/512x512/apps/dplyagent.png");
        let desktop_path = dir.path().join("applications/dplyagent.desktop");
        assert!(icon_path.exists());
        assert!(desktop_path.exists());
        assert_eq!(std::fs::read(&icon_path).unwrap(), APP_ICON_PNG);

        let desktop = std::fs::read_to_string(&desktop_path).unwrap();
        assert!(desktop.contains("StartupWMClass=dplyagent"));
        assert!(desktop.contains(&format!("Icon={}", icon_path.display())));
        assert!(desktop.contains(&format!("Exec=\"{}\"", exe.display())));
    }

    #[test]
    fn ui_console_logs_defaults_to_auto_refresh_and_scrolls_to_bottom() {
        let mut gui = new_test_gui();
        gui.tab = Tab::ConsoleLogs;
        assert!(gui.audit_log_auto_refresh);
        assert!(gui.audit_log_scroll_to_bottom);

        // Populate enough lines to overflow the scroll viewport.
        gui.audit_log_content = (1..=120)
            .map(|i| format!("[2026-12-26T10:00:{:02}] log line #{i}", i % 60))
            .collect::<Vec<_>>()
            .join("\n");

        let ctx = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(780.0, 480.0),
            )),
            ..Default::default()
        };

        let mut output = egui::FullOutput::default();
        for _ in 0..3 {
            output = ctx.run(raw_input.clone(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    gui.ui_console_logs(ui, ctx);
                });
            });
        }

        // One-shot scroll flag was consumed and periodic repaint was requested.
        assert!(!gui.audit_log_scroll_to_bottom);
        let repaint_delay = output
            .viewport_output
            .values()
            .next()
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::MAX);
        assert!(
            repaint_delay <= Duration::from_secs(1),
            "expected auto-refresh repaint <= 1s, got {repaint_delay:?}"
        );

        // Turning auto-refresh off stops periodic repaints once animations settle.
        gui.audit_log_auto_refresh = false;
        let mut output_paused = egui::FullOutput::default();
        for step in 1..=5 {
            let mut input = raw_input.clone();
            input.time = Some(step as f64);
            output_paused = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    gui.ui_console_logs(ui, ctx);
                });
            });
        }
        let paused_delay = output_paused
            .viewport_output
            .values()
            .next()
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::ZERO);
        assert!(
            paused_delay > Duration::from_secs(1),
            "expected no 1s repaint when auto-refresh is disabled, got {paused_delay:?}"
        );
    }

    #[test]
    fn gui_export_and_import_workflow_handles_clean_and_conflicting_imports() {
        let dir = tempdir().unwrap();
        let db_a = Database::open(&dir.path().join("machine_a.db")).unwrap();
        let srv = db_a
            .add_server(&NewServer {
                alias: "vps-main".into(),
                host: "198.51.100.42".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::Password,
                key_path: None,
                credential_key: Some("server:vps-main".into()),
            })
            .unwrap();
        db_a.add_app(&NewApp {
            name: "portal".into(),
            server_id: srv.id,
            local_path: "./portal".into(),
            remote_path: "/var/www/portal".into(),
            deploy_method: "sftp".into(),
            pre_deploy_local: Some("npm run build".into()),
            pre_deploy_remote: None,
            post_deploy_remote: Some("pm2 reload portal".into()),
            post_deploy_local: None,
            log_command: Some("pm2 logs portal --lines 100".into()),
        })
        .unwrap();

        let mut gui_a = new_test_gui();
        gui_a.reload_data_from(&db_a);

        // Export without extension auto-appends .json
        let export_file_no_ext = dir.path().join("my-dply-export");
        gui_a.perform_export_from_db(&db_a, &export_file_no_ext);
        let export_file = dir.path().join("my-dply-export.json");
        assert!(export_file.exists());

        // Clean import on Machine B succeeds immediately with no conflict modal
        let db_b = Database::open(&dir.path().join("machine_b.db")).unwrap();
        let mut gui_b = new_test_gui();
        gui_b.prepare_import_into_db(&db_b, &export_file, false);
        assert!(gui_b.pending_import_conflict.is_none());
        assert_eq!(gui_b.servers.len(), 1);
        assert_eq!(gui_b.apps.len(), 1);
        assert_eq!(gui_b.apps[0].name, "portal");
        assert!(gui_b.status.contains("vps-main"));

        // Re-importing on Machine B detects conflict and opens conflict state instead of silently overwriting
        gui_b.prepare_import_into_db(&db_b, &export_file, false);
        let pending = gui_b
            .pending_import_conflict
            .clone()
            .expect("conflict modal state should be populated");
        assert_eq!(pending.srv_conflicts, vec!["vps-main".to_string()]);
        assert_eq!(pending.app_conflicts, vec!["portal".to_string()]);

        // Render both Servers tab (with Export/Import buttons) and Conflict Modal in headless egui
        let ctx = egui::Context::default();
        let raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(780.0, 480.0),
            )),
            ..Default::default()
        };
        let output = ctx.run(raw_input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                gui_b.ui_servers(ui, ctx);
            });
            gui_b.ui_confirm_import_conflict_modal(ctx);
        });

        let mut saw_export_btn = false;
        let mut saw_import_btn = false;
        for clipped in &output.shapes {
            if let egui::Shape::Text(t) = &clipped.shape {
                let s = t.galley.text();
                if s.contains("Exportar JSON") {
                    saw_export_btn = true;
                }
                if s.contains("Importar JSON") {
                    saw_import_btn = true;
                }
            }
        }
        assert!(saw_export_btn, "Exportar JSON button should render");
        assert!(saw_import_btn, "Importar JSON button should render");
    }
}
