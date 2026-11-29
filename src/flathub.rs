use reqwest::header::CONTENT_TYPE;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};

use crate::flatpak::ensure_valid_app_id;

const BASE: &str = "https://flathub.org/api/v2";
const MAX_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;
const FEED_PAGE_SIZE: usize = 24;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Feed {
    Trending,
    Popular,
    Updated,
    Games,
    Development,
    Graphics,
    AudioVideo,
    Network,
    Office,
    Utility,
}

impl Feed {
    const ALL: [Feed; 10] = [
        Feed::Trending,
        Feed::Popular,
        Feed::Updated,
        Feed::Games,
        Feed::Development,
        Feed::Graphics,
        Feed::AudioVideo,
        Feed::Network,
        Feed::Office,
        Feed::Utility,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Trending => "Trending",
            Self::Popular => "Popular",
            Self::Updated => "Recently Updated",
            Self::Games => "Games",
            Self::Development => "Development",
            Self::Graphics => "Graphics",
            Self::AudioVideo => "Audio & Video",
            Self::Network => "Network",
            Self::Office => "Office",
            Self::Utility => "Utilities",
        }
    }

    fn path(self) -> &'static str {
        match self {
            Self::Trending => "collection/trending",
            Self::Popular => "collection/popular",
            Self::Updated => "collection/recently-updated",
            Self::Games => "collection/category/game",
            Self::Development => "collection/category/development",
            Self::Graphics => "collection/category/graphics",
            Self::AudioVideo => "collection/category/audiovideo",
            Self::Network => "collection/category/network",
            Self::Office => "collection/category/office",
            Self::Utility => "collection/category/utility",
        }
    }

    pub fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&f| f == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

#[derive(Serialize)]
struct SearchRequest<'a> {
    query: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SearchHit {
    pub name: String,
    pub app_id: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub developer_name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub installs_last_month: Option<f64>,
    #[serde(default)]
    pub verification_verified: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct Verification {
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub website: Option<String>,
    #[serde(default)]
    pub login_name: Option<String>,
    #[serde(default)]
    pub login_provider: Option<String>,
}

impl Verification {
    pub fn label(&self) -> Option<String> {
        if !self.verified {
            return None;
        }
        if let Some(site) = self.website.as_deref().filter(|s| !s.is_empty()) {
            return Some(site.to_string());
        }
        if let Some(login) = self.login_name.as_deref().filter(|s| !s.is_empty()) {
            return match self.login_provider.as_deref().filter(|s| !s.is_empty()) {
                Some(provider) => Some(format!("{provider}:{login}")),
                None => Some(login.to_string()),
            };
        }
        Some("Verified".to_string())
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct AppUrls {
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub vcs_browser: Option<String>,
    #[serde(default)]
    pub bugtracker: Option<String>,
    #[serde(default)]
    pub donation: Option<String>,
}

impl AppUrls {
    pub fn has_links(&self) -> bool {
        [
            self.homepage.as_deref(),
            self.vcs_browser.as_deref(),
            self.bugtracker.as_deref(),
            self.donation.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|u| is_safe_web_url(u.trim()))
    }

    pub fn links(&self) -> Vec<(&'static str, &str)> {
        [
            ("Homepage", self.homepage.as_deref()),
            ("Source", self.vcs_browser.as_deref()),
            ("Bug Tracker", self.bugtracker.as_deref()),
            ("Donate", self.donation.as_deref()),
        ]
        .into_iter()
        .filter_map(|(label, url)| {
            let url = url?.trim();
            is_safe_web_url(url).then_some((label, url))
        })
        .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub date: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    hits: Vec<SearchHit>,
}

#[derive(Debug, Clone, Deserialize)]
struct Release {
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default, deserialize_with = "de_opt_i64")]
    timestamp: Option<i64>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Screenshot {
    #[serde(default)]
    sizes: Vec<ScreenshotSize>,
}

#[derive(Debug, Clone, Deserialize)]
struct ScreenshotSize {
    src: String,
    #[serde(default, deserialize_with = "de_opt_u32")]
    width: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppDetail {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub project_license: Option<String>,
    #[serde(default)]
    pub developer_name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub urls: AppUrls,
    #[serde(default)]
    releases: Option<Vec<Release>>,
    #[serde(default, rename = "screenshots")]
    screenshots_raw: Option<Vec<Screenshot>>,
    #[serde(skip)]
    pub screenshots: Vec<String>,
    #[serde(skip)]
    pub version: Option<String>,
    #[serde(skip)]
    pub size: Option<String>,
    #[serde(skip)]
    pub verification: Option<Verification>,
    #[serde(skip)]
    pub recent_releases: Vec<ReleaseInfo>,
}

impl AppDetail {
    pub fn from_local(
        id: &str,
        name: String,
        info: &crate::appstream::AppstreamInfo,
        version: Option<String>,
        size: Option<String>,
    ) -> AppDetail {
        AppDetail {
            id: id.to_string(),
            name,
            summary: info.summary.clone(),
            description: info.description.clone(),
            project_license: info.license.clone(),
            developer_name: info.developer.clone(),
            icon: None,
            urls: AppUrls {
                homepage: info.homepage.clone(),
                ..AppUrls::default()
            },
            releases: None,
            screenshots_raw: None,
            screenshots: info
                .screenshots
                .iter()
                .filter(|url| is_allowed_image_url(url))
                .cloned()
                .collect(),
            version,
            size,
            verification: None,
            recent_releases: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NumOrStr {
    Int(i64),
    Str(String),
}

fn de_opt_u32<'de, D>(de: D) -> Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match Option::<NumOrStr>::deserialize(de)? {
        Some(NumOrStr::Int(n)) => u32::try_from(n).ok(),
        Some(NumOrStr::Str(s)) => s.trim().parse().ok(),
        None => None,
    })
}

fn de_opt_i64<'de, D>(de: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match Option::<NumOrStr>::deserialize(de)? {
        Some(NumOrStr::Int(n)) => Some(n),
        Some(NumOrStr::Str(s)) => s.trim().parse().ok(),
        None => None,
    })
}

pub fn format_unix_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn is_safe_web_url(url: &str) -> bool {
    if url.chars().any(char::is_control) {
        return false;
    }
    match reqwest::Url::parse(url) {
        Ok(u) => matches!(u.scheme(), "https" | "http") && u.host_str().is_some(),
        Err(_) => false,
    }
}

pub fn is_allowed_image_url(url: &str) -> bool {
    match reqwest::Url::parse(url) {
        Ok(u) => is_allowed_url(&u),
        Err(_) => false,
    }
}

fn is_allowed_url(u: &reqwest::Url) -> bool {
    u.scheme() == "https"
        && u.port().is_none()
        && u.username().is_empty()
        && u.password().is_none()
        && matches!(u.host_str(), Some(h) if h == "flathub.org" || h.ends_with(".flathub.org"))
}

pub struct FlathubClient {
    http: reqwest::Client,
}

impl FlathubClient {
    pub fn new() -> Self {
        let redirect_policy = Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if !is_allowed_url(attempt.url()) {
                attempt.error("redirect to disallowed host")
            } else {
                attempt.follow()
            }
        });

        Self {
            http: reqwest::Client::builder()
                .user_agent("flatty/0.1")
                .timeout(std::time::Duration::from_secs(15))
                .redirect(redirect_policy)
                .build()
                .expect("failed to build HTTP client"),
        }
    }

    pub async fn search(&self, query: &str) -> crate::Result<Vec<SearchHit>> {
        let payload = serde_json::to_vec(&SearchRequest { query })?;
        let resp = self
            .http
            .post(format!("{BASE}/search"))
            .header(CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await?
            .error_for_status()?;

        let bytes = read_body(resp, MAX_JSON_BYTES).await?;
        parse_json::<SearchResponse>(&bytes).map(|r| r.hits)
    }

    pub async fn collection(&self, feed: Feed) -> crate::Result<Vec<SearchHit>> {
        let url = format!("{BASE}/{}?page=1&per_page={FEED_PAGE_SIZE}", feed.path());
        let resp = self.http.get(url).send().await?.error_for_status()?;
        let bytes = read_body(resp, MAX_JSON_BYTES).await?;
        parse_json::<SearchResponse>(&bytes).map(|r| r.hits)
    }

    pub async fn app_detail(&self, app_id: &str) -> crate::Result<AppDetail> {
        ensure_valid_app_id(app_id)?;
        let mut url = reqwest::Url::parse(BASE)?;
        url.path_segments_mut()
            .map_err(|_| "cannot construct appstream URL")?
            .push("appstream")
            .push(app_id);

        let resp = self.http.get(url).send().await?.error_for_status()?;
        let bytes = read_body(resp, MAX_JSON_BYTES).await?;
        parse_app_detail(&bytes)
    }

    pub async fn verification(&self, app_id: &str) -> crate::Result<Verification> {
        ensure_valid_app_id(app_id)?;
        let mut url = reqwest::Url::parse(BASE)?;
        url.path_segments_mut()
            .map_err(|_| "cannot construct verification URL")?
            .push("verification")
            .push(app_id)
            .push("status");

        let resp = self.http.get(url).send().await?.error_for_status()?;
        let bytes = read_body(resp, MAX_JSON_BYTES).await?;
        parse_json(&bytes)
    }

    pub async fn fetch_bytes(&self, url: &str) -> crate::Result<Vec<u8>> {
        if !is_allowed_image_url(url) {
            return Err(format!("refusing to fetch image from non-Flathub host: {url}").into());
        }

        let resp = self.http.get(url).send().await?.error_for_status()?;
        if !is_allowed_url(resp.url()) {
            return Err(format!(
                "refusing image redirected to non-Flathub host: {}",
                resp.url()
            )
            .into());
        }
        read_body(resp, MAX_IMAGE_BYTES).await
    }
}

async fn read_body(mut resp: reqwest::Response, max_bytes: u64) -> crate::Result<Vec<u8>> {
    if resp.content_length().is_some_and(|len| len > max_bytes) {
        return Err(format!("response exceeds {max_bytes} bytes").into());
    }

    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if buf.len().saturating_add(chunk.len()) > max_bytes as usize {
            return Err(format!("response exceeds {max_bytes} bytes").into());
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn parse_json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> crate::Result<T> {
    serde_json::from_slice(bytes).map_err(|e| {
        let snippet = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]);
        format!("JSON parse error: {e} — body: {snippet}").into()
    })
}

fn parse_app_detail(bytes: &[u8]) -> crate::Result<AppDetail> {
    let mut detail: AppDetail = parse_json(bytes)?;

    detail.version = detail
        .releases
        .as_deref()
        .and_then(|releases| releases.first())
        .and_then(|release| release.version.clone());

    detail.recent_releases = detail
        .releases
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|r| {
            let version = r.version.clone().filter(|v| !v.is_empty())?;
            let date = r
                .date
                .clone()
                .filter(|d| !d.is_empty())
                .or_else(|| r.timestamp.map(format_unix_date));
            let description = r.description.clone().filter(|d| !d.trim().is_empty());
            Some(ReleaseInfo {
                version,
                date,
                description,
            })
        })
        .take(5)
        .collect();

    detail.screenshots = detail
        .screenshots_raw
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|shot| {
            shot.sizes
                .iter()
                .max_by_key(|size| size.width.unwrap_or(0))
                .map(|size| size.src.clone())
        })
        .collect();

    Ok(detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_app_detail_extracts_latest_release_version() {
        let body = br#"{"id":"org.mozilla.firefox","name":"Firefox",
            "urls":{"homepage":"https://mozilla.org","bugtracker":"https://bugzilla.mozilla.org"},
            "releases":[{"type":"stable","version":"160.0","timestamp":"1704067200","description":"<p>Faster</p>"}]}"#;
        let detail = parse_app_detail(body).unwrap();
        assert_eq!(detail.id, "org.mozilla.firefox");
        assert_eq!(detail.version.as_deref(), Some("160.0"));
        assert_eq!(detail.size, None);
        assert_eq!(detail.recent_releases.len(), 1);
        assert_eq!(detail.recent_releases[0].date.as_deref(), Some("2024-01-01"));
        assert_eq!(detail.urls.links().len(), 2);
    }

    #[test]
    fn parse_app_detail_without_releases_leaves_version_empty() {
        let body = br#"{"id":"org.foo.Bar","name":"Foo","releases":null}"#;
        let detail = parse_app_detail(body).unwrap();
        assert_eq!(detail.version, None);
        assert!(detail.recent_releases.is_empty());
    }

    #[test]
    fn parse_app_detail_tolerates_release_without_version() {
        let body = br#"{"id":"org.foo.Bar","name":"Foo","releases":[{}]}"#;
        let detail = parse_app_detail(body).unwrap();
        assert_eq!(detail.version, None);
    }

    #[test]
    fn parse_app_detail_picks_widest_screenshot_size() {
        let body = br#"{"id":"org.foo.Bar","name":"Foo","screenshots":[
            {"sizes":[{"src":"a.png","width":"624"},{"src":"a_big.png","width":"1248"}],"caption":null},
            {"sizes":[{"src":"b.png","width":752}]}
        ]}"#;
        let detail = parse_app_detail(body).unwrap();
        assert_eq!(detail.screenshots, ["a_big.png", "b.png"]);
    }

    #[test]
    fn parse_app_detail_without_screenshots_is_empty() {
        let body = br#"{"id":"org.foo.Bar","name":"Foo","screenshots":null}"#;
        let detail = parse_app_detail(body).unwrap();
        assert!(detail.screenshots.is_empty());
    }

    #[test]
    fn image_urls_are_restricted_to_flathub_over_https() {
        assert!(is_allowed_image_url("https://dl.flathub.org/media/icon.png"));
        assert!(is_allowed_image_url("https://flathub.org/media/icon.png"));
        assert!(!is_allowed_image_url("http://dl.flathub.org/media/icon.png"));
        assert!(!is_allowed_image_url("https://dl.flathub.org:8443/media/icon.png"));
        assert!(!is_allowed_image_url("https://user@flathub.org/media/icon.png"));
        assert!(!is_allowed_image_url("https://evil.example/icon.png"));
        assert!(!is_allowed_image_url("https://dl.flathub.org.evil.example/icon.png"));
        assert!(!is_allowed_image_url("file:///etc/passwd"));
        assert!(!is_allowed_image_url("not-a-url"));
    }

    #[test]
    fn safe_web_urls_only_allow_http_and_https() {
        assert!(is_safe_web_url("https://example.org/app"));
        assert!(is_safe_web_url("http://example.org"));
        assert!(!is_safe_web_url("file:///etc/passwd"));
        assert!(!is_safe_web_url("javascript:alert(1)"));
        assert!(!is_safe_web_url("--flag"));
    }

    #[test]
    fn format_unix_date_converts_epoch_timestamps() {
        assert_eq!(format_unix_date(0), "1970-01-01");
        assert_eq!(format_unix_date(1_704_067_200), "2024-01-01");
    }

    #[test]
    fn feed_cycles_cleanly() {
        assert_eq!(Feed::Trending.prev().next(), Feed::Trending);
        assert_eq!(Feed::Utility.next(), Feed::Trending);
    }

    #[test]
    fn verification_formats_website_and_login_badges() {
        let v: Verification = serde_json::from_str(
            r#"{"verified":true,"method":"website","website":"mozilla.org"}"#,
        )
        .unwrap();
        assert_eq!(v.label().as_deref(), Some("mozilla.org"));

        let v2: Verification = serde_json::from_str(
            r#"{"verified":true,"method":"login_provider","login_provider":"github","login_name":"flatty"}"#,
        )
        .unwrap();
        assert_eq!(v2.label().as_deref(), Some("github:flatty"));

        let v3: Verification = serde_json::from_str(r#"{"verified":false}"#).unwrap();
        assert_eq!(v3.label(), None);
    }
}
