//! AppImages: single self-contained executables, wherever they live.

use super::Backend;
use crate::model::{App, Details, Orphan, Source};
use crate::util::{home, is_appimage, user_desktop_entries, DesktopEntry};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct AppImage;

/// Where AppImages usually end up: Gear Lever, AppImageLauncher, or manual downloads.
fn search_dirs() -> Vec<PathBuf> {
    let home = home();
    [
        "AppImages",
        "Applications",
        ".local/bin",
        "Downloads",
        "bin",
        "opt",
        ".local/share/appimagekit",
    ]
    .iter()
    .map(|dir| home.join(dir))
    .collect()
}

/// Every AppImage found, with the best launcher pointing to it (if any).
fn find_appimages() -> BTreeMap<PathBuf, Option<DesktopEntry>> {
    let mut found: BTreeMap<PathBuf, Option<DesktopEntry>> = BTreeMap::new();

    for dir in search_dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = std::fs::canonicalize(entry.path()).unwrap_or_else(|_| entry.path());
            if path.is_file() && is_appimage(&path) {
                found.entry(path).or_insert(None);
            }
        }
    }

    // Launchers can point anywhere, so they find AppImages outside the usual folders.
    for launcher in user_desktop_entries() {
        let Some(program) = launcher.program() else {
            continue;
        };
        let path = std::fs::canonicalize(&program).unwrap_or_else(|_| PathBuf::from(&program));
        if !(path.is_file() && is_appimage(&path)) {
            continue;
        }
        let best = found.entry(path).or_insert(None);
        // A visible launcher beats a hidden one (e.g. a "New Window" action helper).
        if best
            .as_ref()
            .map_or(true, |current| current.hidden && !launcher.hidden)
        {
            *best = Some(launcher);
        }
    }
    found
}

/// "Viber-1.2.3-x86_64.AppImage" → ("Viber", "1.2.3")
fn name_and_version(path: &Path) -> (String, String) {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let parts: Vec<&str> = stem.split(['-', '_']).collect();
    let version_at = parts
        .iter()
        .position(|p| p.starts_with(|c: char| c.is_ascii_digit()) && p.contains('.'));
    match version_at {
        Some(i) if i > 0 => (parts[..i].join(" "), parts[i].to_string()),
        _ => (stem, String::new()),
    }
}

impl Backend for AppImage {
    fn available(&self) -> bool {
        true
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(find_appimages()
            .into_iter()
            .map(|(path, launcher)| {
                let (file_name, version) = name_and_version(&path);
                let name = launcher
                    .as_ref()
                    .map(|l| l.name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(file_name);
                App {
                    source: Source::AppImage,
                    id: path.to_string_lossy().into_owned(),
                    name,
                    version,
                    size: path.metadata().ok().map(|m| m.len()),
                    location: path.to_string_lossy().into_owned(),
                    summary: String::new(),
                    gui: launcher.is_some(),
                    meta: launcher
                        .map(|l| l.path.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                }
            })
            .collect())
    }

    fn orphans(&self) -> Result<Vec<Orphan>> {
        // Broken launchers, including those of deleted AppImages, are reported by the Manual backend.
        Ok(Vec::new())
    }

    fn details(&self, app: &App) -> Result<Details> {
        let mut details = Details::default();
        details
            .notes
            .push("Self-contained: the file bundles the libraries it needs.".into());
        details
            .notes
            .push("Needs FUSE (fuse-libs) to start.".into());
        details.notes.push(if app.meta.is_empty() {
            "Has no menu launcher (.desktop file).".into()
        } else {
            format!("Menu launcher: {}", app.meta)
        });
        Ok(details)
    }
}
