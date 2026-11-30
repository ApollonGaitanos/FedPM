use super::Backend;
use crate::model::{App, Details, Orphan, Source};
use crate::util::{home, is_appimage, user_desktop_entries, DesktopEntry};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct AppImage;

/// Φάκελοι όπου συνήθως μπαίνουν AppImages (Gear Lever, AppImageLauncher, χειροκίνητα).
fn scan_dirs() -> Vec<PathBuf> {
    let h = home();
    ["AppImages", "Applications", ".local/bin", "Downloads", "bin", "opt", ".local/share/appimagekit"]
        .iter()
        .map(|d| h.join(d))
        .collect()
}

pub(crate) fn find_all() -> BTreeMap<PathBuf, Option<DesktopEntry>> {
    let mut found: BTreeMap<PathBuf, Option<DesktopEntry>> = BTreeMap::new();
    for dir in scan_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            let p = std::fs::canonicalize(e.path()).unwrap_or_else(|_| e.path());
            if p.is_file() && is_appimage(&p) {
                found.entry(p).or_insert(None);
            }
        }
    }
    // Και ό,τι δείχνουν τα .desktop του χρήστη (μπορεί να είναι οπουδήποτε).
    for de in user_desktop_entries() {
        let Some(prog) = de.program() else { continue };
        let p = std::fs::canonicalize(&prog).unwrap_or_else(|_| PathBuf::from(&prog));
        if p.is_file() && is_appimage(&p) {
            // Προτιμάμε το ορατό .desktop (όχι NoDisplay) για το όνομα.
            let slot = found.entry(p).or_insert(None);
            if slot.as_ref().map_or(true, |s| s.hidden && !de.hidden) {
                *slot = Some(de);
            }
        }
    }
    found
}

/// "Viber-1.2.3-x86_64.AppImage" → ("Viber", "1.2.3")
fn name_version(path: &Path) -> (String, String) {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let parts: Vec<&str> = stem.split(['-', '_']).collect();
    let vi = parts.iter().position(|p| p.chars().next().is_some_and(|c| c.is_ascii_digit()) && p.contains('.'));
    match vi {
        Some(i) if i > 0 => (parts[..i].join(" "), parts[i].to_string()),
        _ => (stem, String::new()),
    }
}

impl Backend for AppImage {
    fn source(&self) -> Source {
        Source::AppImage
    }

    fn available(&self) -> bool {
        true
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(find_all()
            .into_iter()
            .map(|(path, de)| {
                let (fname, version) = name_version(&path);
                let name = de.as_ref().map(|d| d.name.clone()).filter(|n| !n.is_empty()).unwrap_or(fname);
                App {
                    source: Source::AppImage,
                    id: path.to_string_lossy().into_owned(),
                    name,
                    version,
                    size: path.metadata().ok().map(|m| m.len()),
                    location: path.to_string_lossy().into_owned(),
                    summary: String::new(),
                    gui: de.is_some(),
                    meta: de.map(|d| d.path.to_string_lossy().into_owned()).unwrap_or_default(),
                }
            })
            .collect())
    }

    fn orphans(&self) -> Result<Vec<Orphan>> {
        // Τα σπασμένα .desktop (και των AppImage) τα αναφέρει το backend «Χειροκίνητες».
        Ok(vec![])
    }

    fn details(&self, app: &App) -> Result<Details> {
        let mut d = Details::default();
        d.notes.push("Αυτόνομο αρχείο: περιέχει μέσα του τις βιβλιοθήκες που χρειάζεται.".into());
        d.notes.push("Χρειάζεται FUSE (πακέτο fuse / fuse-libs) για να τρέξει.".into());
        if app.meta.is_empty() {
            d.notes.push("Δεν έχει συντόμευση στο μενού (.desktop).".into());
        } else {
            d.notes.push(format!("Συντόμευση μενού: {}", app.meta));
        }
        Ok(d)
    }
}
