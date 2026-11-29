use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use crate::appstream::{self, AppstreamInfo};
use crate::flatpak::is_valid_app_id;
use crate::gvariant;

const MAX_REF_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct BundlePreview {
    pub app_id: String,
    pub name: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub developer: Option<String>,
    pub license: Option<String>,
    pub version: Option<String>,
    pub icon: Option<Vec<u8>>,
    pub icon_url: Option<String>,
}

pub fn read_preview(path: &Path) -> crate::Result<BundlePreview> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("flatpak") => read_bundle(path),
        Some("flatpakref") => read_flatpakref(path),
        _ => Err(format!("unsupported bundle file: {}", path.display()).into()),
    }
}

fn read_bundle(path: &Path) -> crate::Result<BundlePreview> {
    let file =
        File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let total = file
        .metadata()
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?
        .len();
    let mut reader = BufReader::new(file);

    let entries =
        gvariant::read_superblock_dict(&mut reader, total, &["ref", "appdata", "icon-128"])
            .ok_or_else(|| format!("not a valid flatpak bundle: {}", path.display()))?;

    let ref_str = entries
        .iter()
        .find(|e| e.key == "ref")
        .and_then(|e| e.value.as_str())
        .ok_or_else(|| format!("bundle has no ref: {}", path.display()))?;
    let app_id = app_id_from_ref(ref_str)
        .ok_or_else(|| format!("bundle has invalid ref: {ref_str}"))?;

    let info = entries
        .iter()
        .find(|e| e.key == "appdata")
        .and_then(|e| e.value.as_bytes())
        .and_then(appstream::gunzip)
        .map(|xml| appstream::parse(&xml))
        .unwrap_or_default();

    let icon = entries
        .iter()
        .find(|e| e.key == "icon-128")
        .or_else(|| entries.iter().find(|e| e.key == "icon-64"))
        .and_then(|e| e.value.as_bytes())
        .filter(|b| !b.is_empty())
        .map(|b| b.to_vec());

    Ok(preview_from_appstream(app_id, &info, icon))
}

fn read_flatpakref(path: &Path) -> crate::Result<BundlePreview> {
    let file =
        File::open(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_REF_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let keys = parse_keyfile(&text);

    let app_id = flatpakref_value(&keys, "name")
        .filter(|id| is_valid_app_id(id))
        .ok_or_else(|| format!("flatpakref has no valid Name: {}", path.display()))?;

    Ok(BundlePreview {
        name: flatpakref_value(&keys, "title").unwrap_or_else(|| app_id.clone()),
        summary: flatpakref_value(&keys, "comment"),
        description: flatpakref_value(&keys, "description"),
        icon_url: flatpakref_value(&keys, "icon"),
        app_id,
        ..BundlePreview::default()
    })
}

fn flatpakref_value(keys: &[(String, String)], name: &str) -> Option<String> {
    keys.iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
}

fn parse_keyfile(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty()
                || line.starts_with('#')
                || line.starts_with(';')
                || line.starts_with('[')
            {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_lowercase(), value.trim().to_string()))
        })
        .collect()
}

fn app_id_from_ref(ref_str: &str) -> Option<String> {
    let mut parts = ref_str.split('/');
    if parts.next()? != "app" {
        return None;
    }
    let id = parts.next()?;
    is_valid_app_id(id).then(|| id.to_string())
}

fn preview_from_appstream(
    app_id: String,
    info: &AppstreamInfo,
    icon: Option<Vec<u8>>,
) -> BundlePreview {
    BundlePreview {
        name: info.name.clone().unwrap_or_else(|| app_id.clone()),
        app_id,
        summary: info.summary.clone(),
        description: info.description.clone(),
        developer: info.developer.clone(),
        license: info.license.clone(),
        version: info.version.clone(),
        icon,
        icon_url: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_id_from_ref_extracts_application_id() {
        assert_eq!(
            app_id_from_ref("app/dk.nikse.subtitleedit/x86_64/master"),
            Some("dk.nikse.subtitleedit".to_string())
        );
        assert_eq!(app_id_from_ref("runtime/org.gnome.Platform/x86_64/48"), None);
        assert_eq!(app_id_from_ref("app/../evil/x86_64/stable"), None);
        assert_eq!(app_id_from_ref("garbage"), None);
    }

    #[test]
    fn flatpakref_preview_reads_display_fields() {
        let dir = std::env::temp_dir().join(format!("flatty-ref-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("demo.flatpakref");
        std::fs::write(
            &path,
            "[Flatpak Ref]\nTitle=Demo App\nName=com.example.Demo\nBranch=stable\n\
             Comment=A demo application\nIcon=https://dl.flathub.org/com.example.Demo.png\n\
             Url=https://dl.flathub.org/repo/\nIsRuntime=false\n",
        )
        .unwrap();

        let preview = read_preview(&path).unwrap();
        assert_eq!(preview.app_id, "com.example.Demo");
        assert_eq!(preview.name, "Demo App");
        assert_eq!(preview.summary.as_deref(), Some("A demo application"));
        assert_eq!(
            preview.icon_url.as_deref(),
            Some("https://dl.flathub.org/com.example.Demo.png")
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn flatpakref_without_name_fails() {
        let dir = std::env::temp_dir().join(format!("flatty-ref2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.flatpakref");
        std::fs::write(&path, "[Flatpak Ref]\nTitle=Nope\n").unwrap();
        assert!(read_preview(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "requires a real bundle at FLATTY_TEST_BUNDLE"]
    fn parses_real_flatpak_bundle() {
        let path = std::env::var("FLATTY_TEST_BUNDLE").expect("FLATTY_TEST_BUNDLE must be set");
        let preview = read_preview(Path::new(&path)).unwrap();
        assert_eq!(preview.app_id, "dk.nikse.subtitleedit");
        assert_eq!(preview.name, "Subtitle Edit");
        assert_eq!(preview.developer.as_deref(), Some("Nikolaj Olsson"));
        assert!(preview
            .icon
            .as_deref()
            .is_some_and(|b| b.starts_with(b"\x89PNG")));
    }
}
