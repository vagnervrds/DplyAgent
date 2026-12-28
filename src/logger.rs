use anyhow::{Context, Result};
use chrono::Local;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const MAX_LOG_SIZE_BYTES: u64 = 1_048_576; // 1 MB
pub const MAX_ROTATED_FILES: usize = 5;

#[derive(Debug, Clone)]
pub struct AuditLogger {
    log_dir: PathBuf,
    max_size_bytes: u64,
    max_rotated_files: usize,
}

impl AuditLogger {
    pub fn next_to_binary() -> Result<Self> {
        let exe = std::env::current_exe().context("failed to determine executable path")?;
        let base_dir = exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self::in_dir(base_dir.join("log"))
    }

    pub fn in_dir(log_dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&log_dir)
            .with_context(|| format!("failed to create log directory {}", log_dir.display()))?;
        Ok(Self {
            log_dir,
            max_size_bytes: MAX_LOG_SIZE_BYTES,
            max_rotated_files: MAX_ROTATED_FILES,
        })
    }

    #[cfg(test)]
    pub fn with_limits(log_dir: PathBuf, max_size_bytes: u64, max_rotated_files: usize) -> Result<Self> {
        fs::create_dir_all(&log_dir)?;
        Ok(Self {
            log_dir,
            max_size_bytes,
            max_rotated_files,
        })
    }

    pub fn active_log_path(&self) -> PathBuf {
        self.log_dir.join("log.log")
    }

    pub fn log(&self, category: &str, message: &str) -> Result<()> {
        let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let safe_message = sanitize_log_line(message);
        let line = format!("[{timestamp}] [{category}] {safe_message}\n");

        self.rotate_if_needed(line.len() as u64)?;

        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.active_log_path())
            .context("failed to open active log file")?;
        file.write_all(line.as_bytes())
            .context("failed to write to active log file")?;
        Ok(())
    }

    fn rotate_if_needed(&self, incoming_bytes: u64) -> Result<()> {
        let active = self.active_log_path();
        if !active.exists() {
            return Ok(());
        }
        let size = fs::metadata(&active)?.len();
        if size + incoming_bytes < self.max_size_bytes {
            return Ok(());
        }

        let rotated_name = format!(
            "log_{}.log",
            Local::now().format("%Y-%m-%d_%H-%M-%S-%3f")
        );
        let mut rotated_path = self.log_dir.join(&rotated_name);
        // Handle sub-millisecond collisions cleanly.
        let mut counter = 1u32;
        while rotated_path.exists() {
            rotated_path = self.log_dir.join(format!(
                "log_{}_{}.log",
                Local::now().format("%Y-%m-%d_%H-%M-%S-%3f"),
                counter
            ));
            counter += 1;
        }

        fs::rename(&active, &rotated_path).with_context(|| {
            format!(
                "failed to rotate log file {} -> {}",
                active.display(),
                rotated_path.display()
            )
        })?;

        self.prune_old_logs()?;
        Ok(())
    }

    fn prune_old_logs(&self) -> Result<()> {
        let mut rotated: Vec<PathBuf> = fs::read_dir(&self.log_dir)?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .map(|name| name.starts_with("log_") && name.ends_with(".log"))
                    .unwrap_or(false)
            })
            .collect();

        // Lexicographical sort matches chronological order for YYYY-MM-DD_HH-mm-ss-SSS.
        rotated.sort();

        if rotated.len() > self.max_rotated_files {
            let excess = rotated.len() - self.max_rotated_files;
            for old in &rotated[..excess] {
                let _ = fs::remove_file(old);
            }
        }
        Ok(())
    }
}

pub fn sanitize_log_line(input: &str) -> String {
    if input.contains("PRIVATE KEY-----") {
        return "[REDACTED_PRIVATE_KEY]".to_string();
    }

    let mut out = String::with_capacity(input.len());
    for token in input.split_inclusive(char::is_whitespace) {
        let trimmed = token.trim_end();
        let trailing = &token[trimmed.len()..];
        let lower = trimmed.to_ascii_lowercase();

        if let Some(eq_idx) = trimmed.find('=') {
            let key = &lower[..eq_idx];
            if key.contains("password")
                || key.contains("passwd")
                || key.contains("passphrase")
                || key.contains("secret")
                || key.contains("token")
                || key.contains("api_key")
            {
                out.push_str(&trimmed[..=eq_idx]);
                out.push_str("[REDACTED]");
                out.push_str(trailing);
                continue;
            }
        }

        out.push_str(token);
    }

    // Also redact "Bearer <token>" patterns.
    if let Some(idx) = out.to_ascii_lowercase().find("bearer ") {
        let start = idx + "bearer ".len();
        let end = out[start..]
            .find(char::is_whitespace)
            .map(|rel| start + rel)
            .unwrap_or(out.len());
        out.replace_range(start..end, "[REDACTED]");
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tempfile::tempdir;

    #[test]
    fn rotates_and_keeps_last_five_files() {
        let dir = tempdir().unwrap();
        let logger = AuditLogger::with_limits(dir.path().to_path_buf(), 80, 5).unwrap();

        for i in 0..15 {
            logger
                .log("TEST", &format!("event number {i:02} with some padding text"))
                .unwrap();
        }

        assert!(logger.active_log_path().exists());

        let rotated_count = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                let name = e.file_name();
                let s = name.to_string_lossy();
                s.starts_with("log_") && s.ends_with(".log")
            })
            .count();

        assert_eq!(rotated_count, 5);
    }

    #[test]
    fn security_sanitizes_secrets_before_writing_logs() {
        let dir = tempdir().unwrap();
        let logger = AuditLogger::in_dir(dir.path().to_path_buf()).unwrap();

        logger
            .log("EXEC", "export DB_PASSWORD=super_secret_123 && curl -H 'Authorization: Bearer eyJhbGciOiJIUzI1NiJ9'")
            .unwrap();
        logger
            .log("SSH", "-----BEGIN OPENSSH PRIVATE KEY----- secret_key_body")
            .unwrap();

        let content = fs::read_to_string(logger.active_log_path()).unwrap();
        assert!(!content.contains("super_secret_123"));
        assert!(!content.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!content.contains("secret_key_body"));
        assert!(content.contains("DB_PASSWORD=[REDACTED]"));
        assert!(content.contains("Bearer [REDACTED]"));
        assert!(content.contains("[REDACTED_PRIVATE_KEY]"));
    }

    #[test]
    fn perf_exact_1mb_rotation_and_throughput() {
        let dir = tempdir().unwrap();
        let logger = AuditLogger::in_dir(dir.path().to_path_buf()).unwrap();
        let payload = "x".repeat(4096);

        let start = Instant::now();
        // ~1.4 MB total -> triggers at least 1 real 1MB rotation.
        for i in 0..350 {
            logger.log("PERF", &format!("{i:04}:{payload}")).unwrap();
        }
        let elapsed = start.elapsed();

        assert!(
            elapsed.as_secs() < 5,
            "writing 1.4MB of logs took too long: {elapsed:?}"
        );

        let rotated_count = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                let s = e.file_name().to_string_lossy().to_string();
                s.starts_with("log_") && s.ends_with(".log")
            })
            .count();
        assert!(rotated_count >= 1 && rotated_count <= MAX_ROTATED_FILES);
    }
}
