#[cfg(target_os = "macos")]
use std::process::Command;

/// Opens the OS native terminal emulator and runs `<exe> ssh <alias>`.
/// Returns the name of the terminal that was launched on success.
pub fn open_ssh_terminal(exe: &str, alias: &str) -> Result<String, String> {
    #[cfg(windows)]
    {
        open_windows_terminal(exe, alias)
    }

    #[cfg(target_os = "macos")]
    {
        open_macos_terminal(exe, alias)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        open_linux_terminal(exe, alias)
    }
}

#[cfg(unix)]
fn posix_shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(windows)]
fn open_windows_terminal(exe: &str, alias: &str) -> Result<String, String> {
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
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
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
        Ok("cmd.exe".to_string())
    } else {
        Err(format!("ShellExecuteW failed with code {code}"))
    }
}

#[cfg(any(target_os = "macos", all(unix, test)))]
fn build_macos_applescript(exe: &str, alias: &str) -> String {
    let shell_cmd = format!(
        "{} ssh {}; code=$?; if [ $code -ne 0 ]; then printf '\\n[dply exited with code %d] Press Enter to close...' $code; read -r _; fi",
        posix_shell_quote(exe),
        posix_shell_quote(alias),
    );
    let escaped = shell_cmd.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "tell application \"Terminal\"\n    activate\n    do script \"{escaped}\"\nend tell"
    )
}

#[cfg(target_os = "macos")]
fn open_macos_terminal(exe: &str, alias: &str) -> Result<String, String> {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let script = build_macos_applescript(exe, alias);
    let osa_err = match Command::new("osascript").args(["-e", &script]).output() {
        Ok(out) if out.status.success() => return Ok("Terminal".to_string()),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            format!("osascript exited with {}: {stderr}", out.status)
        }
        Err(e) => format!("failed to execute osascript: {e}"),
    };

    // Fallback when Automation permission for Terminal.app is unavailable/denied:
    // create a self-deleting temporary `.command` script and launch it with `open -a Terminal`.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let script_path = std::env::temp_dir().join(format!(
        "dply-ssh-{}-{nanos}.command",
        std::process::id()
    ));
    let content = format!(
        "#!/bin/sh\nrm -f \"$0\"\n{} ssh {}\ncode=$?\nif [ \"$code\" -ne 0 ]; then\n  printf '\\n[dply exited with code %d] Press Enter to close...' \"$code\"\n  read -r _\nfi\n",
        posix_shell_quote(exe),
        posix_shell_quote(alias),
    );
    if let Err(e) = std::fs::write(&script_path, content) {
        return Err(format!(
            "{osa_err}; fallback script write failed: {e}"
        ));
    }
    if let Err(e) = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)) {
        let _ = std::fs::remove_file(&script_path);
        return Err(format!(
            "{osa_err}; fallback script chmod failed: {e}"
        ));
    }

    match Command::new("open")
        .args(["-a", "Terminal", &script_path.to_string_lossy()])
        .output()
    {
        Ok(out) if out.status.success() => Ok("Terminal".to_string()),
        Ok(out) => {
            let _ = std::fs::remove_file(&script_path);
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(format!(
                "{osa_err}; fallback `open -a Terminal` failed ({}): {stderr}",
                out.status
            ))
        }
        Err(e) => {
            let _ = std::fs::remove_file(&script_path);
            Err(format!("{osa_err}; fallback `open -a Terminal` error: {e}"))
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod linux {
    use super::posix_shell_quote;
    use std::collections::HashSet;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const SHELL_WRAPPER: &str =
        "\"$1\" ssh \"$2\"; code=$?; if [ \"$code\" -ne 0 ]; then printf '\\n[dply exited with code %d] Press Enter to close...' \"$code\"; read -r _; fi";

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TerminalCandidate {
        pub program: PathBuf,
        pub display_name: String,
        pub prefix_args: Vec<String>,
        pub single_string_cmd: bool,
    }

    pub fn open_linux_terminal(exe: &str, alias: &str) -> Result<String, String> {
        let candidates = discover_linux_terminals();
        if candidates.is_empty() {
            return Err(
                "No supported Linux terminal emulator found in PATH. Set $TERMINAL or install a terminal (e.g. ptyxis, gnome-terminal, konsole, alacritty, kitty, xfce4-terminal, xterm)."
                    .to_string(),
            );
        }

        let mut errors = Vec::new();
        for cand in candidates {
            let mut cmd = build_linux_command(&cand, exe, alias);
            match cmd.spawn() {
                Ok(_) => return Ok(cand.display_name),
                Err(e) => errors.push(format!("{}: {e}", cand.display_name)),
            }
        }

        Err(format!(
            "Failed to launch any detected Linux terminal ({})",
            errors.join("; ")
        ))
    }

    pub fn build_linux_command(cand: &TerminalCandidate, exe: &str, alias: &str) -> Command {
        let mut cmd = Command::new(&cand.program);
        cmd.args(&cand.prefix_args);
        if cand.single_string_cmd {
            let inner = format!(
                "{} ssh {}; code=$?; if [ $code -ne 0 ]; then printf '\\n[dply exited with code %d] Press Enter to close...' $code; read -r _; fi",
                posix_shell_quote(exe),
                posix_shell_quote(alias),
            );
            cmd.arg(format!("sh -c {}", posix_shell_quote(&inner)));
        } else {
            cmd.args(["sh", "-c", SHELL_WRAPPER, "_", exe, alias]);
        }
        cmd
    }

    fn is_executable_file(path: &Path) -> bool {
        match std::fs::metadata(path) {
            Ok(meta) => meta.is_file() && (meta.permissions().mode() & 0o111 != 0),
            Err(_) => false,
        }
    }

    pub fn find_in_path(bin: &str) -> Option<PathBuf> {
        let trimmed = bin.trim();
        if trimmed.is_empty() {
            return None;
        }
        let p = Path::new(trimmed);
        if trimmed.contains('/') {
            return is_executable_file(p).then(|| p.to_path_buf());
        }
        let path_var = std::env::var_os("PATH")?;
        for dir in std::env::split_paths(&path_var) {
            let full = dir.join(trimmed);
            if is_executable_file(&full) {
                return Some(full);
            }
        }
        None
    }

    pub fn known_exec_spec(bin_name: &str) -> Option<(&'static [&'static str], bool)> {
        match bin_name.to_ascii_lowercase().as_str() {
            "xdg-terminal-exec"
            | "ptyxis"
            | "kgx"
            | "gnome-terminal"
            | "kitty"
            | "foot" => Some((&["--"], false)),
            "wezterm" => Some((&["start", "--"], false)),
            "xfce4-terminal" | "terminator" | "mate-terminal" => Some((&["-x"], false)),
            "tilix" => Some((&["-e"], true)),
            "alacritty"
            | "konsole"
            | "ghostty"
            | "x-terminal-emulator"
            | "cosmic-term"
            | "lxterminal"
            | "qterminal"
            | "urxvt"
            | "xterm" => Some((&["-e"], false)),
            _ => None,
        }
    }

    fn candidate_from_bin(
        bin: &str,
        extra_args: Vec<String>,
        fallback_exec_arg: Option<&str>,
    ) -> Option<TerminalCandidate> {
        let program = find_in_path(bin)?;
        let display_name = program
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(bin)
            .to_string();

        let (mut prefix_args, single_string_cmd) = if !extra_args.is_empty()
            && extra_args
                .last()
                .is_some_and(|a| matches!(a.as_str(), "-e" | "-x" | "--"))
        {
            (extra_args, false)
        } else if let Some((flags, single)) = known_exec_spec(&display_name) {
            let mut args = extra_args;
            args.extend(flags.iter().map(|s| (*s).to_string()));
            (args, single)
        } else {
            let mut args = extra_args;
            let flag = fallback_exec_arg
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("-e");
            args.push(flag.to_string());
            (args, false)
        };

        // Avoid duplicate `--` or `start` if caller already provided them.
        if prefix_args.len() >= 2 && prefix_args[prefix_args.len() - 1] == prefix_args[prefix_args.len() - 2] {
            prefix_args.pop();
        }

        Some(TerminalCandidate {
            program,
            display_name,
            prefix_args,
            single_string_cmd,
        })
    }

    fn push_unique(
        out: &mut Vec<TerminalCandidate>,
        seen: &mut HashSet<PathBuf>,
        cand: Option<TerminalCandidate>,
    ) {
        if let Some(c) = cand {
            let key = std::fs::canonicalize(&c.program).unwrap_or_else(|_| c.program.clone());
            if seen.insert(key) {
                out.push(c);
            }
        }
    }

    fn parse_gsettings_string(raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        let unquoted = trimmed
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or(trimmed)
            .trim();
        if unquoted.is_empty() {
            None
        } else {
            Some(unquoted.to_string())
        }
    }

    fn detect_gnome_gsettings_terminal() -> Option<TerminalCandidate> {
        let exec_out = Command::new("gsettings")
            .args([
                "get",
                "org.gnome.desktop.default-applications.terminal",
                "exec",
            ])
            .output()
            .ok()?;
        if !exec_out.status.success() {
            return None;
        }
        let exec_bin = parse_gsettings_string(&String::from_utf8_lossy(&exec_out.stdout))?;
        let exec_arg = Command::new("gsettings")
            .args([
                "get",
                "org.gnome.desktop.default-applications.terminal",
                "exec-arg",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| parse_gsettings_string(&String::from_utf8_lossy(&o.stdout)));

        candidate_from_bin(&exec_bin, Vec::new(), exec_arg.as_deref())
    }

    fn parse_kdeglobals_terminal(content: &str) -> Option<String> {
        let mut in_general = false;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                in_general = trimmed.eq_ignore_ascii_case("[General]");
                continue;
            }
            if in_general {
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("TerminalApplication") {
                        let val = v.trim();
                        if !val.is_empty() {
                            return Some(val.to_string());
                        }
                    }
                }
            }
        }
        None
    }

    fn detect_kde_terminal() -> Option<TerminalCandidate> {
        let config_dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        let content = std::fs::read_to_string(config_dir.join("kdeglobals")).ok()?;
        let bin = parse_kdeglobals_terminal(&content)?;
        candidate_from_bin(&bin, Vec::new(), None)
    }

    fn desktop_preferred_terminals(desktop: &str) -> Vec<&'static str> {
        let upper = desktop.to_ascii_uppercase();
        let mut list = Vec::new();
        if upper.contains("GNOME") {
            list.extend(["ptyxis", "kgx", "gnome-terminal"]);
        }
        if upper.contains("KDE") {
            list.push("konsole");
        }
        if upper.contains("XFCE") {
            list.push("xfce4-terminal");
        }
        if upper.contains("COSMIC") {
            list.push("cosmic-term");
        }
        if upper.contains("MATE") {
            list.push("mate-terminal");
        }
        if upper.contains("LXQT") {
            list.push("qterminal");
        }
        if upper.contains("LXDE") {
            list.push("lxterminal");
        }
        list
    }

    pub fn discover_linux_terminals() -> Vec<TerminalCandidate> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();

        // 1. Explicit $TERMINAL environment variable.
        if let Ok(term_env) = std::env::var("TERMINAL") {
            let mut parts = term_env.split_whitespace();
            if let Some(bin) = parts.next() {
                let extra: Vec<String> = parts.map(ToString::to_string).collect();
                push_unique(&mut out, &mut seen, candidate_from_bin(bin, extra, None));
            }
        }

        // 2. Freedesktop XDG terminal launcher if installed.
        push_unique(
            &mut out,
            &mut seen,
            candidate_from_bin("xdg-terminal-exec", Vec::new(), None),
        );

        // 3. Desktop-environment configured default terminal.
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        if desktop.to_ascii_uppercase().contains("KDE") {
            push_unique(&mut out, &mut seen, detect_kde_terminal());
        } else {
            push_unique(&mut out, &mut seen, detect_gnome_gsettings_terminal());
        }

        // 4. Desktop-environment native terminals.
        for bin in desktop_preferred_terminals(&desktop) {
            push_unique(
                &mut out,
                &mut seen,
                candidate_from_bin(bin, Vec::new(), None),
            );
        }

        // 5. Debian/Ubuntu alternatives symlink.
        push_unique(
            &mut out,
            &mut seen,
            candidate_from_bin("x-terminal-emulator", Vec::new(), None),
        );

        // 6. Common Linux terminal emulators fallback list.
        const FALLBACKS: &[&str] = &[
            "ptyxis",
            "kgx",
            "gnome-terminal",
            "konsole",
            "xfce4-terminal",
            "alacritty",
            "kitty",
            "ghostty",
            "wezterm",
            "foot",
            "cosmic-term",
            "terminator",
            "mate-terminal",
            "tilix",
            "lxterminal",
            "qterminal",
            "urxvt",
            "xterm",
        ];
        for bin in FALLBACKS {
            push_unique(
                &mut out,
                &mut seen,
                candidate_from_bin(bin, Vec::new(), None),
            );
        }

        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_gsettings_values() {
            assert_eq!(
                parse_gsettings_string("'xdg-terminal-exec'\n"),
                Some("xdg-terminal-exec".to_string())
            );
            assert_eq!(parse_gsettings_string("'--'\n"), Some("--".to_string()));
            assert_eq!(parse_gsettings_string("''\n"), None);
        }

        #[test]
        fn parses_kdeglobals_terminal_application() {
            let sample = r#"
[ColorEffects:Disabled]
Color=56,56,56

[General]
TerminalApplication=alacritty

[Icons]
Theme=breeze
"#;
            assert_eq!(
                parse_kdeglobals_terminal(sample),
                Some("alacritty".to_string())
            );
        }

        #[test]
        fn maps_known_terminal_exec_flags() {
            assert_eq!(known_exec_spec("ptyxis"), Some((&["--"][..], false)));
            assert_eq!(
                known_exec_spec("wezterm"),
                Some((&["start", "--"][..], false))
            );
            assert_eq!(
                known_exec_spec("xfce4-terminal"),
                Some((&["-x"][..], false))
            );
            assert_eq!(known_exec_spec("alacritty"), Some((&["-e"][..], false)));
            assert_eq!(known_exec_spec("tilix"), Some((&["-e"][..], true)));
        }

        #[test]
        fn builds_argv_command_without_shell_injection() {
            let cand = TerminalCandidate {
                program: PathBuf::from("/usr/bin/ptyxis"),
                display_name: "ptyxis".to_string(),
                prefix_args: vec!["--".to_string()],
                single_string_cmd: false,
            };
            let cmd = build_linux_command(&cand, "/opt/my app/dply", "prod-01");
            let args: Vec<String> = cmd
                .get_args()
                .map(|a| a.to_string_lossy().to_string())
                .collect();
            assert_eq!(args[0], "--");
            assert_eq!(args[1], "sh");
            assert_eq!(args[2], "-c");
            assert_eq!(args[4], "_");
            assert_eq!(args[5], "/opt/my app/dply");
            assert_eq!(args[6], "prod-01");
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
use linux::open_linux_terminal;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn posix_shell_quote_handles_spaces_and_quotes() {
        assert_eq!(posix_shell_quote("simple"), "'simple'");
        assert_eq!(
            posix_shell_quote("/Applications/Dply's App/dply"),
            "'/Applications/Dply'\\''s App/dply'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn macos_applescript_activates_and_escapes_quotes() {
        let script = build_macos_applescript("/Applications/My App/dply", "prod-1");
        assert!(script.contains("tell application \"Terminal\""));
        assert!(script.contains("activate"));
        assert!(script.contains("'/Applications/My App/dply' ssh 'prod-1'"));
    }
}
