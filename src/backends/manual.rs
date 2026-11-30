//! Εφαρμογές εγκατεστημένες «με το χέρι»: tarballs στο /opt ή ~/.local/opt,
//! binaries στο ~/.local/bin, venvs κλπ. — ό,τι δεν ανήκει σε RPM/Flatpak/Snap/AppImage.

use super::Backend;
use crate::model::{App, Details, Orphan, Source};
use crate::util::{dir_size, home, is_appimage, is_elf, rpm_owner, rpm_owners, run_lenient, user_desktop_entries, which};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub struct Manual;

#[derive(Default)]
struct Candidate {
    name: Option<String>,
    name_hidden: bool,
    exec: Option<PathBuf>,
    gui: bool,
    desktop: Option<PathBuf>,
    /// Επιπλέον αρχεία της ίδιας εφαρμογής (π.χ. ~/.local/bin/uv για το ~/.local/share/uv).
    extra: Vec<PathBuf>,
}

/// Από ένα εκτελέσιμο βρίσκει τον «φάκελο εφαρμογής»:
/// ~/.local/opt/blender-5.3/blender → ~/.local/opt/blender-5.3
/// ~/.local/share/claude/versions/x → ~/.local/share/claude
/// ~/8bitdo-tool/run.py            → ~/8bitdo-tool
fn app_root(exec: &Path) -> PathBuf {
    let h = home();
    let containers = [
        h.join(".local/opt"),
        h.join(".local/share"),
        h.join("opt"),
        h.join("Applications"),
        h.join(".tarball-installations"),
        h.join("Unity/Hub/Editor"),
        PathBuf::from("/opt"),
    ];
    for c in &containers {
        if let Ok(rest) = exec.strip_prefix(c) {
            if let Some(first) = rest.components().next() {
                let root = c.join(first);
                if root != exec {
                    return root;
                }
            }
        }
    }
    // Φάκελος κατευθείαν στο $HOME (όχι ~/.local, ~/bin κλπ).
    if let Ok(rest) = exec.strip_prefix(&h) {
        let first = rest.components().next().map(|c| c.as_os_str().to_string_lossy().into_owned());
        if let Some(first) = first {
            let root = h.join(&first);
            if root != exec && !matches!(first.as_str(), ".local" | ".config" | "bin" | ".cache") {
                return root;
            }
        }
    }
    exec.to_path_buf()
}

/// Μικρό shell script που απλά κάνει `exec /κάποιο/πρόγραμμα` → επιστρέφει το πρόγραμμα.
fn follow_wrapper(p: PathBuf) -> PathBuf {
    let small = p.metadata().map(|m| m.len() <= 4096).unwrap_or(false);
    if !small || is_elf(&p) {
        return p;
    }
    let Ok(text) = std::fs::read_to_string(&p) else { return p };
    if !text.starts_with("#!") {
        return p;
    }
    for line in text.lines().skip(1) {
        for tok in line.split(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
            if !tok.starts_with('/') || tok.starts_with("/usr/") || tok.starts_with("/bin/") {
                continue;
            }
            if let Ok(t) = std::fs::canonicalize(tok) {
                if t.is_file() && t != p {
                    return t;
                }
            }
        }
    }
    p
}

fn pretty_name(root: &Path) -> String {
    root.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// "blender-5.3.0-linux-x64" → "5.3.0", "6000.3.9f1" → "6000.3.9f1"
fn version_from_dir(root: &Path) -> String {
    if !root.is_dir() {
        return String::new();
    }
    pretty_name(root)
        .split(['-', '_'])
        .find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()) && t.contains('.'))
        .unwrap_or("")
        .to_string()
}

fn is_empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).map(|mut r| r.next().is_none()).unwrap_or(false)
}

fn collect() -> BTreeMap<PathBuf, Candidate> {
    let h = home();
    let mut roots: BTreeMap<PathBuf, Candidate> = BTreeMap::new();

    // 1. ~/.local/bin, ~/bin
    for dir in [h.join(".local/bin"), h.join("bin")] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            let Ok(target) = std::fs::canonicalize(e.path()) else { continue };
            if !target.is_file() || is_appimage(&target) {
                continue;
            }
            let target = follow_wrapper(target);
            if target.starts_with("/usr") || is_appimage(&target) {
                continue;
            }
            let c = roots.entry(app_root(&target)).or_default();
            c.exec.get_or_insert(target);
        }
    }

    // 2. Φάκελοι στο /opt, ~/.local/opt, ~/opt, ~/.tarball-installations
    for dir in [PathBuf::from("/opt"), h.join(".local/opt"), h.join("opt"), h.join(".tarball-installations")] {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.filter_map(|e| e.ok()) {
            if e.path().is_dir() {
                roots.entry(e.path()).or_default();
            }
        }
    }

    // 3. .desktop του χρήστη που δείχνουν σε εκτελέσιμο εκτός /usr
    for de in user_desktop_entries() {
        if de.is_launcher_shortcut() {
            continue;
        }
        let Some(prog) = de.program() else { continue };
        let Some(path) = which(&prog).and_then(|p| std::fs::canonicalize(p).ok()) else { continue };
        let path = follow_wrapper(path);
        if path.starts_with("/usr") || is_appimage(&path) {
            continue;
        }
        let c = roots.entry(app_root(&path)).or_default();
        c.exec.get_or_insert(path);
        // Προτιμάμε το όνομα από ορατό .desktop· το NoDisplay μόνο ως εφεδρικό.
        if !de.name.is_empty() && (c.name.is_none() || (c.name_hidden && !de.hidden)) {
            c.name = Some(de.name.clone());
            c.name_hidden = de.hidden;
        }
        c.gui = true;
        c.desktop.get_or_insert(de.path.clone());
    }

    // 4. ~/.local/bin/<x> + ~/.local/share/<x> = μία εφαρμογή (π.χ. uv).
    let bin = h.join(".local/bin");
    let share = h.join(".local/share");
    let singles: Vec<PathBuf> = roots.keys().filter(|p| p.parent() == Some(bin.as_path())).cloned().collect();
    for b in singles {
        let data = share.join(b.file_name().unwrap_or_default());
        if roots.contains_key(&data) {
            let single = roots.remove(&b).unwrap_or_default();
            let target = roots.get_mut(&data).expect("checked above");
            target.exec = Some(b.clone());
            target.gui |= single.gui;
            target.extra.push(b);
        }
    }

    // Πετάμε ό,τι ανήκει σε RPM (π.χ. /opt/google/chrome).
    let paths: Vec<PathBuf> = roots.keys().cloned().collect();
    let owned = rpm_owners(&paths);
    for (p, o) in paths.iter().zip(owned) {
        let rpm_inside = o.is_some() || (p.is_dir() && any_child_rpm_owned(p));
        if rpm_inside {
            roots.remove(p);
        }
    }
    roots
}

fn any_child_rpm_owned(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    rd.filter_map(|e| e.ok()).take(3).any(|e| rpm_owner(&e.path()).is_some())
}

/// Εκτελέσιμα ELF μέσα στον φάκελο (για να βρούμε βιβλιοθήκες).
fn elf_binaries(app: &App) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !app.meta.is_empty() {
        let p = PathBuf::from(&app.meta);
        if is_elf(&p) {
            out.push(p);
        }
    }
    let root = PathBuf::from(&app.id);
    if root.is_dir() {
        use std::os::unix::fs::PermissionsExt;
        for e in walkdir::WalkDir::new(&root).max_depth(2).into_iter().filter_map(|e| e.ok()) {
            if out.len() >= 6 {
                break;
            }
            let p = e.path();
            let exec = e.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false);
            if exec && is_elf(p) && !out.iter().any(|o| o == p) {
                out.push(p.to_path_buf());
            }
        }
    }
    out
}

impl Backend for Manual {
    fn source(&self) -> Source {
        Source::Manual
    }

    fn available(&self) -> bool {
        true
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(collect()
            .into_iter()
            .filter(|(root, _)| !is_empty_dir(root))
            .map(|(root, c)| {
                let kind = if root.is_dir() && std::fs::read_dir(&root).is_err() {
                    "Φάκελος χωρίς δικαίωμα ανάγνωσης (root)"
                } else if root.join("pyvenv.cfg").exists() || root.join("venv/pyvenv.cfg").exists() {
                    "Python venv"
                } else if root.is_dir() {
                    "Φάκελος (tar/zip)"
                } else {
                    "Μεμονωμένο εκτελέσιμο"
                };
                App {
                    source: Source::Manual,
                    id: root.to_string_lossy().into_owned(),
                    name: c.name.unwrap_or_else(|| pretty_name(&root)),
                    version: version_from_dir(&root),
                    // Φάκελος χωρίς δικαίωμα ανάγνωσης (π.χ. root-only) → άγνωστο μέγεθος.
                    size: (!root.is_dir() || std::fs::read_dir(&root).is_ok())
                        .then(|| dir_size(&root) + c.extra.iter().map(|p| dir_size(p)).sum::<u64>()),
                    location: root.to_string_lossy().into_owned(),
                    summary: kind.into(),
                    gui: c.gui,
                    meta: c.exec.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                }
            })
            .collect())
    }

    /// Συντομεύσεις μενού που δείχνουν σε προγράμματα που δεν υπάρχουν πια.
    fn orphans(&self) -> Result<Vec<Orphan>> {
        let empty_dirs = collect().into_keys().filter(|p| is_empty_dir(p)).map(|p| Orphan {
            source: Source::Manual,
            name: p.display().to_string(),
            version: String::new(),
            size: Some(0),
            reason: "Κενός φάκελος — κατάλοιπο από απεγκατάσταση".into(),
        });
        let broken = user_desktop_entries()
            .into_iter()
            .filter(|de| !de.is_launcher_shortcut())
            .filter(|de| de.program().is_some_and(|p| which(&p).is_none()))
            .map(|de| Orphan {
                source: Source::Manual,
                name: if de.name.is_empty() { de.path.display().to_string() } else { de.name.clone() },
                version: String::new(),
                size: de.path.metadata().ok().map(|m| m.len()),
                reason: format!(
                    "Σπασμένη συντόμευση: το «{}» δεν υπάρχει ({})",
                    de.program().unwrap_or_default(),
                    de.path.display()
                ),
            });
        Ok(empty_dirs.chain(broken).collect())
    }

    /// Ποια πακέτα RPM του συστήματος χρησιμοποιεί (μέσω των βιβλιοθηκών που φορτώνει).
    fn details(&self, app: &App) -> Result<Details> {
        let mut d = Details::default();
        let bins = elf_binaries(app);
        if bins.is_empty() {
            d.notes.push("Δεν βρέθηκε εκτελέσιμο ELF (π.χ. script) — δεν μπορούν να βρεθούν εξαρτήσεις.".into());
            return Ok(d);
        }

        let mut libs: BTreeSet<PathBuf> = BTreeSet::new();
        let mut missing: BTreeSet<String> = BTreeSet::new();
        for b in &bins {
            let out = run_lenient("ldd", &[b.to_string_lossy().into_owned()]).unwrap_or_default();
            for line in out.lines() {
                let line = line.trim();
                if line.contains("not found") {
                    missing.insert(line.split_whitespace().next().unwrap_or(line).to_string());
                } else if let Some((_, rest)) = line.split_once("=> ") {
                    if let Some(p) = rest.split_whitespace().next() {
                        libs.insert(PathBuf::from(p));
                    }
                }
            }
        }

        let root = PathBuf::from(&app.id);
        let (bundled, system): (Vec<_>, Vec<_>) = libs.into_iter().partition(|l| l.starts_with(&root));
        let owners = rpm_owners(&system);
        d.uses = owners.into_iter().flatten().collect::<BTreeSet<_>>().into_iter().collect();

        d.notes.push(format!(
            "Αναλύθηκαν {} εκτελέσιμα · {} βιβλιοθήκες συστήματος · {} δικές της (bundled).",
            bins.len(),
            system.len(),
            bundled.len()
        ));
        if !missing.is_empty() {
            d.notes.push(format!(
                "⚠ Λείπουν βιβλιοθήκες: {}",
                missing.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        d.notes.push("Τα πακέτα αυτά δεν είναι δηλωμένα ως εξαρτήσεις — αν τα σβήσεις, η εφαρμογή μπορεί να σπάσει.".into());
        Ok(d)
    }
}
