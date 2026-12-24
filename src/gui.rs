use crate::agent_guide;
use crate::db::Database;
use crate::deploy;
use crate::logger::AuditLogger;
use crate::models::{App, AuthType, DeployScope, NewApp, NewServer, Server, UpdateApp, UpdateServer};
use crate::net_scan::{self, DiscoveredSsh};
use crate::secrets;
use crate::sftp_ops::{self, RemoteEntry};
use crate::ssh;
use anyhow::Result;
use eframe::egui;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};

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
    TestResult { target: String, ok: bool, msg: String },
    SftpEntries(String, Vec<RemoteEntry>),
    ConsoleOutput(String),
    ScanResults(String, Vec<DiscoveredSsh>),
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

pub fn run_gui() -> Result<()> {
    #[cfg(windows)]
    hide_console_if_double_clicked();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([780.0, 480.0])
        .with_min_inner_size([640.0, 400.0])
        .with_title("DplyAgent — VPS Deploy & AI Broker");

    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "DplyAgent",
        options,
        Box::new(|_cc| Ok(Box::new(DplyGui::new()))),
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

            git_version: None,
            git_user_name: String::new(),
            git_user_email: String::new(),

            scan_ports: "22".into(),
            scan_running: false,
            scan_results: Vec::new(),
            test_states: HashMap::new(),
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

    fn reload_data(&mut self) {
        if let Ok(db) = Database::open_default() {
            if let Ok(srvs) = db.list_servers() {
                if self.app_server_alias.is_empty() {
                    if let Some(first) = srvs.first() {
                        self.app_server_alias = first.alias.clone();
                        self.sftp_server_alias = first.alias.clone();
                        self.console_server_alias = first.alias.clone();
                    }
                }
                self.servers = srvs;
            }
            if let Ok(apps) = db.list_apps(None) {
                self.apps = apps;
            }
        }
    }

    fn refresh_audit_log(&mut self) {
        if let Ok(logger) = AuditLogger::next_to_binary() {
            let path = logger.active_log_path();
            self.audit_log_content = std::fs::read_to_string(&path)
                .unwrap_or_else(|_| format!("(Nenhum log encontrado em {})", path.display()));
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
        #[cfg(windows)]
        let res: std::io::Result<()> = {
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

            let to_wide = |s: &str| -> Vec<u16> {
                OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
            };

            let op = to_wide("open");
            let file = to_wide("cmd.exe");
            let params = to_wide(&format!("/K \"\"{exe}\" ssh {alias}\""));
            const SW_SHOWNORMAL: i32 = 1;

            let code = unsafe {
                ShellExecuteW(
                    ptr::null_mut(),
                    op.as_ptr(),
                    file.as_ptr(),
                    params.as_ptr(),
                    ptr::null(),
                    SW_SHOWNORMAL,
                )
            };
            if code > 32 {
                Ok(())
            } else {
                Err(std::io::Error::other(format!("ShellExecuteW failed with code {code}")))
            }
        };

        #[cfg(target_os = "macos")]
        let res = Command::new("osascript")
            .args([
                "-e",
                &format!(r#"tell application "Terminal" to do script "\"{exe}\" ssh {alias}""#),
            ])
            .spawn()
            .map(|_| ());

        #[cfg(all(unix, not(target_os = "macos")))]
        let res = Command::new("x-terminal-emulator")
            .args(["-e", &exe, "ssh", alias])
            .spawn()
            .map(|_| ());

        match res {
            Ok(()) => self.status = format!("Native SSH terminal opened for '{alias}'."),
            Err(e) => self.status = format!("Failed to open native terminal: {e}"),
        }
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
                BgEvent::TestResult { target, ok, msg } => {
                    self.test_states.insert(
                        target,
                        if ok { TestState::Ok } else { TestState::Failed },
                    );
                    self.status = msg;
                    self.refresh_audit_log();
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
            }
        }
    }
}

impl eframe::App for DplyGui {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_events();
        let lang = self.lang;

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

        egui::TopBottomPanel::bottom("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(&self.status);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.weak(format!(
                        "Build #{} | {}",
                        env!("DPLY_BUILD_NUMBER"),
                        env!("DPLY_BUILD_DATE")
                    ));
                });
            });
        });

        egui::CentralPanel::default().show(ctx, |ui| match self.tab {
            Tab::Servers => self.ui_servers(ui, ctx),
            Tab::Apps => self.ui_apps(ui, ctx),
            Tab::Sftp => self.ui_sftp(ui, ctx),
            Tab::ConsoleLogs => self.ui_console_logs(ui),
            Tab::GitGuide => self.ui_git_guide(ui, ctx),
        });
    }
}

impl DplyGui {
    fn ui_servers(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let lang = self.lang;
        ui.columns(2, |cols| {
            // Left column: registered servers list + LAN SSH scanner
            cols[0].heading(lang.t("VPS Servers", "Servidores VPS"));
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
                                let _ = tx.send(BgEvent::Status(format!("Network scan error: {e:#}")));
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
                                if let Ok(db) = Database::open_default() {
                                    match db.remove_server(&s.alias) {
                                        Ok(Some(rem)) => {
                                            if let Some(k) = rem.credential_key {
                                                let _ = secrets::delete_secret(&k);
                                            }
                                            self.status = format!("Server '{}' removed.", s.alias);
                                            self.reload_data();
                                        }
                                        Ok(None) => {}
                                        Err(e) => self.status = format!("Error: {e}"),
                                    }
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
                    if let Ok(db) = Database::open_default() {
                        let cred_key = if !self.srv_secret.is_empty() {
                            let k = secrets::credential_key_for_server(self.srv_alias.trim());
                            if let Err(e) = secrets::set_secret(&k, &self.srv_secret) {
                                self.status = format!("Erro no cofre do SO: {e}");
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
                            Err(e) => self.status = format!("Error saving server: {e}"),
                        }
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
                        self.status = lang
                            .t(
                                "Fill in Host and Username before testing.",
                                "Preencha Host e Usuário antes de testar.",
                            )
                            .into();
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
            cols[0].add_space(6.0);

            egui::ScrollArea::vertical().show(&mut cols[0], |ui| {
                let apps_clone = self.apps.clone();
                if apps_clone.is_empty() {
                    ui.label(lang.t("No applications registered yet.", "Nenhuma aplicação cadastrada."));
                }
                for a in apps_clone {
                    ui.group(|ui| {
                        ui.strong(&a.name);
                        ui.label(format!("[{}] {} -> {}", a.server_alias, a.local_path, a.remote_path));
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
                                if let Ok(db) = Database::open_default() {
                                    let _ = db.remove_app(&a.name);
                                    self.status = format!("App '{}' removed.", a.name);
                                    self.reload_data();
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

            egui::ScrollArea::vertical().show(&mut cols[1], |ui| {
                egui::Grid::new("app_form").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label(lang.t("Name:", "Nome:"));
                    ui.add_enabled(
                        self.app_editing.is_none(),
                        egui::TextEdit::singleline(&mut self.app_name).desired_width(f32::INFINITY),
                    );
                    ui.end_row();

                    ui.label(lang.t("Server:", "Servidor:"));
                    egui::ComboBox::from_id_salt("app_srv_combo")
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
                        if let Ok(db) = Database::open_default() {
                            let srv_id = match db.get_server_by_alias(&self.app_server_alias) {
                                Ok(Some(s)) => s.id,
                                _ => {
                                    self.status = lang
                                        .t(
                                            "Select a valid server before saving.",
                                            "Selecione um servidor válido antes de salvar.",
                                        )
                                        .into();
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
                                Err(e) => self.status = format!("Error saving application: {e}"),
                            }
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
            self.status = format!("Servidor '{}' não encontrado.", app.server_alias);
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
            let msg = match res {
                Ok(()) => format!("Deploy '{}' ({}) finalizado com sucesso!", app.name, scope),
                Err(e) => format!("Erro no deploy '{}': {e:#}", app.name),
            };
            let _ = tx.send(BgEvent::Status(msg));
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
                                            self.status = format!("Failed to open file: {e}");
                                        } else {
                                            self.status = format!("Opened {}", entry.name);
                                        }
                                    }
                                    resp.context_menu(|ui| {
                                        if ui.button(lang.t("📂 Open with default app", "📂 Abrir com programa padrão")).clicked() {
                                            let _ = open_with_os_default(&full_local);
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
                    let _ = tx.send(BgEvent::Status(format!("SFTP upload error: {e:#}")));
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
            let msg = match res {
                Ok(n) => format!("Download complete ({n} bytes) -> {}", local.display()),
                Err(e) => format!("SFTP download error: {e:#}"),
            };
            let _ = tx.send(BgEvent::Status(msg));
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
            let msg = match res {
                Ok(n) => format!("Opened '{}' ({n} bytes) from temp.", file_name),
                Err(e) => format!("Failed to open '{}': {e:#}", file_name),
            };
            let _ = tx.send(BgEvent::Status(msg));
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
                    let _ = tx.send(BgEvent::Status(format!("SFTP delete error: {e:#}")));
                }
            }
        });
    }

    fn fetch_sftp_dir(&mut self, path: String) {
        let Some(srv) = self.servers.iter().find(|s| s.alias == self.sftp_server_alias).cloned() else {
            self.status = "Selecione um servidor para navegar no SFTP.".into();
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
                    let _ = tx.send(BgEvent::Status(format!("Erro SFTP: {e:#}")));
                }
            }
        });
    }

    fn ui_console_logs(&mut self, ui: &mut egui::Ui) {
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
                        let msg = match res {
                            Ok(code) => format!("Comando finalizado (exit_code={code}). Veja o log abaixo."),
                            Err(e) => format!("Erro ao executar comando: {e:#}"),
                        };
                        let _ = tx.send(BgEvent::ConsoleOutput(msg));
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
            }
        });

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let avail_h = ui.available_height().max(180.0);
                ui.add_sized(
                    [ui.available_width(), avail_h],
                    egui::TextEdit::multiline(&mut self.audit_log_content)
                        .font(egui::TextStyle::Monospace),
                );
            });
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
                            self.status = lang
                                .t(
                                    "Failed to run git config. Make sure Git is installed.",
                                    "Falha ao executar git config. Verifique se o Git está instalado.",
                                )
                                .into();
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
