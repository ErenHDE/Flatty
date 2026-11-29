mod app;
mod appstream;
mod bundle;
mod flathub;
mod flatpak;
mod gvariant;
mod ui;

use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use app::{App, Focus, Operation, PendingOp, Screenshot, Status, View};
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use flathub::{Feed, FlathubClient};
use flatpak::{FileEntry, InstalledStatus, OpProgress, Permission, Remote, RemoteInfo, Scope};
use ratatui::{backend::CrosstermBackend, Terminal};
use ratatui_image::{picker::Picker, protocol::StatefulProtocol};
use tokio::sync::{mpsc, oneshot, Semaphore};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

const ICON_CACHE_LIMIT: usize = 256;
const DETAIL_CACHE_LIMIT: usize = 64;
const MAX_LOCAL_ICON_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CONCURRENT_ICONS: usize = 6;

enum StartupAction {
    Discover,
    Search(String),
    OpenDir(PathBuf),
    OpenBundle(PathBuf),
}

enum Msg {
    SearchDone(u64, String, Vec<flathub::SearchHit>),
    FeedDone(u64, Feed, Vec<flathub::SearchHit>),
    SearchFailed(u64, String),
    DetailRemote(u64, Box<flathub::AppDetail>),
    DetailLocal(u64, Box<flathub::AppDetail>, InstalledStatus),
    DetailStatus(u64, InstalledStatus),
    DetailRemoteInfo(u64, RemoteInfo),
    PermissionsDone(u64, String, Vec<Permission>),
    InstalledDone(u64, Vec<flatpak::FlatpakApp>),
    UpdatesDone(u64, Vec<flatpak::FlatpakApp>),
    RemotesDone(u64, Vec<Remote>),
    RemoteToggled(std::result::Result<String, String>),
    FilesDone(PathBuf, Vec<flatpak::FileEntry>),
    BrowseFailed(PathBuf, String),
    BundlePreviewDone(
        u64,
        PathBuf,
        std::result::Result<(bundle::BundlePreview, Option<StatefulProtocol>), String>,
    ),
    BundleIconDone(u64, StatefulProtocol),
    OpProgress(OpProgress),
    OpDone(Operation, std::result::Result<String, String>),
    LaunchFailed(String, String),
    OpenUrlFailed(String),
    IconDone(String, image::DynamicImage, StatefulProtocol),
    IconFailed(String),
    ScreenshotDone(String, usize, Screenshot),
    Failed(String),
}

#[derive(Clone)]
struct Ctx {
    tx: mpsc::UnboundedSender<Msg>,
    http: Arc<FlathubClient>,
    picker: Arc<Picker>,
    icon_sem: Arc<Semaphore>,
}

fn decode_image(bytes: &[u8]) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::new(io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("cannot determine image format: {e}"))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(10_000);
    limits.max_image_height = Some(10_000);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

fn read_local_icon(path: PathBuf) -> Option<image::DynamicImage> {
    let file = File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_LOCAL_ICON_BYTES).read_to_end(&mut bytes).ok()?;
    decode_image(&bytes).ok()
}

fn parse_startup_action() -> Option<StartupAction> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        return Some(StartupAction::Discover);
    }
    if matches!(args[0].as_str(), "-h" | "--help") {
        println!("flatty — Minimal Flathub TUI app store\n");
        println!("Usage:");
        println!("  flatty                     Open Flathub discovery feed");
        println!("  flatty <query>             Search Flathub immediately");
        println!("  flatty <file.flatpak[ref]> Preview and install a local bundle");
        println!("  flatty <directory>         Browse local bundles in a folder");
        return None;
    }
    if matches!(args[0].as_str(), "-V" | "--version") {
        println!("flatty {}", env!("CARGO_PKG_VERSION"));
        return None;
    }
    if args.len() == 1 {
        let path = PathBuf::from(&args[0]);
        if path.is_dir() {
            let resolved = std::fs::canonicalize(&path).unwrap_or(path);
            return Some(StartupAction::OpenDir(resolved));
        }
        let is_bundle = matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("flatpak" | "flatpakref")
        );
        if is_bundle && path.is_file() {
            let resolved = std::fs::canonicalize(&path).unwrap_or(path);
            return Some(StartupAction::OpenBundle(resolved));
        }
    }
    Some(StartupAction::Search(args.join(" ")))
}

static TERMINAL_ACTIVE: AtomicBool = AtomicBool::new(false);

fn restore_terminal() {
    if TERMINAL_ACTIVE.swap(false, Ordering::SeqCst) {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    }
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        TERMINAL_ACTIVE.store(true, Ordering::SeqCst);
        let guard = Self;
        execute!(io::stdout(), EnterAlternateScreen)?;
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn install_panic_hook() {
    let main_thread = std::thread::current().id();
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().id() == main_thread {
            restore_terminal();
        }
        prev_hook(info);
    }));
}

#[tokio::main]
async fn main() -> Result<()> {
    let Some(startup) = parse_startup_action() else {
        return Ok(());
    };

    install_panic_hook();
    let guard = TerminalGuard::enter()?;

    let result = match Terminal::new(CrosstermBackend::new(io::stdout())) {
        Ok(mut terminal) => {
            let mut picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
            picker.set_background_color(Some(image::Rgba([26, 22, 18, 255])));
            run(&mut terminal, picker, startup).await
        }
        Err(e) => Err(e.into()),
    };

    drop(guard);

    if let Err(e) = result {
        eprintln!("Error: {e}");
    }
    Ok(())
}

async fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    picker: Picker,
    startup: StartupAction,
) -> Result<()> {
    let mut app = App::new();
    app.font_size = picker.font_size();
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    let ctx = Ctx {
        tx,
        http: Arc::new(FlathubClient::new()),
        picker: Arc::new(picker),
        icon_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_ICONS)),
    };

    spawn_startup_check(&ctx);

    match startup {
        StartupAction::Discover => load_feed(&mut app, Feed::Trending, &ctx, false),
        StartupAction::Search(query) => {
            app.set_query(query);
            start_search(&mut app, &ctx);
        }
        StartupAction::OpenDir(dir) => {
            app.view = View::Files;
            app.focus = Focus::ResultList;
            browse_to(&mut app, &ctx, dir);
        }
        StartupAction::OpenBundle(path) => {
            app.view = View::Files;
            app.focus = Focus::ResultList;
            let dir = path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(flatpak::default_browse_dir);
            app.pending_select_file = Some(path);
            browse_to(&mut app, &ctx, dir);
        }
    }

    let mut dirty = true;

    loop {
        while let Ok(msg) = rx.try_recv() {
            apply_msg(&mut app, msg, &ctx);
            dirty = true;
        }

        if dirty {
            terminal.draw(|f| ui::draw(f, &mut app))?;
            dirty = false;
        }

        if !event::poll(Duration::from_millis(50))? {
            continue;
        }

        match event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                handle_key(&mut app, key.code, key.modifiers, &ctx);
                dirty = true;
            }
            Event::Resize(_, _) => {
                dirty = true;
            }
            _ => {}
        }

        if app.should_quit {
            app.cancel_op();
            break;
        }
    }

    Ok(())
}

fn spawn_startup_check(ctx: &Ctx) {
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        if !flatpak::is_available().await {
            let _ = tx.send(Msg::Failed(
                "flatpak command not found — install flatpak to manage apps".into(),
            ));
            return;
        }
        if let Ok(remotes) = flatpak::list_remotes().await {
            let has_flathub = remotes.iter().any(|r| r.name == "flathub" && !r.disabled);
            if !has_flathub {
                let _ = tx.send(Msg::Failed(
                    "Flathub remote not configured — press R then f to add it".into(),
                ));
            }
        }
    });
}

fn apply_msg(app: &mut App, msg: Msg, ctx: &Ctx) {
    match msg {
        Msg::SearchDone(gen, query, hits) => {
            if gen != app.search_gen {
                return;
            }
            app.showing_feed = false;
            app.search_results = hits;
            app.selected_index = 0;
            app.finish_loading();
            if app.focus == Focus::SearchBox && app.query == query {
                app.focus = Focus::ResultList;
            }
            fetch_search_icons(app, ctx);
        }
        Msg::FeedDone(gen, feed, hits) => {
            app.feed_cache.insert(feed, hits.clone());
            if gen != app.search_gen {
                return;
            }
            app.feed = feed;
            app.showing_feed = true;
            app.search_results = hits;
            app.selected_index = 0;
            app.finish_loading();
            fetch_search_icons(app, ctx);
        }
        Msg::SearchFailed(gen, e) => {
            if gen == app.search_gen {
                app.show_status(Status::Error(e));
            }
        }
        Msg::DetailRemote(gen, detail) => {
            let detail = *detail;
            cache_detail(app, detail.clone());
            if gen == app.detail_gen {
                let merged = if let Some(existing) = app.selected_detail.as_ref() {
                    let mut d = detail;
                    fill_gaps(&mut d, existing);
                    d
                } else {
                    detail
                };
                present_detail(app, ctx, merged);
            }
        }
        Msg::DetailLocal(gen, local_detail, status) => {
            if gen != app.detail_gen {
                return;
            }
            apply_installed_status(app, &status);
            if let Some(existing) = app.selected_detail.as_mut() {
                fill_gaps(existing, &local_detail);
                if existing.size.is_none() {
                    existing.size = status.installed_size;
                }
            } else {
                present_detail(app, ctx, *local_detail);
            }
        }
        Msg::DetailStatus(gen, status) => {
            if gen != app.detail_gen {
                return;
            }
            apply_installed_status(app, &status);
            if let Some(existing) = app.selected_detail.as_mut() {
                if existing.size.is_none() {
                    existing.size = status.installed_size;
                }
                if existing.version.is_none() {
                    existing.version = status.version;
                }
            }
        }
        Msg::DetailRemoteInfo(gen, info) => {
            if gen != app.detail_gen {
                return;
            }
            app.remote_commit = info.commit;
            app.remote_version = info.version.clone();
            if let Some(existing) = app.selected_detail.as_mut() {
                if existing.version.is_none() {
                    existing.version = info.version;
                }
                if existing.size.is_none() {
                    existing.size = info.download_size;
                }
            }
            app.recompute_update_available();
        }
        Msg::PermissionsDone(gen, id, perms) => {
            if app.permissions_cache.len() >= DETAIL_CACHE_LIMIT {
                app.permissions_cache.clear();
            }
            app.permissions_cache.insert(id, perms.clone());
            if gen == app.detail_gen {
                app.selected_permissions = perms;
            }
        }
        Msg::InstalledDone(gen, list) => {
            if gen != app.list_gen {
                return;
            }
            let ids: Vec<String> = list.iter().map(|a| a.app_id.clone()).collect();
            app.installed = list;
            app.installed_index = app
                .installed_index
                .min(app.installed.len().saturating_sub(1));
            app.finish_loading();
            fetch_list_icons(app, &ids, ctx);
        }
        Msg::UpdatesDone(gen, list) => {
            if gen != app.list_gen {
                return;
            }
            let ids: Vec<String> = list.iter().map(|a| a.app_id.clone()).collect();
            app.updates = list;
            app.updates_index = app.updates_index.min(app.updates.len().saturating_sub(1));
            app.finish_loading();
            fetch_list_icons(app, &ids, ctx);
        }
        Msg::RemotesDone(gen, list) => {
            if gen != app.list_gen {
                return;
            }
            app.remotes = list;
            app.remotes_index = app.remotes_index.min(app.remotes.len().saturating_sub(1));
            app.finish_loading();
        }
        Msg::RemoteToggled(result) => match result {
            Ok(msg) => {
                app.show_status(Status::Success(msg));
                if app.view == View::Remotes {
                    app.list_gen += 1;
                    fetch_remotes(app.list_gen, ctx);
                }
            }
            Err(e) => app.show_status(Status::Error(e)),
        },
        Msg::FilesDone(dir, entries) => {
            if dir == app.files_dir {
                let target_index = app
                    .pending_select_file
                    .take()
                    .and_then(|target| {
                        entries.iter().position(|e| {
                            matches!(e, FileEntry::Bundle { path, .. } if path == &target)
                        })
                    })
                    .unwrap_or(0);
                app.file_entries = entries;
                app.files_index = target_index;
                app.finish_loading();
                request_bundle_preview(app, ctx);
            }
        }
        Msg::BundlePreviewDone(gen, path, result) => {
            if gen != app.bundle_gen {
                return;
            }
            let still_selected = app
                .file_entries
                .get(app.files_index)
                .is_some_and(|entry| matches!(entry, FileEntry::Bundle { path: p, .. } if p == &path));
            if !still_selected {
                return;
            }
            match result {
                Ok((mut preview, embedded_proto)) => {
                    if let Some(description) = preview.description.take() {
                        preview.description = Some(ui::strip_html(&description));
                    }
                    let icon_url = preview.icon_url.clone().filter(|u| !u.is_empty());
                    app.bundle_preview_icon = embedded_proto;
                    let has_embedded_icon = app.bundle_preview_icon.is_some();
                    app.bundle_preview = Some(preview);
                    if !has_embedded_icon {
                        if let Some(url) = icon_url {
                            spawn_bundle_icon_fetch(ctx, gen, url);
                        }
                    }
                }
                Err(e) => {
                    app.bundle_preview = None;
                    app.show_status(Status::Error(e));
                }
            }
        }
        Msg::BundleIconDone(gen, proto) => {
            if gen == app.bundle_gen {
                app.bundle_preview_icon = Some(proto);
            }
        }
        Msg::OpProgress(progress) => {
            if matches!(app.status, Status::Running(_)) {
                app.op_progress = Some(progress);
            }
        }
        Msg::OpDone(op, result) => {
            app.op_progress = None;
            app.op_cancel = None;
            match result {
                Ok(_) => {
                    app.status = Status::Success(success_label(&op).into());
                    refresh_after_op(app, &op, ctx);
                }
                Err(e) => app.status = Status::Error(e),
            }
        }
        Msg::LaunchFailed(name, error) => {
            app.show_status(Status::Error(format!("Could not launch {name}: {error}")));
        }
        Msg::OpenUrlFailed(error) => {
            app.show_status(Status::Error(format!("Could not open link: {error}")));
        }
        Msg::IconDone(app_id, img, proto) => {
            app.in_flight_icons.remove(&app_id);
            let still_relevant = app
                .selected_detail
                .as_ref()
                .is_some_and(|d| d.id == app_id);
            prune_icon_cache(app);
            app.list_icons.insert(app_id.clone(), proto);
            if still_relevant && app.selected_icon.is_none() {
                app.selected_icon = Some(ctx.picker.new_resize_protocol(img.clone()));
            }
            app.icon_images.insert(app_id, img);
        }
        Msg::IconFailed(app_id) => {
            app.in_flight_icons.remove(&app_id);
        }
        Msg::ScreenshotDone(app_id, index, shot) => {
            let still_relevant = app
                .selected_detail
                .as_ref()
                .is_some_and(|d| d.id == app_id);
            if still_relevant {
                if let Some(slot) = app.selected_screenshots.get_mut(index) {
                    *slot = Some(shot);
                }
            }
        }
        Msg::BrowseFailed(dir, e) => {
            if dir == app.files_dir {
                app.show_status(Status::Error(e));
            }
        }
        Msg::Failed(e) => app.show_status(Status::Error(e)),
    }
}

fn cache_detail(app: &mut App, detail: flathub::AppDetail) {
    if app.detail_cache.len() >= DETAIL_CACHE_LIMIT {
        app.detail_cache.clear();
    }
    app.detail_cache.insert(detail.id.clone(), detail);
}

fn apply_installed_status(app: &mut App, status: &InstalledStatus) {
    app.selected_is_installed = status.installed;
    app.installed_commit = status.commit.clone();
    app.installed_version = status.version.clone();
    app.recompute_update_available();
}

fn success_label(op: &Operation) -> &'static str {
    match op {
        Operation::Install | Operation::InstallLocal => "Installed successfully",
        Operation::Uninstall => "Uninstalled successfully",
        Operation::CleanUnused => "Cleaned unused runtimes",
        Operation::Update | Operation::UpdateAll => "Updated successfully",
        Operation::AddFlathub => "Flathub remote added",
        Operation::RemoveRemote => "Remote removed",
    }
}

fn spawn_screenshot_fetch(ctx: &Ctx, app_id: String, index: usize, url: String) {
    if !flathub::is_allowed_image_url(&url) {
        return;
    }
    let tx = ctx.tx.clone();
    let http = ctx.http.clone();
    let picker = ctx.picker.clone();
    tokio::spawn(async move {
        let Ok(bytes) = http.fetch_bytes(&url).await else {
            return;
        };
        let prepared = tokio::task::spawn_blocking(move || {
            let img = decode_image(&bytes).ok()?;
            let width = img.width();
            let height = img.height();
            let proto = picker.new_resize_protocol(img);
            Some(Screenshot {
                proto,
                width,
                height,
            })
        })
        .await
        .ok()
        .flatten();
        if let Some(shot) = prepared {
            let _ = tx.send(Msg::ScreenshotDone(app_id, index, shot));
        }
    });
}

fn spawn_bundle_icon_fetch(ctx: &Ctx, gen: u64, url: String) {
    if !flathub::is_allowed_image_url(&url) {
        return;
    }
    let tx = ctx.tx.clone();
    let http = ctx.http.clone();
    let picker = ctx.picker.clone();
    tokio::spawn(async move {
        let Ok(bytes) = http.fetch_bytes(&url).await else {
            return;
        };
        let proto = tokio::task::spawn_blocking(move || {
            let img = decode_image(&bytes).ok()?;
            Some(picker.new_resize_protocol(img))
        })
        .await
        .ok()
        .flatten();
        if let Some(proto) = proto {
            let _ = tx.send(Msg::BundleIconDone(gen, proto));
        }
    });
}

fn queue_icon_fetch(app: &mut App, ctx: &Ctx, id: String, url: Option<String>, lookup_remote: bool) {
    if app.icon_images.contains_key(&id) || !app.in_flight_icons.insert(id.clone()) {
        return;
    }
    let tx = ctx.tx.clone();
    let http = ctx.http.clone();
    let picker = ctx.picker.clone();
    let sem = ctx.icon_sem.clone();
    tokio::spawn(async move {
        let Ok(_permit) = sem.acquire_owned().await else {
            let _ = tx.send(Msg::IconFailed(id));
            return;
        };

        let url = match url {
            Some(u) if !u.is_empty() => Some(u),
            _ if lookup_remote => http.app_detail(&id).await.ok().and_then(|d| d.icon),
            _ => None,
        }
        .filter(|u| !u.is_empty());

        if let Some(url) = url {
            if let Ok(bytes) = http.fetch_bytes(&url).await {
                let p = picker.clone();
                let decoded = tokio::task::spawn_blocking(move || {
                    let img = decode_image(&bytes).ok()?;
                    let proto = p.new_resize_protocol(img.clone());
                    Some((img, proto))
                })
                .await
                .ok()
                .flatten();
                if let Some((img, proto)) = decoded {
                    let _ = tx.send(Msg::IconDone(id, img, proto));
                    return;
                }
            }
        }

        if let Some(location) = flatpak::install_location(&id).await {
            let local_id = id.clone();
            let decoded = tokio::task::spawn_blocking(move || {
                let img = appstream::local_icon(&location, &local_id).and_then(read_local_icon)?;
                let proto = picker.new_resize_protocol(img.clone());
                Some((img, proto))
            })
            .await
            .ok()
            .flatten();
            if let Some((img, proto)) = decoded {
                let _ = tx.send(Msg::IconDone(id, img, proto));
                return;
            }
        }

        let _ = tx.send(Msg::IconFailed(id));
    });
}

fn ensure_screenshots_loaded(app: &mut App, ctx: &Ctx) {
    let Some(app_id) = app.selected_detail.as_ref().map(|d| d.id.clone()) else {
        return;
    };
    let len = app.selected_screenshot_urls.len();
    if len == 0 {
        return;
    }
    let cur = app.screenshot_index.min(len - 1);
    let candidates = [cur, (cur + 1).min(len - 1)];
    for idx in candidates {
        if app.screenshot_requested.get(idx).copied().unwrap_or(true) {
            continue;
        }
        app.screenshot_requested[idx] = true;
        let url = app.selected_screenshot_urls[idx].clone();
        spawn_screenshot_fetch(ctx, app_id.clone(), idx, url);
    }
}

fn request_bundle_preview(app: &mut App, ctx: &Ctx) {
    let path = match app.file_entries.get(app.files_index) {
        Some(FileEntry::Bundle { path, .. }) => path.clone(),
        _ => {
            app.clear_bundle_preview();
            return;
        }
    };

    if app.bundle_preview_path.as_ref() == Some(&path) {
        return;
    }

    app.clear_bundle_preview();
    app.bundle_preview_path = Some(path.clone());
    let gen = app.bundle_gen;
    let tx = ctx.tx.clone();
    let picker = ctx.picker.clone();

    tokio::task::spawn_blocking(move || {
        let res = bundle::read_preview(&path)
            .map(|preview| {
                let proto = preview
                    .icon
                    .as_deref()
                    .and_then(|bytes| decode_image(bytes).ok())
                    .map(|img| picker.new_resize_protocol(img));
                (preview, proto)
            })
            .map_err(|e| e.to_string());
        let _ = tx.send(Msg::BundlePreviewDone(gen, path, res));
    });
}

fn prune_icon_cache(app: &mut App) {
    if app.icon_images.len() >= ICON_CACHE_LIMIT {
        app.icon_images.clear();
        app.list_icons.clear();
    }
}

fn fetch_search_icons(app: &mut App, ctx: &Ctx) {
    prune_icon_cache(app);
    let items: Vec<(String, Option<String>)> = app
        .search_results
        .iter()
        .map(|h| (h.app_id.clone(), h.icon.clone()))
        .collect();
    for (id, icon) in items {
        if let Some(url) = icon.filter(|u| !u.is_empty()) {
            queue_icon_fetch(app, ctx, id, Some(url), false);
        }
    }
}

fn load_feed(app: &mut App, feed: Feed, ctx: &Ctx, force_refresh: bool) {
    app.feed = feed;
    app.showing_feed = true;
    app.search_gen += 1;
    let gen = app.search_gen;
    app.clear_detail();

    if !force_refresh {
        if let Some(cached) = app.feed_cache.get(&feed).cloned() {
            app.search_results = cached;
            app.selected_index = 0;
            app.finish_loading();
            fetch_search_icons(app, ctx);
            return;
        }
    }

    app.show_status(Status::Loading);
    app.search_results.clear();
    let tx = ctx.tx.clone();
    let http = ctx.http.clone();
    tokio::spawn(async move {
        match http.collection(feed).await {
            Ok(hits) => {
                let _ = tx.send(Msg::FeedDone(gen, feed, hits));
            }
            Err(e) => {
                let _ = tx.send(Msg::SearchFailed(gen, format!("Could not load feed: {e}")));
            }
        }
    });
}

fn start_search(app: &mut App, ctx: &Ctx) {
    let q = app.query.clone();
    app.showing_feed = false;
    app.search_gen += 1;
    let gen = app.search_gen;
    app.show_status(Status::Loading);
    app.search_results.clear();
    app.clear_detail();
    let tx2 = ctx.tx.clone();
    let http = ctx.http.clone();
    tokio::spawn(async move {
        match http.search(&q).await {
            Ok(hits) => {
                let _ = tx2.send(Msg::SearchDone(gen, q, hits));
            }
            Err(e) => {
                let _ = tx2.send(Msg::SearchFailed(gen, format!("Search failed: {e}")));
            }
        }
    });
}

fn fetch_list_icons(app: &mut App, ids: &[String], ctx: &Ctx) {
    prune_icon_cache(app);
    for id in ids {
        queue_icon_fetch(app, ctx, id.clone(), None, true);
    }
}

fn refresh_after_op(app: &mut App, op: &Operation, ctx: &Ctx) {
    if matches!(op, Operation::Update | Operation::UpdateAll) && app.view == View::Updates {
        app.list_gen += 1;
        fetch_app_list(ListKind::Updates, app.list_gen, ctx);
    }

    if matches!(op, Operation::AddFlathub | Operation::RemoveRemote) && app.view == View::Remotes {
        app.list_gen += 1;
        fetch_remotes(app.list_gen, ctx);
    }

    if matches!(op, Operation::InstallLocal)
        || (matches!(
            op,
            Operation::Install | Operation::Uninstall | Operation::CleanUnused | Operation::Update
        ) && app.view == View::Installed)
    {
        app.list_gen += 1;
        fetch_app_list(ListKind::Installed, app.list_gen, ctx);
    }

    if let Some(detail) = &app.selected_detail {
        let id = detail.id.clone();
        let name = detail.name.clone();
        app.permissions_cache.remove(&id);
        let gen = app.detail_gen;
        spawn_detail_load(ctx, gen, id, name, app.scope, false, false);
    }
}

fn confirm_bundle_install(app: &mut App, path: PathBuf) {
    if !matches!(app.status, Status::Running(_)) {
        app.pending_bundle = Some(path);
        app.confirm = Some(PendingOp {
            op: Operation::InstallLocal,
            app_id: None,
            delete_data: false,
            scope: app.scope,
        });
    }
}

fn handle_key(app: &mut App, code: KeyCode, modifiers: KeyModifiers, ctx: &Ctx) {
    if handle_confirm(app, code, ctx) {
        return;
    }

    if app.show_error {
        if matches!(code, KeyCode::Esc | KeyCode::Char('E' | 'q')) {
            app.show_error = false;
        }
        return;
    }

    if app.show_permissions {
        match code {
            KeyCode::Esc | KeyCode::Char('p' | 'q') => app.show_permissions = false,
            KeyCode::Up | KeyCode::Char('k') => app.scroll_permissions(-1),
            KeyCode::Down | KeyCode::Char('j') => app.scroll_permissions(1),
            KeyCode::PageUp => app.scroll_permissions(-8),
            KeyCode::PageDown => app.scroll_permissions(8),
            _ => {}
        }
        return;
    }

    if app.show_links {
        let count = app
            .selected_detail
            .as_ref()
            .map(|d| d.urls.links().len())
            .unwrap_or(0);
        match code {
            KeyCode::Esc | KeyCode::Char('w' | 'q') => app.show_links = false,
            KeyCode::Up | KeyCode::Char('k') => app.links_index = app.links_index.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') if count > 0 => {
                app.links_index = (app.links_index + 1).min(count - 1);
            }
            KeyCode::Enter => {
                if let Some(url) = app
                    .selected_detail
                    .as_ref()
                    .and_then(|d| d.urls.links().get(app.links_index).map(|(_, u)| (*u).to_string()))
                {
                    app.show_links = false;
                    let tx = ctx.tx.clone();
                    tokio::spawn(async move {
                        if let Err(e) = flatpak::open_url(&url).await {
                            let _ = tx.send(Msg::OpenUrlFailed(e.to_string()));
                        }
                    });
                }
            }
            _ => {}
        }
        return;
    }

    let quit_with_q = matches!(code, KeyCode::Char('q')) && app.focus != Focus::SearchBox;
    let quit_with_ctrl_c =
        matches!(code, KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL));
    if quit_with_q || quit_with_ctrl_c {
        app.should_quit = true;
        return;
    }

    if app.focus == Focus::SearchBox {
        handle_search_box(app, code, modifiers, ctx);
        return;
    }

    let op_running = matches!(app.status, Status::Running(_));
    if op_running && matches!(code, KeyCode::Char('x')) {
        app.cancel_op();
        return;
    }

    match code {
        KeyCode::Char('i' | 'd' | 'u' | 'a' | 'o' | 'c' | 'f' | 'e' | 'r') if op_running => {}
        KeyCode::Char('E') if matches!(app.status, Status::Error(_)) => {
            app.show_error = true;
        }
        KeyCode::Char('/') => {
            app.focus = Focus::SearchBox;
            app.view = View::Search;
            app.clear_detail();
            app.clear_bundle_preview();
        }
        KeyCode::Char('r') => refresh_active_view(app, ctx),
        KeyCode::Char('s') => {
            app.scope = app.scope.toggle();
        }
        KeyCode::Char('p') if app.selected_detail.is_some() => {
            app.show_permissions = true;
            app.permissions_scroll = 0;
        }
        KeyCode::Char('w')
            if app
                .selected_detail
                .as_ref()
                .is_some_and(|d| d.urls.has_links()) =>
        {
            app.show_links = true;
            app.links_index = 0;
        }
        KeyCode::Char('[') if app.view == View::Search => {
            load_feed(app, app.feed.prev(), ctx, false);
        }
        KeyCode::Char(']') if app.view == View::Search => {
            load_feed(app, app.feed.next(), ctx, false);
        }
        KeyCode::Tab => {
            if app.focus == Focus::DetailPanel {
                app.focus = Focus::ResultList;
            } else if (app.view == View::Search && app.selected_detail.is_some())
                || (app.view == View::Files && app.bundle_preview.is_some())
            {
                app.focus = Focus::DetailPanel;
            }
        }
        KeyCode::Up | KeyCode::Char('k') if app.focus == Focus::DetailPanel => {
            scroll_active_panel(app, -1);
        }
        KeyCode::Down | KeyCode::Char('j') if app.focus == Focus::DetailPanel => {
            scroll_active_panel(app, 1);
        }
        KeyCode::PageUp if app.focus == Focus::DetailPanel => scroll_active_panel(app, -8),
        KeyCode::PageDown if app.focus == Focus::DetailPanel => scroll_active_panel(app, 8),
        KeyCode::Home if app.focus == Focus::DetailPanel => {
            if app.view == View::Files {
                app.bundle_about_scroll = 0;
            } else {
                app.about_scroll = 0;
            }
        }
        KeyCode::Up | KeyCode::Char('k') => {
            app.list_up();
            on_list_moved(app, ctx);
        }
        KeyCode::Down | KeyCode::Char('j') => {
            app.list_down();
            on_list_moved(app, ctx);
        }
        KeyCode::PageUp => {
            app.list_page_up(8);
            on_list_moved(app, ctx);
        }
        KeyCode::PageDown => {
            app.list_page_down(8);
            on_list_moved(app, ctx);
        }
        KeyCode::Home => {
            app.list_home();
            on_list_moved(app, ctx);
        }
        KeyCode::End => {
            app.list_end();
            on_list_moved(app, ctx);
        }
        KeyCode::Left if app.selected_detail.is_some() => {
            app.screenshot_prev();
            ensure_screenshots_loaded(app, ctx);
        }
        KeyCode::Right if app.selected_detail.is_some() => {
            app.screenshot_next();
            ensure_screenshots_loaded(app, ctx);
        }
        KeyCode::Backspace if app.view == View::Files => {
            if let Some(parent) = app.files_dir.parent().map(|p| p.to_path_buf()) {
                browse_to(app, ctx, parent);
            }
        }
        KeyCode::Enter if app.view == View::Files => open_file_entry(app, ctx),
        KeyCode::Enter if app.view == View::Remotes => toggle_selected_remote(app, ctx),
        KeyCode::Enter if app.focus != Focus::DetailPanel => fetch_detail(app, ctx),
        KeyCode::Char('e') if app.view == View::Remotes => toggle_selected_remote(app, ctx),
        KeyCode::Char('f') if app.view == View::Remotes => {
            app.confirm = Some(PendingOp {
                op: Operation::AddFlathub,
                app_id: None,
                delete_data: false,
                scope: app.scope,
            });
        }
        KeyCode::Char('d') if app.view == View::Remotes => {
            if let Some(remote) = app.remotes.get(app.remotes_index) {
                app.confirm = Some(PendingOp {
                    op: Operation::RemoveRemote,
                    app_id: Some(remote.name.clone()),
                    delete_data: false,
                    scope: remote.scope,
                });
            }
        }
        KeyCode::Char('c') if app.view == View::Installed => {
            app.confirm = Some(PendingOp {
                op: Operation::CleanUnused,
                app_id: None,
                delete_data: false,
                scope: app.scope,
            });
        }
        KeyCode::Char('i') if app.view == View::Files => {
            if let Some(FileEntry::Bundle { path, .. }) =
                app.file_entries.get(app.files_index).cloned()
            {
                confirm_bundle_install(app, path);
            }
        }
        KeyCode::Char('i') => {
            if app.selected_detail.is_some() && !app.selected_is_installed {
                app.confirm = Some(detail_confirm(app, Operation::Install));
            }
        }
        KeyCode::Char('o') => {
            if app.selected_detail.is_some() && app.selected_is_installed {
                launch_selected(app, ctx);
            } else if app.view == View::Installed {
                launch_list_app(app, ctx);
            }
        }
        KeyCode::Char('d') => {
            if app.selected_detail.is_some() && app.selected_is_installed {
                app.confirm = Some(detail_confirm(app, Operation::Uninstall));
            } else if app.view == View::Installed && !app.installed.is_empty() {
                app.confirm = Some(list_confirm(app, Operation::Uninstall));
            }
        }
        KeyCode::Char('u') => {
            if app.view == View::Updates && !app.updates.is_empty() {
                app.confirm = Some(list_confirm(app, Operation::Update));
            } else if app.selected_detail.is_some() && app.selected_update_available {
                app.confirm = Some(detail_confirm(app, Operation::Update));
            }
        }
        KeyCode::Char('a') if app.view == View::Updates && !app.updates.is_empty() => {
            app.confirm = Some(PendingOp {
                op: Operation::UpdateAll,
                app_id: None,
                delete_data: false,
                scope: app.scope,
            });
        }
        KeyCode::Char('I') => toggle_view(app, View::Installed, ctx),
        KeyCode::Char('U') => toggle_view(app, View::Updates, ctx),
        KeyCode::Char('F') => toggle_view(app, View::Files, ctx),
        KeyCode::Char('R') => toggle_view(app, View::Remotes, ctx),
        KeyCode::Esc => match app.focus {
            Focus::DetailPanel if app.view == View::Files => {
                app.focus = Focus::ResultList;
            }
            Focus::DetailPanel => {
                app.clear_detail();
                app.focus = Focus::ResultList;
                app.view = app.detail_origin;
                app.show_status(Status::Idle);
            }
            Focus::ResultList if app.view != View::Search => {
                app.view = View::Search;
                app.clear_detail();
                app.pending_bundle = None;
                app.clear_bundle_preview();
                app.show_status(Status::Idle);
            }
            _ => app.show_status(Status::Idle),
        },
        _ => {}
    }
}

fn detail_confirm(app: &App, op: Operation) -> PendingOp {
    PendingOp {
        op,
        app_id: app.selected_detail.as_ref().map(|d| d.id.clone()),
        delete_data: false,
        scope: app.scope,
    }
}

fn list_confirm(app: &App, op: Operation) -> PendingOp {
    PendingOp {
        op,
        app_id: app.current_app().map(|(id, _)| id.to_string()),
        delete_data: false,
        scope: app.scope,
    }
}

fn start_op(
    app: &mut App,
    op: Operation,
    ctx: &Ctx,
) -> (
    oneshot::Receiver<()>,
    impl Fn(OpProgress) + Send + Sync + 'static,
) {
    let (cancel_tx, cancel_rx) = oneshot::channel();
    app.status = Status::Running(op);
    app.op_progress = None;
    app.op_cancel = Some(cancel_tx);
    let tx_prog = ctx.tx.clone();
    let on_progress = move |p: OpProgress| {
        let _ = tx_prog.send(Msg::OpProgress(p));
    };
    (cancel_rx, on_progress)
}

fn handle_confirm(app: &mut App, code: KeyCode, ctx: &Ctx) -> bool {
    let Some(mut pending) = app.confirm.take() else {
        return false;
    };

    if pending.op == Operation::Uninstall && matches!(code, KeyCode::Char(' ')) {
        pending.delete_data = !pending.delete_data;
        app.confirm = Some(pending);
        return true;
    }

    let op = pending.op;
    if matches!(code, KeyCode::Char('y' | 'Y')) {
        let tx = ctx.tx.clone();
        match op {
            Operation::UpdateAll => {
                let (cancel_rx, on_progress) = start_op(app, op, ctx);
                tokio::spawn(async move {
                    let res = flatpak::update("", cancel_rx, on_progress)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::OpDone(op, res));
                });
            }
            Operation::CleanUnused => {
                let scope = pending.scope;
                let (cancel_rx, on_progress) = start_op(app, op, ctx);
                tokio::spawn(async move {
                    let res = flatpak::uninstall_unused(scope, cancel_rx, on_progress)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::OpDone(op, res));
                });
            }
            Operation::AddFlathub => {
                let scope = pending.scope;
                let (cancel_rx, on_progress) = start_op(app, op, ctx);
                tokio::spawn(async move {
                    let res = flatpak::add_flathub(scope, cancel_rx, on_progress)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::OpDone(op, res));
                });
            }
            Operation::RemoveRemote => {
                let Some(name) = pending.app_id.filter(|n| !n.is_empty()) else {
                    app.show_status(Status::Idle);
                    return true;
                };
                let scope = pending.scope;
                app.op_progress = None;
                app.op_cancel = None;
                app.status = Status::Running(op);
                tokio::spawn(async move {
                    let res = flatpak::remove_remote(&name, scope)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::OpDone(op, res));
                });
            }
            Operation::InstallLocal => {
                let Some(path) = app.pending_bundle.take() else {
                    app.show_status(Status::Idle);
                    return true;
                };
                let scope = pending.scope;
                let (cancel_rx, on_progress) = start_op(app, op, ctx);
                tokio::spawn(async move {
                    let res = flatpak::install_local(&path, scope, cancel_rx, on_progress)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx.send(Msg::OpDone(op, res));
                });
            }
            Operation::Install | Operation::Uninstall | Operation::Update => {
                let Some(target) = pending.app_id.filter(|id| !id.is_empty()) else {
                    app.show_status(Status::Idle);
                    return true;
                };
                let scope = pending.scope;
                let delete_data = pending.delete_data;
                let (cancel_rx, on_progress) = start_op(app, op, ctx);
                tokio::spawn(async move {
                    let res = match op {
                        Operation::Install => {
                            flatpak::install(&target, scope, cancel_rx, on_progress).await
                        }
                        Operation::Uninstall => {
                            flatpak::uninstall(&target, delete_data, cancel_rx, on_progress).await
                        }
                        Operation::Update => {
                            flatpak::update(&target, cancel_rx, on_progress).await
                        }
                        _ => unreachable!(),
                    };
                    let _ = tx.send(Msg::OpDone(op, res.map_err(|e| e.to_string())));
                });
            }
        }
    } else {
        app.pending_bundle = None;
        app.show_status(Status::Idle);
    }
    true
}

fn toggle_selected_remote(app: &mut App, ctx: &Ctx) {
    let Some(remote) = app.remotes.get(app.remotes_index).cloned() else {
        return;
    };
    let enable = remote.disabled;
    let tx = ctx.tx.clone();
    app.show_status(Status::Loading);
    tokio::spawn(async move {
        let res = flatpak::set_remote_enabled(&remote.name, remote.scope, enable)
            .await
            .map(|_| {
                let state = if enable { "enabled" } else { "disabled" };
                format!("Remote {} {state}", remote.name)
            })
            .map_err(|e| e.to_string());
        let _ = tx.send(Msg::RemoteToggled(res));
    });
}

fn scroll_active_panel(app: &mut App, delta: i32) {
    if app.view == View::Files {
        app.scroll_bundle_about(delta);
    } else {
        app.scroll_about(delta);
    }
}

fn on_list_moved(app: &mut App, ctx: &Ctx) {
    if app.view == View::Files {
        request_bundle_preview(app, ctx);
    }
}

fn refresh_active_view(app: &mut App, ctx: &Ctx) {
    match app.view {
        View::Installed => {
            app.list_gen += 1;
            app.show_status(Status::Loading);
            fetch_app_list(ListKind::Installed, app.list_gen, ctx);
        }
        View::Updates => {
            app.list_gen += 1;
            app.show_status(Status::Loading);
            fetch_app_list(ListKind::Updates, app.list_gen, ctx);
        }
        View::Remotes => {
            app.list_gen += 1;
            app.show_status(Status::Loading);
            fetch_remotes(app.list_gen, ctx);
        }
        View::Files => {
            let dir = if app.files_dir.as_os_str().is_empty() {
                flatpak::default_browse_dir()
            } else {
                app.files_dir.clone()
            };
            browse_to(app, ctx, dir);
        }
        View::Search => {
            if app.showing_feed {
                load_feed(app, app.feed, ctx, true);
            } else if !app.query.trim().is_empty() {
                start_search(app, ctx);
            }
        }
    }
}

fn launch_app(id: String, name: String, ctx: &Ctx) {
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        if let Err(e) = flatpak::run_app(&id).await {
            let _ = tx.send(Msg::LaunchFailed(name, e.to_string()));
        }
    });
}

fn launch_selected(app: &App, ctx: &Ctx) {
    let Some(detail) = app.selected_detail.as_ref() else {
        return;
    };
    launch_app(detail.id.clone(), detail.name.clone(), ctx);
}

fn launch_list_app(app: &App, ctx: &Ctx) {
    let Some((id, name)) = app.current_app() else {
        return;
    };
    launch_app(id.to_string(), name.to_string(), ctx);
}

fn handle_search_box(app: &mut App, code: KeyCode, modifiers: KeyModifiers, ctx: &Ctx) {
    let ctrl = modifiers.contains(KeyModifiers::CONTROL);
    match code {
        KeyCode::Char('u') if ctrl => app.query_clear(),
        KeyCode::Char('w') if ctrl => app.query_delete_word(),
        KeyCode::Char('a') if ctrl => app.query_home(),
        KeyCode::Char('e') if ctrl => app.query_end(),
        KeyCode::Char(c) if !c.is_control() && !ctrl => app.query_insert(c),
        KeyCode::Backspace => app.query_backspace(),
        KeyCode::Delete => app.query_delete(),
        KeyCode::Left => app.query_left(),
        KeyCode::Right => app.query_right(),
        KeyCode::Home => app.query_home(),
        KeyCode::End => app.query_end(),
        KeyCode::Enter if !app.query.trim().is_empty() => {
            start_search(app, ctx);
        }
        KeyCode::Esc | KeyCode::Tab => app.focus = Focus::ResultList,
        _ => {}
    }
}

fn toggle_view(app: &mut App, target: View, ctx: &Ctx) {
    if app.view == target {
        app.view = View::Search;
        app.clear_bundle_preview();
        app.finish_loading();
        return;
    }

    app.view = target;
    app.focus = Focus::ResultList;
    app.clear_detail();
    app.clear_bundle_preview();
    app.search_gen += 1;
    app.list_gen += 1;
    app.show_status(Status::Loading);

    let list_gen = app.list_gen;
    match target {
        View::Installed => fetch_app_list(ListKind::Installed, list_gen, ctx),
        View::Updates => fetch_app_list(ListKind::Updates, list_gen, ctx),
        View::Remotes => fetch_remotes(list_gen, ctx),
        View::Files => {
            if app.files_dir.as_os_str().is_empty() {
                app.files_dir = flatpak::default_browse_dir();
            }
            browse_to(app, ctx, app.files_dir.clone());
        }
        View::Search => {}
    }
}

fn fetch_remotes(gen: u64, ctx: &Ctx) {
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        match flatpak::list_remotes().await {
            Ok(list) => {
                let _ = tx.send(Msg::RemotesDone(gen, list));
            }
            Err(e) => {
                let _ = tx.send(Msg::RemotesDone(gen, Vec::new()));
                let _ = tx.send(Msg::Failed(format!("Could not list remotes: {e}")));
            }
        }
    });
}

fn open_file_entry(app: &mut App, ctx: &Ctx) {
    let Some(entry) = app.file_entries.get(app.files_index).cloned() else {
        return;
    };
    match entry {
        FileEntry::Dir { path, .. } => browse_to(app, ctx, path),
        FileEntry::Bundle { path, .. } => confirm_bundle_install(app, path),
    }
}

fn browse_to(app: &mut App, ctx: &Ctx, dir: PathBuf) {
    app.files_dir = dir.clone();
    app.files_index = 0;
    app.show_status(Status::Loading);
    let tx = ctx.tx.clone();
    tokio::task::spawn_blocking(move || match flatpak::browse_dir(&dir) {
        Ok(entries) => {
            let _ = tx.send(Msg::FilesDone(dir, entries));
        }
        Err(e) => {
            let _ = tx.send(Msg::BrowseFailed(dir, format!("Could not read folder: {e}")));
        }
    });
}

#[derive(Debug, Clone, Copy)]
enum ListKind {
    Installed,
    Updates,
}

impl ListKind {
    async fn fetch(self) -> Result<Vec<flatpak::FlatpakApp>> {
        match self {
            Self::Installed => flatpak::list_installed().await,
            Self::Updates => flatpak::list_updates().await,
        }
    }

    fn done_msg(self, gen: u64, list: Vec<flatpak::FlatpakApp>) -> Msg {
        match self {
            Self::Installed => Msg::InstalledDone(gen, list),
            Self::Updates => Msg::UpdatesDone(gen, list),
        }
    }

    fn error_label(self) -> &'static str {
        match self {
            Self::Installed => "apps",
            Self::Updates => "updates",
        }
    }
}

fn fetch_app_list(kind: ListKind, gen: u64, ctx: &Ctx) {
    let tx = ctx.tx.clone();
    tokio::spawn(async move {
        match kind.fetch().await {
            Ok(list) => {
                let _ = tx.send(kind.done_msg(gen, list));
            }
            Err(e) => {
                let _ = tx.send(kind.done_msg(gen, Vec::new()));
                let _ = tx.send(Msg::Failed(format!(
                    "Could not list {}: {e}",
                    kind.error_label()
                )));
            }
        }
    });
}

fn fill_gaps(target: &mut flathub::AppDetail, source: &flathub::AppDetail) {
    target.summary = target.summary.take().or_else(|| source.summary.clone());
    target.description = target
        .description
        .take()
        .or_else(|| source.description.clone());
    target.developer_name = target
        .developer_name
        .take()
        .or_else(|| source.developer_name.clone());
    target.project_license = target
        .project_license
        .take()
        .or_else(|| source.project_license.clone());
    target.version = target.version.take().or_else(|| source.version.clone());
    target.size = target.size.take().or_else(|| source.size.clone());
    target.urls.homepage = target
        .urls
        .homepage
        .take()
        .or_else(|| source.urls.homepage.clone());
    if target.screenshots.is_empty() {
        target.screenshots = source.screenshots.clone();
    }
}

fn format_about(detail: &flathub::AppDetail) -> String {
    let mut out = ui::strip_html(
        detail
            .description
            .as_deref()
            .unwrap_or("No description available."),
    );
    if !detail.recent_releases.is_empty() {
        out.push_str("\n\n── Recent Releases ──");
        for rel in &detail.recent_releases {
            match rel.date.as_deref() {
                Some(date) => out.push_str(&format!("\nv{}  ({date})", rel.version)),
                None => out.push_str(&format!("\nv{}", rel.version)),
            }
            if let Some(desc) = rel.description.as_deref() {
                let clean = ui::strip_html(desc);
                if !clean.is_empty() {
                    out.push('\n');
                    out.push_str(&clean);
                }
            }
        }
    }
    out
}

fn detail_from_local(
    id: &str,
    fallback_name: Option<&str>,
    info: &appstream::AppstreamInfo,
    status: &InstalledStatus,
) -> flathub::AppDetail {
    flathub::AppDetail::from_local(
        id,
        info.name
            .clone()
            .unwrap_or_else(|| fallback_name.unwrap_or(id).to_string()),
        info,
        info.version.clone().or_else(|| status.version.clone()),
        status.installed_size.clone(),
    )
}

fn present_detail(app: &mut App, ctx: &Ctx, detail: flathub::AppDetail) {
    let id = detail.id.clone();
    let icon_url = detail.icon.clone();
    let screenshot_urls = detail.screenshots.clone();
    let about = format_about(&detail);
    let first_present = app.selected_detail.is_none();

    app.selected_detail = Some(detail);
    app.selected_about = about;
    app.finish_loading();

    if app.selected_screenshot_urls != screenshot_urls {
        let len = screenshot_urls.len();
        app.selected_screenshot_urls = screenshot_urls;
        app.selected_screenshots = (0..len).map(|_| None).collect();
        app.screenshot_requested = vec![false; len];
        app.screenshot_index = 0;
        ensure_screenshots_loaded(app, ctx);
    }

    if first_present {
        app.about_scroll = 0;
        app.selected_icon = app
            .icon_images
            .get(&id)
            .map(|img| ctx.picker.new_resize_protocol(img.clone()));
    }

    if app.selected_icon.is_none() && icon_url.is_some() {
        queue_icon_fetch(app, ctx, id, icon_url, false);
    }
}

fn spawn_detail_load(
    ctx: &Ctx,
    gen: u64,
    id: String,
    name: String,
    scope: Scope,
    has_cached_detail: bool,
    has_cached_perms: bool,
) {
    if !has_cached_detail {
        let tx = ctx.tx.clone();
        let http = ctx.http.clone();
        let id_http = id.clone();
        tokio::spawn(async move {
            let (remote, verification) =
                tokio::join!(http.app_detail(&id_http), http.verification(&id_http));
            if let Ok(mut detail) = remote {
                if let Ok(v) = verification {
                    detail.verification = Some(v);
                }
                let _ = tx.send(Msg::DetailRemote(gen, Box::new(detail)));
            }
        });
    }

    let tx_local = ctx.tx.clone();
    let id_local = id.clone();
    tokio::spawn(async move {
        let status = flatpak::installed_status(&id_local).await;
        if status.installed {
            let _ = tx_local.send(Msg::DetailStatus(gen, status.clone()));
            let (location, perms) = tokio::join!(
                flatpak::install_location(&id_local),
                async {
                    if has_cached_perms {
                        None
                    } else {
                        Some(flatpak::permissions(&id_local, true, scope).await)
                    }
                }
            );
            if let Some(perms) = perms {
                let _ = tx_local.send(Msg::PermissionsDone(gen, id_local.clone(), perms));
            }
            if let Some(loc) = location {
                let app_id = id_local.clone();
                let local_info = tokio::task::spawn_blocking(move || {
                    appstream::load_local_appdata(&loc, &app_id)
                })
                .await
                .ok()
                .flatten();
                if let Some(info) = local_info {
                    let detail = detail_from_local(&id_local, Some(&name), &info, &status);
                    let _ = tx_local.send(Msg::DetailLocal(gen, Box::new(detail), status));
                }
            }
        } else {
            let _ = tx_local.send(Msg::DetailStatus(gen, status));
            if !has_cached_perms {
                let perms = flatpak::permissions(&id_local, false, scope).await;
                let _ = tx_local.send(Msg::PermissionsDone(gen, id_local, perms));
            }
        }
    });

    let tx_remote_info = ctx.tx.clone();
    tokio::spawn(async move {
        if let Ok(info) = flatpak::remote_info(&id, scope).await {
            let _ = tx_remote_info.send(Msg::DetailRemoteInfo(gen, info));
        }
    });
}

fn fetch_detail(app: &mut App, ctx: &Ctx) {
    let Some((id, name)) = app
        .current_app()
        .map(|(id, name)| (id.to_string(), name.to_string()))
    else {
        return;
    };

    app.detail_origin = app.view;
    app.view = View::Search;
    app.focus = Focus::DetailPanel;
    app.clear_detail();

    let cached_detail = app.detail_cache.get(&id).cloned();
    let cached_perms = app.permissions_cache.get(&id).cloned();
    let has_cached_detail = cached_detail.is_some();
    let has_cached_perms = cached_perms.is_some();

    if let Some(perms) = cached_perms {
        app.selected_permissions = perms;
    }

    if let Some(detail) = cached_detail {
        present_detail(app, ctx, detail);
    } else {
        app.show_status(Status::Loading);
    }

    let gen = app.detail_gen;
    spawn_detail_load(
        ctx,
        gen,
        id,
        name,
        app.scope,
        has_cached_detail,
        has_cached_perms,
    );
}
