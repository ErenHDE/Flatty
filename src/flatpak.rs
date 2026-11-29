use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::oneshot;

const FLATHUB_REPO_URL: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";
const MAX_CAPTURE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    User,
    System,
}

impl Scope {
    pub fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::User => Self::System,
            Self::System => Self::User,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpProgress {
    pub line: String,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub title: String,
    pub url: String,
    pub scope: Scope,
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permission {
    pub category: String,
    pub value: String,
    pub elevated: bool,
}

pub fn is_valid_app_id(app_id: &str) -> bool {
    !app_id.is_empty()
        && !app_id.starts_with('-')
        && app_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
        && app_id.split('.').all(|segment| !segment.is_empty())
}

pub fn ensure_valid_app_id(app_id: &str) -> crate::Result<()> {
    if is_valid_app_id(app_id) {
        Ok(())
    } else {
        Err(format!("Invalid app id: {app_id:?}").into())
    }
}

pub fn is_valid_remote_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn ensure_valid_remote_name(name: &str) -> crate::Result<()> {
    if is_valid_remote_name(name) {
        Ok(())
    } else {
        Err(format!("Invalid remote name: {name:?}").into())
    }
}

pub async fn is_available() -> bool {
    run_flatpak(&["--version"]).await.is_ok()
}

async fn run_flatpak_os<S: AsRef<OsStr>>(args: &[S]) -> crate::Result<String> {
    let output = Command::new("flatpak")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    if output.status.success() {
        Ok(stdout)
    } else {
        Err(stderr.trim().to_string().into())
    }
}

async fn run_flatpak(args: &[&str]) -> crate::Result<String> {
    run_flatpak_os(args).await
}

async fn run_flatpak_fallback(args: &[&str], fallback_args: &[&str]) -> crate::Result<String> {
    match run_flatpak(args).await {
        Ok(output) => Ok(output),
        Err(first_err) => run_flatpak(fallback_args).await.map_err(|_| first_err),
    }
}

fn clean_progress_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for esc in chars.by_ref() {
                    if esc.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        if !c.is_control() {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn parse_progress(raw: &str) -> Option<OpProgress> {
    let line = clean_progress_line(raw);
    if line.is_empty() {
        return None;
    }
    let percent = line.split_whitespace().find_map(|token| {
        let num = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '%');
        let digits = num.strip_suffix('%')?;
        let val: u8 = digits.parse().ok()?;
        (val <= 100).then_some(val)
    });
    Some(OpProgress { line, percent })
}

async fn drain_stream<R, F>(mut reader: R, on_progress: Arc<F>) -> String
where
    R: AsyncRead + Unpin,
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    let mut buf = [0u8; 1024];
    let mut line_buf = Vec::new();
    let mut captured = String::new();

    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 {
            break;
        }
        for &b in &buf[..n] {
            if b == b'\n' || b == b'\r' {
                if !line_buf.is_empty() {
                    let raw = String::from_utf8_lossy(&line_buf);
                    if let Some(progress) = parse_progress(&raw) {
                        if captured.len() < MAX_CAPTURE_BYTES {
                            if !captured.is_empty() {
                                captured.push('\n');
                            }
                            captured.push_str(&progress.line);
                        }
                        on_progress(progress);
                    }
                    line_buf.clear();
                }
            } else if line_buf.len() < 4096 {
                line_buf.push(b);
            }
        }
    }

    if !line_buf.is_empty() {
        let raw = String::from_utf8_lossy(&line_buf);
        if let Some(progress) = parse_progress(&raw) {
            if captured.len() < MAX_CAPTURE_BYTES {
                if !captured.is_empty() {
                    captured.push('\n');
                }
                captured.push_str(&progress.line);
            }
            on_progress(progress);
        }
    }

    captured
}

pub async fn run_flatpak_stream<S, F>(
    args: &[S],
    cancel: oneshot::Receiver<()>,
    on_progress: F,
) -> crate::Result<String>
where
    S: AsRef<OsStr>,
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    let mut child = Command::new("flatpak")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let cb = Arc::new(on_progress);
    let stdout_task = child
        .stdout
        .take()
        .map(|out| tokio::spawn(drain_stream(out, Arc::clone(&cb))));
    let stderr_task = child
        .stderr
        .take()
        .map(|err| tokio::spawn(drain_stream(err, cb)));

    let status = tokio::select! {
        res = child.wait() => res?,
        _ = cancel => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err("Operation cancelled".into());
        }
    };

    let stdout = match stdout_task {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };
    let stderr = match stderr_task {
        Some(handle) => handle.await.unwrap_or_default(),
        None => String::new(),
    };

    if status.success() {
        Ok(stdout)
    } else {
        let msg = if !stderr.trim().is_empty() {
            stderr.trim().to_string()
        } else if !stdout.trim().is_empty() {
            stdout.trim().to_string()
        } else {
            format!("flatpak exited with status {status}")
        };
        Err(msg.into())
    }
}

fn parse_app_table(raw: &str) -> Vec<FlatpakApp> {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let mut parts = line.splitn(3, '\t');
            FlatpakApp {
                app_id: parts.next().unwrap_or("").trim().to_string(),
                name: parts.next().unwrap_or("").trim().to_string(),
                version: parts.next().unwrap_or("").trim().to_string(),
            }
        })
        .collect()
}

pub fn parse_remotes(raw: &str) -> Vec<Remote> {
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            let name = parts.next()?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let title = parts.next().unwrap_or("").trim().to_string();
            let url = parts.next().unwrap_or("").trim().to_string();
            let options = parts.next().unwrap_or("").trim();
            let tokens: Vec<&str> = options.split(',').map(str::trim).collect();
            let scope = if tokens.contains(&"user") {
                Scope::User
            } else {
                Scope::System
            };
            let disabled = tokens.contains(&"disabled");
            Some(Remote {
                name,
                title,
                url,
                scope,
                disabled,
            })
        })
        .collect()
}

pub async fn list_remotes() -> crate::Result<Vec<Remote>> {
    let raw = run_flatpak(&[
        "remotes",
        "--show-disabled",
        "--columns=name,title,url,options",
    ])
    .await?;
    Ok(parse_remotes(&raw))
}

pub async fn add_flathub<F>(
    scope: Scope,
    cancel: oneshot::Receiver<()>,
    on_progress: F,
) -> crate::Result<String>
where
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    run_flatpak_stream(
        &[
            "remote-add",
            "--if-not-exists",
            scope.flag(),
            "flathub",
            FLATHUB_REPO_URL,
        ],
        cancel,
        on_progress,
    )
    .await
}

pub async fn remove_remote(name: &str, scope: Scope) -> crate::Result<String> {
    ensure_valid_remote_name(name)?;
    run_flatpak(&["remote-delete", "--force", scope.flag(), "--", name]).await
}

pub async fn set_remote_enabled(name: &str, scope: Scope, enabled: bool) -> crate::Result<String> {
    ensure_valid_remote_name(name)?;
    let flag = if enabled { "--enable" } else { "--disable" };
    run_flatpak(&["remote-modify", scope.flag(), flag, "--", name]).await
}

fn is_elevated_permission(category: &str, value: &str) -> bool {
    match category {
        "filesystems" => {
            let base = value.split(':').next().unwrap_or(value);
            matches!(base, "host" | "host-os" | "host-etc" | "home" | "/")
                || base.starts_with('/')
                || base.starts_with("~/")
        }
        "devices" => value == "all",
        "sockets" => matches!(
            value,
            "x11" | "session-bus" | "system-bus" | "ssh-auth" | "gpg-agent"
        ),
        "session-bus" | "system-bus" => value.ends_with("=own") || value.contains('*'),
        _ => false,
    }
}

pub fn parse_permissions(raw: &str) -> Vec<Permission> {
    let mut section = String::new();
    let mut perms = Vec::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = inner.trim().to_string();
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match section.as_str() {
            "Context" => {
                for item in value.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    let elevated = is_elevated_permission(key, item);
                    perms.push(Permission {
                        category: key.to_string(),
                        value: item.to_string(),
                        elevated,
                    });
                }
            }
            "Session Bus Policy" => {
                let entry = format!("{key}={value}");
                let elevated = is_elevated_permission("session-bus", &entry);
                perms.push(Permission {
                    category: "session-bus".to_string(),
                    value: entry,
                    elevated,
                });
            }
            "System Bus Policy" => {
                let entry = format!("{key}={value}");
                let elevated = is_elevated_permission("system-bus", &entry);
                perms.push(Permission {
                    category: "system-bus".to_string(),
                    value: entry,
                    elevated,
                });
            }
            _ => {}
        }
    }

    perms
}

pub async fn permissions(app_id: &str, installed: bool, scope: Scope) -> Vec<Permission> {
    if !is_valid_app_id(app_id) {
        return Vec::new();
    }
    let raw = if installed {
        run_flatpak(&["info", "--show-permissions", "--", app_id]).await
    } else {
        run_flatpak_fallback(
            &[
                "remote-info",
                "--show-permissions",
                scope.flag(),
                "flathub",
                "--",
                app_id,
            ],
            &[
                "remote-info",
                "--show-permissions",
                scope.toggle().flag(),
                "flathub",
                "--",
                app_id,
            ],
        )
        .await
    };
    raw.map(|s| parse_permissions(&s)).unwrap_or_default()
}

#[derive(Debug, Clone)]
pub enum FileEntry {
    Dir {
        name: String,
        path: PathBuf,
    },
    Bundle {
        name: String,
        path: PathBuf,
        size: u64,
    },
}

impl FileEntry {
    pub fn name(&self) -> &str {
        match self {
            FileEntry::Dir { name, .. } | FileEntry::Bundle { name, .. } => name,
        }
    }
}

fn bundle_install_flag(path: &Path) -> Option<&'static str> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("flatpak") => Some("--bundle"),
        Some("flatpakref") => Some("--from"),
        _ => None,
    }
}

pub fn default_browse_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let downloads = home.join("Downloads");
    if downloads.is_dir() {
        downloads
    } else {
        home
    }
}

pub fn browse_dir(dir: &Path) -> std::io::Result<Vec<FileEntry>> {
    let mut dirs: Vec<FileEntry> = Vec::new();
    let mut bundles: Vec<FileEntry> = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            dirs.push(FileEntry::Dir { name, path });
        } else if bundle_install_flag(&path).is_some() {
            bundles.push(FileEntry::Bundle {
                name,
                path,
                size: meta.len(),
            });
        }
    }
    dirs.sort_by(|a, b| a.name().cmp(b.name()));
    bundles.sort_by(|a, b| a.name().cmp(b.name()));

    let mut entries = Vec::with_capacity(1 + dirs.len() + bundles.len());
    if let Some(parent) = dir.parent() {
        entries.push(FileEntry::Dir {
            name: "..".to_string(),
            path: parent.to_path_buf(),
        });
    }
    entries.extend(dirs);
    entries.extend(bundles);
    Ok(entries)
}

pub async fn install_local<F>(
    path: &Path,
    scope: Scope,
    cancel: oneshot::Receiver<()>,
    on_progress: F,
) -> crate::Result<String>
where
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    let owned = path.to_path_buf();
    let canonical = tokio::task::spawn_blocking(move || std::fs::canonicalize(&owned))
        .await?
        .map_err(|e| format!("cannot access {}: {e}", path.display()))?;
    if !canonical.is_file() {
        return Err(format!("not a file: {}", canonical.display()).into());
    }
    let Some(flag) = bundle_install_flag(&canonical) else {
        return Err(format!("unsupported file type: {}", canonical.display()).into());
    };
    let args: [OsString; 6] = [
        OsString::from("install"),
        OsString::from("--noninteractive"),
        OsString::from(scope.flag()),
        OsString::from(flag),
        OsString::from("--"),
        canonical.into_os_string(),
    ];
    run_flatpak_stream(&args, cancel, on_progress).await
}

pub async fn install<F>(
    app_id: &str,
    scope: Scope,
    cancel: oneshot::Receiver<()>,
    on_progress: F,
) -> crate::Result<String>
where
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    ensure_valid_app_id(app_id)?;
    run_flatpak_stream(
        &[
            "install",
            "--noninteractive",
            scope.flag(),
            "flathub",
            "--",
            app_id,
        ],
        cancel,
        on_progress,
    )
    .await
}

pub async fn uninstall<F>(
    app_id: &str,
    delete_data: bool,
    cancel: oneshot::Receiver<()>,
    on_progress: F,
) -> crate::Result<String>
where
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    ensure_valid_app_id(app_id)?;
    let mut args = vec!["uninstall", "--noninteractive"];
    if delete_data {
        args.push("--delete-data");
    }
    args.push("--");
    args.push(app_id);
    run_flatpak_stream(&args, cancel, on_progress).await
}

pub async fn uninstall_unused<F>(
    scope: Scope,
    cancel: oneshot::Receiver<()>,
    on_progress: F,
) -> crate::Result<String>
where
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    run_flatpak_stream(
        &["uninstall", "--unused", "--noninteractive", scope.flag()],
        cancel,
        on_progress,
    )
    .await
}

pub async fn update<F>(
    app_id: &str,
    cancel: oneshot::Receiver<()>,
    on_progress: F,
) -> crate::Result<String>
where
    F: Fn(OpProgress) + Send + Sync + 'static,
{
    if app_id.is_empty() {
        run_flatpak_stream(&["update", "--noninteractive"], cancel, on_progress).await
    } else {
        ensure_valid_app_id(app_id)?;
        run_flatpak_stream(
            &["update", "--noninteractive", "--", app_id],
            cancel,
            on_progress,
        )
        .await
    }
}

pub async fn run_app(app_id: &str) -> crate::Result<()> {
    ensure_valid_app_id(app_id)?;
    let mut child = Command::new("flatpak")
        .args(["run", "--", app_id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;

    let stderr_handle = child.stderr.take().map(|err| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = err.take(8192).read_to_end(&mut buf).await;
            String::from_utf8_lossy(&buf).trim().to_string()
        })
    });

    match tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await {
        Ok(Ok(status)) if !status.success() => {
            let msg = match stderr_handle {
                Some(h) => h.await.unwrap_or_default(),
                None => String::new(),
            };
            let detail = if msg.is_empty() {
                format!("exited with {status}")
            } else {
                msg
            };
            Err(detail.into())
        }
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e.into()),
        Err(_) => {
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            Ok(())
        }
    }
}

pub async fn open_url(url: &str) -> crate::Result<()> {
    if !crate::flathub::is_safe_web_url(url) {
        return Err("Refusing to open unsafe URL".into());
    }
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

pub async fn install_location(app_id: &str) -> Option<PathBuf> {
    if !is_valid_app_id(app_id) {
        return None;
    }
    let raw = run_flatpak(&["info", "--show-location", "--", app_id])
        .await
        .ok()?;
    let path = PathBuf::from(raw.trim());
    path.is_dir().then_some(path)
}

pub async fn list_installed() -> crate::Result<Vec<FlatpakApp>> {
    let raw = run_flatpak(&["list", "--app", "--columns=application,name,version"]).await?;
    Ok(parse_app_table(&raw))
}

pub async fn list_updates() -> crate::Result<Vec<FlatpakApp>> {
    let raw = run_flatpak(&[
        "remote-ls",
        "--updates",
        "--columns=application,name,version",
    ])
    .await?;
    Ok(parse_app_table(&raw))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstalledStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub commit: Option<String>,
    pub installed_size: Option<String>,
}

pub async fn installed_status(app_id: &str) -> InstalledStatus {
    if !is_valid_app_id(app_id) {
        return InstalledStatus::default();
    }
    match run_flatpak(&["info", "--", app_id]).await {
        Ok(raw) => InstalledStatus {
            installed: true,
            version: parse_info_field(&raw, "Version"),
            commit: parse_info_field(&raw, "Commit"),
            installed_size: parse_info_field(&raw, "Installed Size"),
        },
        Err(_) => InstalledStatus::default(),
    }
}

fn parse_info_field(raw: &str, label: &str) -> Option<String> {
    raw.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        (key.trim() == label && !value.is_empty()).then(|| value.to_string())
    })
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteInfo {
    pub version: Option<String>,
    pub commit: Option<String>,
    pub download_size: Option<String>,
}

fn parse_remote_info(raw: &str) -> RemoteInfo {
    RemoteInfo {
        version: parse_info_field(raw, "Version"),
        commit: parse_info_field(raw, "Commit"),
        download_size: parse_info_field(raw, "Download Size"),
    }
}

pub async fn remote_info(app_id: &str, scope: Scope) -> crate::Result<RemoteInfo> {
    ensure_valid_app_id(app_id)?;
    let raw = run_flatpak_fallback(
        &["remote-info", scope.flag(), "flathub", "--", app_id],
        &[
            "remote-info",
            scope.toggle().flag(),
            "flathub",
            "--",
            app_id,
        ],
    )
    .await?;
    Ok(parse_remote_info(&raw))
}

#[derive(Debug, Clone)]
pub struct FlatpakApp {
    pub app_id: String,
    pub name: String,
    pub version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_app_table_splits_tab_columns() {
        let apps = parse_app_table("org.foo.Bar\tFoo\t1.2\n\norg.baz.Qux\tBaz\t3.0\n");
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].app_id, "org.foo.Bar");
        assert_eq!(apps[0].name, "Foo");
        assert_eq!(apps[0].version, "1.2");
        assert_eq!(apps[1].app_id, "org.baz.Qux");
    }

    #[test]
    fn valid_app_ids_are_accepted() {
        assert!(is_valid_app_id("org.mozilla.firefox"));
        assert!(is_valid_app_id("com.valvesoftware.Steam"));
        assert!(is_valid_app_id("io.something_dashed-name.App"));
    }

    #[test]
    fn malicious_or_malformed_app_ids_are_rejected() {
        assert!(!is_valid_app_id(""));
        assert!(!is_valid_app_id("--noninteractive"));
        assert!(!is_valid_app_id("-y"));
        assert!(!is_valid_app_id("org.foo; rm -rf /"));
        assert!(!is_valid_app_id("org.foo/../bar"));
        assert!(!is_valid_app_id(".."));
        assert!(!is_valid_app_id("org..foo"));
        assert!(!is_valid_app_id(".org.foo"));
        assert!(!is_valid_app_id("org.foo."));
    }

    #[test]
    fn remote_names_are_validated() {
        assert!(is_valid_remote_name("flathub"));
        assert!(is_valid_remote_name("flathub-beta"));
        assert!(is_valid_remote_name("org.example_1"));
        assert!(!is_valid_remote_name(""));
        assert!(!is_valid_remote_name("--force"));
        assert!(!is_valid_remote_name("foo bar"));
    }

    #[test]
    fn parse_progress_extracts_percentage_and_strips_ansi() {
        let p = parse_progress("\x1b[32mInstalling org.foo.Bar\x1b[0m  42%  1.2 MB/s").unwrap();
        assert_eq!(p.percent, Some(42));
        assert_eq!(p.line, "Installing org.foo.Bar 42% 1.2 MB/s");

        let p2 = parse_progress("Looking for matches...").unwrap();
        assert_eq!(p2.percent, None);
        assert_eq!(p2.line, "Looking for matches...");

        assert!(parse_progress("   \x1b[0m  ").is_none());
    }

    #[test]
    fn parse_remotes_extracts_scope_and_disabled() {
        let raw = "flathub\tFlathub\thttps://dl.flathub.org/repo/\tsystem\n\
                   flathub-beta\tFlathub Beta\thttps://flathub.org/beta-repo/\tuser,disabled\n";
        let remotes = parse_remotes(raw);
        assert_eq!(remotes.len(), 2);
        assert_eq!(remotes[0].name, "flathub");
        assert_eq!(remotes[0].scope, Scope::System);
        assert!(!remotes[0].disabled);
        assert_eq!(remotes[1].name, "flathub-beta");
        assert_eq!(remotes[1].scope, Scope::User);
        assert!(remotes[1].disabled);
    }

    #[test]
    fn parse_permissions_extracts_context_and_flags_elevated() {
        let raw = "[Context]\n\
                   shared=network;ipc;\n\
                   sockets=x11;wayland;pulseaudio;\n\
                   devices=dri;all;\n\
                   filesystems=host;xdg-download:ro;\n\
                   \n\
                   [Session Bus Policy]\n\
                   org.freedesktop.Notifications=talk\n\
                   org.kde.*=own\n";
        let perms = parse_permissions(raw);
        assert!(perms.iter().any(|p| p.category == "shared" && p.value == "network" && !p.elevated));
        assert!(perms.iter().any(|p| p.category == "sockets" && p.value == "x11" && p.elevated));
        assert!(perms.iter().any(|p| p.category == "devices" && p.value == "all" && p.elevated));
        assert!(perms.iter().any(|p| p.category == "filesystems" && p.value == "host" && p.elevated));
        assert!(perms.iter().any(|p| p.category == "filesystems" && p.value == "xdg-download:ro" && !p.elevated));
        assert!(perms.iter().any(|p| p.category == "session-bus" && p.value == "org.kde.*=own" && p.elevated));
    }

    #[test]
    fn parse_remote_info_extracts_version_and_size() {
        let raw = "GNU Image Manipulation Program\n\
                   \n\
                       ID: org.gimp.GIMP\n\
                      Ref: app/org.gimp.GIMP/x86_64/stable\n\
                   Version: 3.2.4\n\
                   License: GPL-3.0+ AND LGPL-3.0+\n\
                    Commit: abcdef123456\n\
              Download Size: 100.1 MB\n\
             Installed Size: 267.4 MB\n\
                    Runtime: org.gnome.Platform/x86_64/50\n";
        let info = parse_remote_info(raw);
        assert_eq!(info.version.as_deref(), Some("3.2.4"));
        assert_eq!(info.commit.as_deref(), Some("abcdef123456"));
        assert_eq!(info.download_size.as_deref(), Some("100.1 MB"));
    }

    #[test]
    fn parse_remote_info_handles_missing_fields() {
        let info = parse_remote_info("ID: org.foo.Bar\nBranch: stable\n");
        assert_eq!(info, RemoteInfo::default());
    }

    #[test]
    fn parse_info_field_extracts_installed_version_and_size() {
        let raw = "Firefox\n\n          ID: org.mozilla.firefox\n\
                   \x20    Version: 160.0\n      Origin: flathub\n\
                   Installed Size: 18.3 MB\n";
        assert_eq!(parse_info_field(raw, "Version").as_deref(), Some("160.0"));
        assert_eq!(
            parse_info_field(raw, "Installed Size").as_deref(),
            Some("18.3 MB")
        );
    }

    #[test]
    fn parse_info_field_returns_none_when_absent_or_empty() {
        assert_eq!(
            parse_info_field("ID: org.foo.Bar\nBranch: stable\n", "Version"),
            None
        );
        assert_eq!(parse_info_field("Version:   \n", "Version"), None);
    }

    #[test]
    fn bundle_install_flag_matches_extension() {
        assert_eq!(
            bundle_install_flag(Path::new("/tmp/app.flatpak")),
            Some("--bundle")
        );
        assert_eq!(
            bundle_install_flag(Path::new("/tmp/app.flatpakref")),
            Some("--from")
        );
        assert_eq!(bundle_install_flag(Path::new("/tmp/app.txt")), None);
        assert_eq!(bundle_install_flag(Path::new("/tmp/app")), None);
    }

    #[test]
    fn browse_dir_lists_dirs_then_bundles_and_skips_others() {
        let base = std::env::temp_dir().join(format!("flatty-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("zdir")).unwrap();
        std::fs::create_dir_all(base.join("adir")).unwrap();
        std::fs::write(base.join("b.flatpak"), b"12345").unwrap();
        std::fs::write(base.join("a.flatpakref"), b"1").unwrap();
        std::fs::write(base.join("notes.txt"), b"x").unwrap();
        std::fs::write(base.join(".hidden.flatpak"), b"x").unwrap();

        let entries = browse_dir(&base).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name()).collect();
        assert_eq!(names, vec!["..", "adir", "zdir", "a.flatpakref", "b.flatpak"]);

        let size = entries
            .iter()
            .find_map(|e| match e {
                FileEntry::Bundle { name, size, .. } if name == "b.flatpak" => Some(*size),
                _ => None,
            })
            .unwrap();
        assert_eq!(size, 5);

        let parent = entries
            .iter()
            .find_map(|e| match e {
                FileEntry::Dir { path, name } if name == ".." => Some(path.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(parent, base.parent().unwrap());

        std::fs::remove_dir_all(&base).unwrap();
    }
}
