use crate::models::{App, AuthType, DeployRecord, NewApp, NewServer, Server, UpdateApp, UpdateServer};
use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use directories::ProjectDirs;
use rusqlite::{Connection, OptionalExtension, params};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn default_path() -> Result<PathBuf> {
        let proj = ProjectDirs::from("com", "dplyagent", "dplyagent")
            .ok_or_else(|| anyhow!("could not determine OS application data directory"))?;
        let dir = proj.data_local_dir();
        fs::create_dir_all(dir)
            .with_context(|| format!("failed to create data directory {}", dir.display()))?;
        Ok(dir.join("dply.db"))
    }

    pub fn open_default() -> Result<Self> {
        let path = Self::default_path()?;
        Self::open(&path)
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create directory {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open SQLite database at {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .context("failed to enable SQLite WAL mode")?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .context("failed to enable SQLite foreign_keys")?;
        conn.pragma_update(None, "busy_timeout", 5000_i64)
            .context("failed to set SQLite busy_timeout")?;

        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS servers (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                alias           TEXT NOT NULL UNIQUE,
                host            TEXT NOT NULL,
                port            INTEGER NOT NULL DEFAULT 22,
                username        TEXT NOT NULL,
                auth_type       TEXT NOT NULL,
                key_path        TEXT,
                credential_key  TEXT,
                created_at      TEXT NOT NULL,
                updated_at      TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS apps (
                id                  INTEGER PRIMARY KEY AUTOINCREMENT,
                name                TEXT NOT NULL UNIQUE,
                server_id           INTEGER NOT NULL REFERENCES servers(id) ON DELETE RESTRICT,
                local_path          TEXT NOT NULL,
                remote_path         TEXT NOT NULL,
                deploy_method       TEXT NOT NULL DEFAULT 'sftp',
                pre_deploy_local    TEXT,
                pre_deploy_remote   TEXT,
                post_deploy_remote  TEXT,
                post_deploy_local   TEXT,
                log_command         TEXT,
                created_at          TEXT NOT NULL,
                updated_at          TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS deploy_history (
                id              INTEGER PRIMARY KEY AUTOINCREMENT,
                app_id          INTEGER NOT NULL REFERENCES apps(id) ON DELETE CASCADE,
                status          TEXT NOT NULL,
                started_at      TEXT NOT NULL,
                finished_at     TEXT,
                summary         TEXT
            );
            "#,
        )?;
        Ok(())
    }

    fn now_iso() -> String {
        Utc::now().to_rfc3339()
    }

    // --- Servers ---

    pub fn add_server(&self, input: &NewServer) -> Result<Server> {
        let now = Self::now_iso();
        self.conn
            .execute(
                r#"
                INSERT INTO servers (alias, host, port, username, auth_type, key_path, credential_key, created_at, updated_at)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                "#,
                params![
                    input.alias,
                    input.host,
                    input.port as i64,
                    input.username,
                    input.auth_type.as_str(),
                    input.key_path,
                    input.credential_key,
                    now,
                    now
                ],
            )
            .with_context(|| format!("failed to insert server '{}'", input.alias))?;
        self.get_server_by_alias(&input.alias)?
            .ok_or_else(|| anyhow!("server '{}' not found after insert", input.alias))
    }

    pub fn get_server_by_alias(&self, alias: &str) -> Result<Option<Server>> {
        self.conn
            .query_row(
                r#"
                SELECT id, alias, host, port, username, auth_type, key_path, credential_key, created_at, updated_at
                FROM servers
                WHERE alias = ?1
                "#,
                params![alias],
                Self::map_server,
            )
            .optional()
            .context("failed to query server by alias")
    }

    pub fn list_servers(&self) -> Result<Vec<Server>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, alias, host, port, username, auth_type, key_path, credential_key, created_at, updated_at
            FROM servers
            ORDER BY alias ASC
            "#,
        )?;
        let rows = stmt.query_map([], Self::map_server)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn update_server(&self, alias: &str, patch: &UpdateServer) -> Result<Server> {
        let existing = self
            .get_server_by_alias(alias)?
            .ok_or_else(|| anyhow!("server '{alias}' not found"))?;

        let new_alias = patch
            .alias
            .as_deref()
            .map(str::trim)
            .unwrap_or(existing.alias.as_str())
            .to_string();
        if new_alias.is_empty() {
            return Err(anyhow!("server alias cannot be empty"));
        }

        let host = patch.host.clone().unwrap_or(existing.host);
        let port = patch.port.unwrap_or(existing.port);
        let username = patch.username.clone().unwrap_or(existing.username);
        let auth_type = patch.auth_type.unwrap_or(existing.auth_type);
        let key_path = patch.key_path.clone().unwrap_or(existing.key_path);
        let credential_key = patch
            .credential_key
            .clone()
            .unwrap_or(existing.credential_key);
        let now = Self::now_iso();

        self.conn
            .execute(
                r#"
                UPDATE servers
                SET alias = ?1, host = ?2, port = ?3, username = ?4, auth_type = ?5, key_path = ?6, credential_key = ?7, updated_at = ?8
                WHERE id = ?9
                "#,
                params![
                    new_alias,
                    host,
                    port as i64,
                    username,
                    auth_type.as_str(),
                    key_path,
                    credential_key,
                    now,
                    existing.id
                ],
            )
            .with_context(|| format!("failed to update server '{alias}'"))?;

        self.get_server_by_alias(&new_alias)?
            .ok_or_else(|| anyhow!("server '{new_alias}' not found after update"))
    }

    pub fn remove_server(&self, alias: &str) -> Result<Option<Server>> {
        let existing = self.get_server_by_alias(alias)?;
        let Some(server) = existing else {
            return Ok(None);
        };
        self.conn
            .execute("DELETE FROM servers WHERE alias = ?1", params![alias])
            .with_context(|| {
                format!(
                    "failed to remove server '{alias}' (ensure no applications are still linked to it)"
                )
            })?;
        Ok(Some(server))
    }

    /// Removes a server along with all applications (and deploy history) linked to it.
    pub fn remove_server_cascade(&self, alias: &str) -> Result<Option<(Server, Vec<String>)>> {
        let existing = self.get_server_by_alias(alias)?;
        let Some(server) = existing else {
            return Ok(None);
        };
        let linked_apps = self.list_apps(Some(alias))?;
        let removed_app_names: Vec<String> = linked_apps.into_iter().map(|a| a.name).collect();

        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM apps WHERE server_id = ?1", params![server.id])
            .with_context(|| format!("failed to remove applications linked to server '{alias}'"))?;
        tx.execute("DELETE FROM servers WHERE id = ?1", params![server.id])
            .with_context(|| format!("failed to remove server '{alias}'"))?;
        tx.commit()?;

        Ok(Some((server, removed_app_names)))
    }

    fn map_server(row: &rusqlite::Row<'_>) -> rusqlite::Result<Server> {
        let auth_str: String = row.get(5)?;
        let credential_key: Option<String> = row.get(7)?;
        let has_credential = credential_key.is_some();
        Ok(Server {
            id: row.get(0)?,
            alias: row.get(1)?,
            host: row.get(2)?,
            port: row.get::<_, i64>(3)? as u16,
            username: row.get(4)?,
            auth_type: AuthType::from_db(&auth_str),
            key_path: row.get(6)?,
            credential_key,
            has_credential,
            created_at: row.get(8)?,
            updated_at: row.get(9)?,
        })
    }

    // --- Apps ---

    pub fn add_app(&self, input: &NewApp) -> Result<App> {
        let now = Self::now_iso();
        self.conn
            .execute(
                r#"
                INSERT INTO apps (
                    name, server_id, local_path, remote_path, deploy_method,
                    pre_deploy_local, pre_deploy_remote, post_deploy_remote, post_deploy_local,
                    log_command, created_at, updated_at
                )
                VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                "#,
                params![
                    input.name,
                    input.server_id,
                    input.local_path,
                    input.remote_path,
                    input.deploy_method,
                    input.pre_deploy_local,
                    input.pre_deploy_remote,
                    input.post_deploy_remote,
                    input.post_deploy_local,
                    input.log_command,
                    now,
                    now
                ],
            )
            .with_context(|| format!("failed to insert app '{}'", input.name))?;
        self.get_app_by_name(&input.name)?
            .ok_or_else(|| anyhow!("app '{}' not found after insert", input.name))
    }

    pub fn get_app_by_name(&self, name: &str) -> Result<Option<App>> {
        self.conn
            .query_row(
                r#"
                SELECT
                    a.id, a.name, a.server_id, s.alias,
                    a.local_path, a.remote_path, a.deploy_method,
                    a.pre_deploy_local, a.pre_deploy_remote, a.post_deploy_remote, a.post_deploy_local,
                    a.log_command, a.created_at, a.updated_at
                FROM apps a
                INNER JOIN servers s ON s.id = a.server_id
                WHERE a.name = ?1
                "#,
                params![name],
                Self::map_app,
            )
            .optional()
            .context("failed to query app by name")
    }

    pub fn list_apps(&self, server_alias: Option<&str>) -> Result<Vec<App>> {
        let mut out = Vec::new();
        if let Some(alias) = server_alias {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT
                    a.id, a.name, a.server_id, s.alias,
                    a.local_path, a.remote_path, a.deploy_method,
                    a.pre_deploy_local, a.pre_deploy_remote, a.post_deploy_remote, a.post_deploy_local,
                    a.log_command, a.created_at, a.updated_at
                FROM apps a
                INNER JOIN servers s ON s.id = a.server_id
                WHERE s.alias = ?1
                ORDER BY a.name ASC
                "#,
            )?;
            let rows = stmt.query_map(params![alias], Self::map_app)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                r#"
                SELECT
                    a.id, a.name, a.server_id, s.alias,
                    a.local_path, a.remote_path, a.deploy_method,
                    a.pre_deploy_local, a.pre_deploy_remote, a.post_deploy_remote, a.post_deploy_local,
                    a.log_command, a.created_at, a.updated_at
                FROM apps a
                INNER JOIN servers s ON s.id = a.server_id
                ORDER BY a.name ASC
                "#,
            )?;
            let rows = stmt.query_map([], Self::map_app)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn update_app(&self, name: &str, patch: &UpdateApp) -> Result<App> {
        let existing = self
            .get_app_by_name(name)?
            .ok_or_else(|| anyhow!("app '{name}' not found"))?;

        let server_id = patch.server_id.unwrap_or(existing.server_id);
        let local_path = patch.local_path.clone().unwrap_or(existing.local_path);
        let remote_path = patch.remote_path.clone().unwrap_or(existing.remote_path);
        let deploy_method = patch
            .deploy_method
            .clone()
            .unwrap_or(existing.deploy_method);
        let pre_deploy_local = patch
            .pre_deploy_local
            .clone()
            .unwrap_or(existing.pre_deploy_local);
        let pre_deploy_remote = patch
            .pre_deploy_remote
            .clone()
            .unwrap_or(existing.pre_deploy_remote);
        let post_deploy_remote = patch
            .post_deploy_remote
            .clone()
            .unwrap_or(existing.post_deploy_remote);
        let post_deploy_local = patch
            .post_deploy_local
            .clone()
            .unwrap_or(existing.post_deploy_local);
        let log_command = patch.log_command.clone().unwrap_or(existing.log_command);
        let now = Self::now_iso();

        self.conn.execute(
            r#"
            UPDATE apps
            SET server_id = ?1, local_path = ?2, remote_path = ?3, deploy_method = ?4,
                pre_deploy_local = ?5, pre_deploy_remote = ?6, post_deploy_remote = ?7, post_deploy_local = ?8,
                log_command = ?9, updated_at = ?10
            WHERE name = ?11
            "#,
            params![
                server_id,
                local_path,
                remote_path,
                deploy_method,
                pre_deploy_local,
                pre_deploy_remote,
                post_deploy_remote,
                post_deploy_local,
                log_command,
                now,
                name
            ],
        )?;

        self.get_app_by_name(name)?
            .ok_or_else(|| anyhow!("app '{name}' not found after update"))
    }

    pub fn remove_app(&self, name: &str) -> Result<bool> {
        let affected = self
            .conn
            .execute("DELETE FROM apps WHERE name = ?1", params![name])?;
        Ok(affected > 0)
    }

    fn map_app(row: &rusqlite::Row<'_>) -> rusqlite::Result<App> {
        Ok(App {
            id: row.get(0)?,
            name: row.get(1)?,
            server_id: row.get(2)?,
            server_alias: row.get(3)?,
            local_path: row.get(4)?,
            remote_path: row.get(5)?,
            deploy_method: row.get(6)?,
            pre_deploy_local: row.get(7)?,
            pre_deploy_remote: row.get(8)?,
            post_deploy_remote: row.get(9)?,
            post_deploy_local: row.get(10)?,
            log_command: row.get(11)?,
            created_at: row.get(12)?,
            updated_at: row.get(13)?,
        })
    }

    // --- Deploy History ---

    pub fn start_deploy(&self, app_id: i64) -> Result<i64> {
        let now = Self::now_iso();
        self.conn.execute(
            r#"
            INSERT INTO deploy_history (app_id, status, started_at)
            VALUES (?1, 'running', ?2)
            "#,
            params![app_id, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn finish_deploy(&self, deploy_id: i64, status: &str, summary: &str) -> Result<()> {
        let now = Self::now_iso();
        self.conn.execute(
            r#"
            UPDATE deploy_history
            SET status = ?1, finished_at = ?2, summary = ?3
            WHERE id = ?4
            "#,
            params![status, now, summary, deploy_id],
        )?;
        Ok(())
    }

    pub fn list_deploy_history(&self, app_id: i64, limit: usize) -> Result<Vec<DeployRecord>> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, app_id, status, started_at, finished_at, summary
            FROM deploy_history
            WHERE app_id = ?1
            ORDER BY id DESC
            LIMIT ?2
            "#,
        )?;
        let rows = stmt.query_map(params![app_id, limit as i64], |row| {
            Ok(DeployRecord {
                id: row.get(0)?,
                app_id: row.get(1)?,
                status: row.get(2)?,
                started_at: row.get(3)?,
                finished_at: row.get(4)?,
                summary: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn server_and_app_crud_with_wal() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();

        let srv = db
            .add_server(&NewServer {
                alias: "prod".into(),
                host: "10.0.0.1".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::SshKey,
                key_path: Some("~/.ssh/id_ed25519".into()),
                credential_key: None,
            })
            .unwrap();
        assert_eq!(srv.alias, "prod");

        let app = db
            .add_app(&NewApp {
                name: "api".into(),
                server_id: srv.id,
                local_path: "./dist".into(),
                remote_path: "/var/www/api".into(),
                deploy_method: "sftp".into(),
                pre_deploy_local: Some("npm run build".into()),
                pre_deploy_remote: None,
                post_deploy_remote: Some("systemctl restart api".into()),
                post_deploy_local: None,
                log_command: Some("journalctl -u api -n 100".into()),
            })
            .unwrap();
        assert_eq!(app.server_alias, "prod");
        assert_eq!(app.pre_deploy_local.as_deref(), Some("npm run build"));

        // Foreign key prevents deleting server while app is linked.
        assert!(db.remove_server("prod").is_err());

        // Edit app
        let updated = db
            .update_app(
                "api",
                &UpdateApp {
                    post_deploy_local: Some(Some("echo done".into())),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.post_deploy_local.as_deref(), Some("echo done"));

        // Remove app, then server
        assert!(db.remove_app("api").unwrap());
        assert!(db.remove_server("prod").unwrap().is_some());
    }

    #[test]
    fn remove_server_cascade_deletes_linked_apps_and_history() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("cascade.db")).unwrap();

        let srv = db
            .add_server(&NewServer {
                alias: "vps_google_e2m".into(),
                host: "10.0.0.9".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::None,
                key_path: None,
                credential_key: None,
            })
            .unwrap();
        let app = db
            .add_app(&NewApp {
                name: "web".into(),
                server_id: srv.id,
                local_path: "./web".into(),
                remote_path: "/var/www/web".into(),
                deploy_method: "sftp".into(),
                pre_deploy_local: None,
                pre_deploy_remote: None,
                post_deploy_remote: None,
                post_deploy_local: None,
                log_command: None,
            })
            .unwrap();
        let deploy_id = db.start_deploy(app.id).unwrap();
        db.finish_deploy(deploy_id, "ok", "done").unwrap();

        // Standard remove still blocks while apps are linked.
        assert!(db.remove_server("vps_google_e2m").is_err());

        // Cascade remove deletes linked apps, deploy history, and the server.
        let removed = db.remove_server_cascade("vps_google_e2m").unwrap().unwrap();
        assert_eq!(removed.0.alias, "vps_google_e2m");
        assert_eq!(removed.1, vec!["web".to_string()]);
        assert!(db.get_server_by_alias("vps_google_e2m").unwrap().is_none());
        assert!(db.list_apps(None).unwrap().is_empty());
    }

    #[test]
    fn rename_server_updates_alias_and_linked_apps() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("rename.db")).unwrap();

        let srv = db
            .add_server(&NewServer {
                alias: "old-name".into(),
                host: "10.0.0.1".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::None,
                key_path: None,
                credential_key: None,
            })
            .unwrap();
        db.add_server(&NewServer {
            alias: "taken".into(),
            host: "10.0.0.2".into(),
            port: 22,
            username: "deploy".into(),
            auth_type: AuthType::None,
            key_path: None,
            credential_key: None,
        })
        .unwrap();
        db.add_app(&NewApp {
            name: "api".into(),
            server_id: srv.id,
            local_path: "./dist".into(),
            remote_path: "/var/www/api".into(),
            deploy_method: "sftp".into(),
            pre_deploy_local: None,
            pre_deploy_remote: None,
            post_deploy_remote: None,
            post_deploy_local: None,
            log_command: None,
        })
        .unwrap();

        // Empty alias is rejected.
        assert!(db
            .update_server(
                "old-name",
                &UpdateServer {
                    alias: Some("   ".into()),
                    ..Default::default()
                },
            )
            .is_err());

        // Duplicate alias is rejected.
        assert!(db
            .update_server(
                "old-name",
                &UpdateServer {
                    alias: Some("taken".into()),
                    ..Default::default()
                },
            )
            .is_err());

        // Valid rename updates server and linked apps.
        let renamed = db
            .update_server(
                "old-name",
                &UpdateServer {
                    alias: Some("new-name".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(renamed.alias, "new-name");
        assert!(db.get_server_by_alias("old-name").unwrap().is_none());
        let app = db.get_app_by_name("api").unwrap().unwrap();
        assert_eq!(app.server_alias, "new-name");
    }

    #[test]
    fn security_server_json_never_leaks_credential_key() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("sec.db")).unwrap();

        let srv = db
            .add_server(&NewServer {
                alias: "prod-secret".into(),
                host: "10.0.0.2".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::Password,
                key_path: None,
                credential_key: Some("server:prod-secret".into()),
            })
            .unwrap();

        let json = serde_json::to_string(&srv).unwrap();
        assert!(!json.contains("credential_key"));
        assert!(!json.contains("server:prod-secret"));
        assert!(json.contains("\"has_credential\":true"));
    }

    #[test]
    fn security_sql_injection_inputs_are_parameterized() {
        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("sqli.db")).unwrap();

        let malicious_alias = "prod'; DROP TABLE servers; --";
        let srv = db
            .add_server(&NewServer {
                alias: malicious_alias.into(),
                host: "127.0.0.1".into(),
                port: 22,
                username: "admin' OR '1'='1".into(),
                auth_type: AuthType::None,
                key_path: None,
                credential_key: None,
            })
            .unwrap();

        assert_eq!(srv.alias, malicious_alias);
        let list = db.list_servers().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].alias, malicious_alias);
    }

    #[test]
    fn perf_wal_mode_enabled_and_handles_concurrent_access() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("wal.db");
        let db = Database::open(&db_path).unwrap();

        let mode: String = db
            .conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");

        // Simulate GUI + CLI reading/writing concurrently across 4 threads.
        let mut handles = Vec::new();
        for t in 0..4 {
            let path = db_path.clone();
            handles.push(std::thread::spawn(move || {
                let conn = Database::open(&path).unwrap();
                for i in 0..25 {
                    let alias = format!("srv-t{t}-{i}");
                    conn.add_server(&NewServer {
                        alias,
                        host: "10.0.0.10".into(),
                        port: 22,
                        username: "deploy".into(),
                        auth_type: AuthType::None,
                        key_path: None,
                        credential_key: None,
                    })
                    .unwrap();
                    let _ = conn.list_servers().unwrap();
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        assert_eq!(db.list_servers().unwrap().len(), 100);
    }

    #[test]
    fn perf_bulk_insert_and_query_200_apps() {
        use std::time::Instant;

        let dir = tempdir().unwrap();
        let db = Database::open(&dir.path().join("perf.db")).unwrap();

        let srv = db
            .add_server(&NewServer {
                alias: "main".into(),
                host: "10.0.0.1".into(),
                port: 22,
                username: "deploy".into(),
                auth_type: AuthType::None,
                key_path: None,
                credential_key: None,
            })
            .unwrap();

        let start = Instant::now();
        for i in 0..200 {
            db.add_app(&NewApp {
                name: format!("app-{i:03}"),
                server_id: srv.id,
                local_path: format!("./apps/app-{i:03}"),
                remote_path: format!("/srv/app-{i:03}"),
                deploy_method: "sftp".into(),
                pre_deploy_local: Some("npm run build".into()),
                pre_deploy_remote: None,
                post_deploy_remote: Some("systemctl restart app".into()),
                post_deploy_local: None,
                log_command: Some("journalctl -u app".into()),
            })
            .unwrap();
        }
        let listed = db.list_apps(Some("main")).unwrap();
        let elapsed = start.elapsed();

        assert_eq!(listed.len(), 200);
        assert!(
            elapsed.as_secs() < 5,
            "bulk insert + query of 200 apps took too long: {elapsed:?}"
        );
    }
}
