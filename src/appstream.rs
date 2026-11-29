use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use flate2::read::GzDecoder;

use crate::flatpak::is_valid_app_id;

const MAX_XML_BYTES: u64 = 4 * 1024 * 1024;
const ICON_SIZES: [&str; 4] = ["256x256", "128x128", "64x64", "48x48"];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppstreamInfo {
    pub name: Option<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub developer: Option<String>,
    pub license: Option<String>,
    pub version: Option<String>,
    pub homepage: Option<String>,
    pub screenshots: Vec<String>,
}

pub fn unescape_xml(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

pub fn gunzip(data: &[u8]) -> Option<String> {
    let mut out = String::new();
    GzDecoder::new(data)
        .take(MAX_XML_BYTES)
        .read_to_string(&mut out)
        .ok()?;
    Some(out)
}

pub fn local_icon(location: &Path, app_id: &str) -> Option<PathBuf> {
    if !is_valid_app_id(app_id) {
        return None;
    }
    ICON_SIZES.iter().find_map(|size| {
        let path = location
            .join("files/share/app-info/icons/flatpak")
            .join(size)
            .join(format!("{app_id}.png"));
        path.is_file().then_some(path)
    })
}

pub fn load_local_appdata(location: &Path, app_id: &str) -> Option<AppstreamInfo> {
    if !is_valid_app_id(app_id) {
        return None;
    }
    let xml_path = location
        .join("files/share/app-info/xmls")
        .join(format!("{app_id}.xml.gz"));
    let file = File::open(xml_path).ok()?;
    let mut raw = Vec::new();
    file.take(MAX_XML_BYTES).read_to_end(&mut raw).ok()?;
    let xml = gunzip(&raw)?;
    Some(parse(&xml))
}

struct Tag {
    name: String,
    version: Option<String>,
    url_type: Option<String>,
    closing: bool,
    self_closing: bool,
}

fn parse_attribute(input: &str, wanted: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let target = format!("{wanted}={quote}");
        let mut rest = input;
        while let Some(pos) = rest.find(&target) {
            let at_boundary = rest[..pos]
                .chars()
                .next_back()
                .is_none_or(char::is_whitespace);
            if at_boundary {
                let inner = &rest[pos + target.len()..];
                let end = inner.find(quote)?;
                return Some(unescape_xml(&inner[..end]));
            }
            rest = &rest[pos + target.len()..];
        }
    }
    None
}

fn parse_tag(source: &str) -> Tag {
    let trimmed = source.trim();
    let closing = trimmed.starts_with('/');
    let body = trimmed.trim_start_matches('/');
    let self_closing = body.ends_with('/');
    let body = body.trim_end_matches('/').trim();

    let mut parts = body.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("").to_string();
    let attrs = parts.next().unwrap_or("");
    let version = parse_attribute(attrs, "version").filter(|v| !v.is_empty());
    let url_type = parse_attribute(attrs, "type").filter(|v| !v.is_empty());

    Tag {
        name,
        version,
        url_type,
        closing,
        self_closing,
    }
}

pub fn parse(xml: &str) -> AppstreamInfo {
    let mut info = AppstreamInfo::default();
    let mut stack: Vec<String> = Vec::new();
    let mut in_component = false;
    let mut description_open = false;
    let mut description_start = 0usize;
    let mut shot_image_taken = false;
    let mut in_homepage_url = false;

    let mut pos = 0usize;
    while let Some(offset) = xml[pos..].find('<') {
        let text = &xml[pos..pos + offset];
        let tag_start = pos + offset;
        if in_component && !text.trim().is_empty() {
            if in_homepage_url {
                info.homepage.get_or_insert_with(|| unescape_xml(text.trim()));
            } else {
                capture_text(&mut info, &stack, text.trim(), &mut shot_image_taken);
            }
        }

        let Some(rel) = xml[tag_start..].find('>') else {
            break;
        };
        let source = &xml[tag_start + 1..tag_start + rel];
        pos = tag_start + rel + 1;

        if source.starts_with('!') || source.starts_with('?') {
            continue;
        }

        let tag = parse_tag(source);

        if tag.name == "component" {
            if tag.closing {
                if in_component {
                    break;
                }
            } else if !tag.self_closing {
                in_component = true;
            }
            continue;
        }

        if !in_component {
            continue;
        }

        if tag.closing {
            if tag.name == "description" && description_open {
                description_open = false;
                if info.description.is_none() {
                    info.description = Some(xml[description_start..tag_start].trim().to_string());
                }
            }
            if tag.name == "screenshot" {
                shot_image_taken = false;
            }
            if tag.name == "url" {
                in_homepage_url = false;
            }
            if let Some(idx) = stack.iter().rposition(|t| t == &tag.name) {
                stack.truncate(idx);
            }
        } else {
            if tag.name == "description" {
                description_open = true;
                description_start = pos;
            }
            if tag.name == "url" && tag.url_type.as_deref() == Some("homepage") && !tag.self_closing {
                in_homepage_url = true;
            }
            if tag.name == "release" && info.version.is_none() {
                info.version = tag.version;
            }
            if !tag.self_closing {
                stack.push(tag.name);
            }
        }
    }

    info
}

fn capture_text(
    info: &mut AppstreamInfo,
    path: &[String],
    text: &str,
    shot_image_taken: &mut bool,
) {
    let decoded = || unescape_xml(text);
    match path.join("/").as_str() {
        "name" => {
            info.name.get_or_insert_with(decoded);
        }
        "summary" => {
            info.summary.get_or_insert_with(decoded);
        }
        "project_license" => {
            info.license.get_or_insert_with(decoded);
        }
        "developer_name" | "developer/name" => {
            info.developer.get_or_insert_with(decoded);
        }
        "screenshots/screenshot/image" if !*shot_image_taken => {
            *shot_image_taken = true;
            info.screenshots.push(decoded());
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<components version="1.0">
  <component type="desktop-application">
    <id>dk.nikse.subtitleedit</id>
    <name>Subtitle Edit</name>
    <summary>A free, open source subtitle editor</summary>
    <project_license>MIT</project_license>
    <description>
      <p>
      Subtitle Edit is a powerful, free and open source subtitle editor.
    </p>
      <ul>
        <li>Create and convert subtitles</li>
        <li>Sync subtitles to video</li>
      </ul>
    </description>
    <developer id="dk.nikse">
      <name>Nikolaj Olsson</name>
    </developer>
    <launchable type="desktop-id">dk.nikse.subtitleedit.desktop</launchable>
    <url type="homepage">https://subtitleedit.github.io/</url>
    <releases>
      <release version="5.4.0" date="2026-11-06"/>
      <release version="5.3.0" date="2026-08-01"/>
    </releases>
    <screenshots>
      <screenshot type="default">
        <image type="source" width="1426" height="746">https://subtitleedit.github.io/shot-main.png</image>
        <image type="thumbnail" width="800">https://subtitleedit.github.io/shot-main-small.png</image>
      </screenshot>
      <screenshot>
        <image type="source" width="800" height="600">https://subtitleedit.github.io/shot-second.png</image>
      </screenshot>
    </screenshots>
  </component>
</components>
"#;

    #[test]
    fn extracts_core_fields_from_appstream_xml() {
        let info = parse(XML);
        assert_eq!(info.name.as_deref(), Some("Subtitle Edit"));
        assert_eq!(
            info.summary.as_deref(),
            Some("A free, open source subtitle editor")
        );
        assert_eq!(info.license.as_deref(), Some("MIT"));
        assert_eq!(info.developer.as_deref(), Some("Nikolaj Olsson"));
        assert_eq!(info.version.as_deref(), Some("5.4.0"));
        assert_eq!(
            info.homepage.as_deref(),
            Some("https://subtitleedit.github.io/")
        );
        assert_eq!(
            info.screenshots,
            [
                "https://subtitleedit.github.io/shot-main.png",
                "https://subtitleedit.github.io/shot-second.png"
            ]
        );
        let description = info.description.unwrap_or_default();
        assert!(description.contains("<p>"));
        assert!(description.contains("Subtitle Edit is a powerful"));
        assert!(description.contains("<li>Create and convert subtitles</li>"));
    }

    #[test]
    fn handles_developer_name_fallback_and_entities() {
        let xml = "<components><component type=\"desktop-application\">\
                   <id>org.foo.Bar</id><name>Foo &amp; Bar</name><developer_name>A &amp;lt; B</developer_name>\
                   </component></components>";
        let info = parse(xml);
        assert_eq!(info.name.as_deref(), Some("Foo & Bar"));
        assert_eq!(info.developer.as_deref(), Some("A &lt; B"));
    }

    #[test]
    fn rejects_traversal_app_ids_in_local_paths() {
        assert!(local_icon(Path::new("/tmp"), "../etc/passwd").is_none());
        assert!(load_local_appdata(Path::new("/tmp"), "../etc/passwd").is_none());
    }

    #[test]
    fn empty_xml_yields_default() {
        assert_eq!(parse(""), AppstreamInfo::default());
    }
}
