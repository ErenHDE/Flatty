use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use image::DynamicImage;
use ratatui_image::{protocol::StatefulProtocol, FontSize};
use tokio::sync::oneshot;

use crate::bundle::BundlePreview;
use crate::flathub::{AppDetail, Feed, SearchHit};
use crate::flatpak::{FileEntry, FlatpakApp, OpProgress, Permission, Remote, Scope};

pub struct Screenshot {
    pub proto: StatefulProtocol,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    SearchBox,
    ResultList,
    DetailPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Search,
    Installed,
    Updates,
    Files,
    Remotes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Install,
    InstallLocal,
    Uninstall,
    CleanUnused,
    Update,
    UpdateAll,
    AddFlathub,
    RemoveRemote,
}

#[derive(Debug, Clone)]
pub struct PendingOp {
    pub op: Operation,
    pub app_id: Option<String>,
    pub delete_data: bool,
    pub scope: Scope,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Idle,
    Loading,
    Running(Operation),
    Success(String),
    Error(String),
}

pub struct App {
    pub view: View,
    pub focus: Focus,
    pub scope: Scope,

    pub query: String,
    pub query_cursor: usize,
    pub feed: Feed,
    pub showing_feed: bool,
    pub search_results: Vec<SearchHit>,
    pub selected_index: usize,

    pub selected_detail: Option<AppDetail>,
    pub selected_is_installed: bool,
    pub selected_update_available: bool,
    pub installed_commit: Option<String>,
    pub installed_version: Option<String>,
    pub remote_commit: Option<String>,
    pub remote_version: Option<String>,
    pub selected_permissions: Vec<Permission>,
    pub show_permissions: bool,
    pub permissions_scroll: u16,
    pub show_links: bool,
    pub links_index: usize,
    pub detail_origin: View,
    pub selected_icon: Option<StatefulProtocol>,
    pub selected_about: String,
    pub icon_images: HashMap<String, DynamicImage>,
    pub list_icons: HashMap<String, StatefulProtocol>,
    pub in_flight_icons: HashSet<String>,
    pub detail_cache: HashMap<String, AppDetail>,
    pub permissions_cache: HashMap<String, Vec<Permission>>,
    pub feed_cache: HashMap<Feed, Vec<SearchHit>>,
    pub selected_screenshots: Vec<Option<Screenshot>>,
    pub selected_screenshot_urls: Vec<String>,
    pub screenshot_requested: Vec<bool>,
    pub screenshot_index: usize,
    pub about_scroll: u16,
    pub font_size: FontSize,

    pub installed: Vec<FlatpakApp>,
    pub installed_index: usize,

    pub updates: Vec<FlatpakApp>,
    pub updates_index: usize,

    pub remotes: Vec<Remote>,
    pub remotes_index: usize,

    pub files_dir: PathBuf,
    pub file_entries: Vec<FileEntry>,
    pub files_index: usize,
    pub pending_bundle: Option<PathBuf>,
    pub pending_select_file: Option<PathBuf>,

    pub bundle_preview: Option<BundlePreview>,
    pub bundle_preview_path: Option<PathBuf>,
    pub bundle_preview_icon: Option<StatefulProtocol>,
    pub bundle_about_scroll: u16,
    pub bundle_gen: u64,

    pub search_gen: u64,
    pub detail_gen: u64,
    pub list_gen: u64,

    pub status: Status,
    pub show_error: bool,
    pub op_progress: Option<OpProgress>,
    pub op_cancel: Option<oneshot::Sender<()>>,
    pub confirm: Option<PendingOp>,
    pub should_quit: bool,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self {
            view: View::Search,
            focus: Focus::ResultList,
            scope: Scope::User,
            query: String::new(),
            query_cursor: 0,
            feed: Feed::Trending,
            showing_feed: true,
            search_results: Vec::new(),
            selected_index: 0,
            selected_detail: None,
            selected_is_installed: false,
            selected_update_available: false,
            installed_commit: None,
            installed_version: None,
            remote_commit: None,
            remote_version: None,
            selected_permissions: Vec::new(),
            show_permissions: false,
            permissions_scroll: 0,
            show_links: false,
            links_index: 0,
            detail_origin: View::Search,
            selected_icon: None,
            selected_about: String::new(),
            icon_images: HashMap::new(),
            list_icons: HashMap::new(),
            in_flight_icons: HashSet::new(),
            detail_cache: HashMap::new(),
            permissions_cache: HashMap::new(),
            feed_cache: HashMap::new(),
            selected_screenshots: Vec::new(),
            selected_screenshot_urls: Vec::new(),
            screenshot_requested: Vec::new(),
            screenshot_index: 0,
            about_scroll: 0,
            font_size: FontSize::new(8, 16),
            installed: Vec::new(),
            installed_index: 0,
            updates: Vec::new(),
            updates_index: 0,
            remotes: Vec::new(),
            remotes_index: 0,
            files_dir: PathBuf::new(),
            file_entries: Vec::new(),
            files_index: 0,
            pending_bundle: None,
            pending_select_file: None,
            bundle_preview: None,
            bundle_preview_path: None,
            bundle_preview_icon: None,
            bundle_about_scroll: 0,
            bundle_gen: 0,
            search_gen: 0,
            detail_gen: 0,
            list_gen: 0,
            status: Status::Idle,
            show_error: false,
            op_progress: None,
            op_cancel: None,
            confirm: None,
            should_quit: false,
        }
    }

    fn active_cursor(&mut self) -> (&mut usize, usize) {
        match self.view {
            View::Search => (&mut self.selected_index, self.search_results.len()),
            View::Installed => (&mut self.installed_index, self.installed.len()),
            View::Updates => (&mut self.updates_index, self.updates.len()),
            View::Files => (&mut self.files_index, self.file_entries.len()),
            View::Remotes => (&mut self.remotes_index, self.remotes.len()),
        }
    }

    pub fn list_down(&mut self) {
        let (idx, len) = self.active_cursor();
        if len > 0 {
            *idx = (*idx + 1).min(len - 1);
        }
    }

    pub fn list_up(&mut self) {
        let (idx, _) = self.active_cursor();
        *idx = idx.saturating_sub(1);
    }

    pub fn list_page_down(&mut self, step: usize) {
        let (idx, len) = self.active_cursor();
        if len > 0 {
            *idx = (*idx + step).min(len - 1);
        }
    }

    pub fn list_page_up(&mut self, step: usize) {
        let (idx, _) = self.active_cursor();
        *idx = idx.saturating_sub(step);
    }

    pub fn list_home(&mut self) {
        let (idx, _) = self.active_cursor();
        *idx = 0;
    }

    pub fn list_end(&mut self) {
        let (idx, len) = self.active_cursor();
        if len > 0 {
            *idx = len - 1;
        }
    }

    fn query_byte_index(&self, char_idx: usize) -> usize {
        self.query
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.query.len())
    }

    pub fn set_query(&mut self, q: String) {
        self.query_cursor = q.chars().count();
        self.query = q;
    }

    pub fn query_insert(&mut self, ch: char) {
        let byte_idx = self.query_byte_index(self.query_cursor);
        self.query.insert(byte_idx, ch);
        self.query_cursor += 1;
    }

    pub fn query_backspace(&mut self) {
        if self.query_cursor == 0 {
            return;
        }
        let end = self.query_byte_index(self.query_cursor);
        self.query_cursor -= 1;
        let start = self.query_byte_index(self.query_cursor);
        self.query.drain(start..end);
    }

    pub fn query_delete(&mut self) {
        let len = self.query.chars().count();
        if self.query_cursor >= len {
            return;
        }
        let start = self.query_byte_index(self.query_cursor);
        let end = self.query_byte_index(self.query_cursor + 1);
        self.query.drain(start..end);
    }

    pub fn query_clear(&mut self) {
        self.query.clear();
        self.query_cursor = 0;
    }

    pub fn query_delete_word(&mut self) {
        if self.query_cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.query.chars().collect();
        let mut target = self.query_cursor;
        while target > 0 && chars[target - 1].is_whitespace() {
            target -= 1;
        }
        while target > 0 && !chars[target - 1].is_whitespace() {
            target -= 1;
        }
        let start = self.query_byte_index(target);
        let end = self.query_byte_index(self.query_cursor);
        self.query.drain(start..end);
        self.query_cursor = target;
    }

    pub fn query_left(&mut self) {
        self.query_cursor = self.query_cursor.saturating_sub(1);
    }

    pub fn query_right(&mut self) {
        let len = self.query.chars().count();
        if self.query_cursor < len {
            self.query_cursor += 1;
        }
    }

    pub fn query_home(&mut self) {
        self.query_cursor = 0;
    }

    pub fn query_end(&mut self) {
        self.query_cursor = self.query.chars().count();
    }

    pub fn scroll_bundle_about(&mut self, delta: i32) {
        self.bundle_about_scroll = (self.bundle_about_scroll as i32 + delta).max(0) as u16;
    }

    pub fn screenshot_prev(&mut self) {
        self.screenshot_index = self.screenshot_index.saturating_sub(1);
    }

    pub fn screenshot_next(&mut self) {
        if self.screenshot_index + 1 < self.selected_screenshots.len() {
            self.screenshot_index += 1;
        }
    }

    pub fn scroll_about(&mut self, delta: i32) {
        self.about_scroll = (self.about_scroll as i32 + delta).max(0) as u16;
    }

    pub fn scroll_permissions(&mut self, delta: i32) {
        self.permissions_scroll = (self.permissions_scroll as i32 + delta).max(0) as u16;
    }

    pub fn cancel_op(&mut self) {
        if let Some(tx) = self.op_cancel.take() {
            let _ = tx.send(());
        }
    }

    pub fn current_app(&self) -> Option<(&str, &str)> {
        match self.view {
            View::Search => self
                .search_results
                .get(self.selected_index)
                .map(|h| (h.app_id.as_str(), h.name.as_str())),
            View::Installed => self
                .installed
                .get(self.installed_index)
                .map(|a| (a.app_id.as_str(), a.name.as_str())),
            View::Updates => self
                .updates
                .get(self.updates_index)
                .map(|a| (a.app_id.as_str(), a.name.as_str())),
            View::Files | View::Remotes => None,
        }
    }

    pub fn show_status(&mut self, status: Status) {
        if !matches!(self.status, Status::Running(_)) {
            self.status = status;
        }
    }

    pub fn finish_loading(&mut self) {
        if self.status == Status::Loading {
            self.status = Status::Idle;
        }
    }

    pub fn clear_detail(&mut self) {
        self.detail_gen += 1;
        self.selected_detail = None;
        self.selected_is_installed = false;
        self.selected_update_available = false;
        self.installed_commit = None;
        self.installed_version = None;
        self.remote_commit = None;
        self.remote_version = None;
        self.selected_permissions.clear();
        self.show_permissions = false;
        self.permissions_scroll = 0;
        self.show_links = false;
        self.links_index = 0;
        self.selected_icon = None;
        self.selected_about.clear();
        self.selected_screenshots.clear();
        self.selected_screenshot_urls.clear();
        self.screenshot_requested.clear();
        self.screenshot_index = 0;
        self.about_scroll = 0;
    }

    pub fn recompute_update_available(&mut self) {
        self.selected_update_available = if !self.selected_is_installed {
            false
        } else {
            match (self.installed_commit.as_deref(), self.remote_commit.as_deref()) {
                (Some(installed), Some(remote)) => installed != remote,
                _ => match (
                    self.installed_version.as_deref(),
                    self.remote_version.as_deref(),
                ) {
                    (Some(installed), Some(remote)) => installed != remote,
                    _ => false,
                },
            }
        };
    }

    pub fn clear_bundle_preview(&mut self) {
        self.bundle_gen += 1;
        self.bundle_preview = None;
        self.bundle_preview_path = None;
        self.bundle_preview_icon = None;
        self.bundle_about_scroll = 0;
    }
}
