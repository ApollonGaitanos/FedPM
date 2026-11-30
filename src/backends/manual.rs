//! Manually installed apps: extracted tarballs in /opt or ~/.local/opt, binaries
//! dropped into ~/.local/bin, Python venvs, … anything no package manager tracks.

use super::Backend;
use crate::elf;
use crate::model::{App, Details, Orphan, Source, Target};
use crate::util::{
    disk_usage, home, is_appimage, is_elf, rpm_owner, rpm_owners, user_desktop_entries, which,
};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub struct Manual;

/// An app being assembled from several clues (binaries, folders, launchers).
#[derive(Default)]
struct Found {
    name: Option<String>,
    /// The name came from a hidden launcher; a visible one may replace it.
    name_is_from_hidden: bool,
    executable: Option<PathBuf>,
    gui: bool,
    /// Files outside the app folder that belong to it (e.g. ~/.local/bin/uv for ~/.local/share/uv).
    extra_files: Vec<PathBuf>,
}

/// Folders whose direct children are each one app.
fn app_containers() -> Vec<PathBuf> {
    let home = home();
    vec![
        home.join(".local/opt"),
        home.join(".local/share"),
        home.join("opt"),
        home.join("Applications"),
        home.join(".tarball-installations"),
        home.join("Unity/Hub/Editor"),
        PathBuf::from("/opt"),
    ]
}

/// The folder an executable's app lives in:
/// - `~/.local/opt/blender-5.3/blender`  → `~/.local/opt/blender-5.3`
/// - `~/.local/share/claude/versions/x`  → `~/.local/share/claude`
/// - `~/8bitdo-tool/run.py`              → `~/8bitdo-tool`
/// - `~/.local/bin/spf`                  → itself (a standalone binary)
fn app_folder(executable: &Path) -> PathBuf {
    for container in app_containers() {
        if let Some(first) = executable
            .strip_prefix(&container)
            .ok()
            .and_then(|r| r.components().next())
        {
            let folder = container.join(first);
            if folder != executable {
                return folder;
            }
        }
    }

    // A project folder directly in $HOME, but never ~/.local, ~/bin and friends.
    let home = home();
    if let Some(first) = executable
        .strip_prefix(&home)
        .ok()
        .and_then(|r| r.components().next())
    {
        let first = first.as_os_str().to_string_lossy();
        let folder = home.join(first.as_ref());
        if folder != executable
            && !matches!(first.as_ref(), ".local" | ".config" | ".cache" | "bin")
        {
            return folder;
        }
    }
    executable.to_path_buf()
}

/// A tiny shell script that only does `exec /some/program "$@"` resolves to that program.
fn follow_launcher_script(path: PathBuf) -> PathBuf {
    let is_small = path.metadata().is_ok_and(|m| m.len() <= 4096);
    if !is_small || is_elf(&path) {
        return path;
    }
    let Ok(script) = std::fs::read_to_string(&path) else {
        return path;
    };
    if !script.starts_with("#!") {
        return path;
    }
    let target = script
        .lines()
        .skip(1)
        .flat_map(|line| line.split(|c: char| c.is_whitespace() || c == '"' || c == '\''))
        .filter(|word| {
            word.starts_with('/') && !word.starts_with("/usr/") && !word.starts_with("/bin/")
        })
        .filter_map(|word| std::fs::canonicalize(word).ok())
        .find(|candidate| candidate.is_file() && *candidate != path);
    target.unwrap_or(path)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// "blender-5.3.0-linux-x64" → "5.3.0", "6000.3.9f1" → "6000.3.9f1"
fn version_in_folder_name(folder: &Path) -> String {
    if !folder.is_dir() {
        return String::new();
    }
    file_name(folder)
        .split(['-', '_'])
        .find(|part| part.starts_with(|c: char| c.is_ascii_digit()) && part.contains('.'))
        .unwrap_or_default()
        .to_string()
}

fn is_empty_folder(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

fn is_unreadable_folder(path: &Path) -> bool {
    path.is_dir() && std::fs::read_dir(path).is_err()
}

fn executable_target(path: &Path) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(path).ok()?;
    if !resolved.is_file() || is_appimage(&resolved) {
        return None;
    }
    let resolved = follow_launcher_script(resolved);
    (!resolved.starts_with("/usr") && !is_appimage(&resolved)).then_some(resolved)
}

/// Finds every manually installed app, keyed by its folder (or file).
fn discover() -> BTreeMap<PathBuf, Found> {
    let home = home();
    let mut apps: BTreeMap<PathBuf, Found> = BTreeMap::new();

    // Programs in the user's bin folders.
    for bin_dir in [home.join(".local/bin"), home.join("bin")] {
        let Ok(entries) = std::fs::read_dir(&bin_dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            if let Some(executable) = executable_target(&entry.path()) {
                apps.entry(app_folder(&executable))
                    .or_default()
                    .executable
                    .get_or_insert(executable);
            }
        }
    }

    // Extracted tarballs.
    for dir in [
        PathBuf::from("/opt"),
        home.join(".local/opt"),
        home.join("opt"),
        home.join(".tarball-installations"),
    ] {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()).filter(|e| e.path().is_dir()) {
            apps.entry(entry.path()).or_default();
        }
    }

    // Menu launchers that start something outside /usr.
    for launcher in user_desktop_entries() {
        if launcher.is_foreign_launcher() {
            continue;
        }
        let Some(executable) = launcher
            .program()
            .and_then(|p| which(&p))
            .and_then(|p| executable_target(&p))
        else {
            continue;
        };
        let app = apps.entry(app_folder(&executable)).or_default();
        app.executable.get_or_insert(executable);
        app.gui = true;
        let better_name = app.name.is_none() || (app.name_is_from_hidden && !launcher.hidden);
        if !launcher.name.is_empty() && better_name {
            app.name = Some(launcher.name.clone());
            app.name_is_from_hidden = launcher.hidden;
        }
    }

    // ~/.local/bin/<x> next to ~/.local/share/<x> is one app (e.g. uv).
    let bin = home.join(".local/bin");
    let share = home.join(".local/share");
    let standalone: Vec<PathBuf> = apps
        .keys()
        .filter(|p| p.parent() == Some(bin.as_path()))
        .cloned()
        .collect();
    for binary in standalone {
        let data = share.join(file_name(&binary));
        if !apps.contains_key(&data) {
            continue;
        }
        let gui = apps.remove(&binary).is_some_and(|b| b.gui);
        if let Some(app) = apps.get_mut(&data) {
            app.executable = Some(binary.clone());
            app.gui |= gui;
            app.extra_files.push(binary);
        }
    }

    // Drop anything an RPM package owns (e.g. /opt/google holds Chrome's RPM files).
    let paths: Vec<PathBuf> = apps.keys().cloned().collect();
    for (path, owner) in paths.iter().zip(rpm_owners(&paths)) {
        if owner.is_some() || (path.is_dir() && has_rpm_owned_child(path)) {
            apps.remove(path);
        }
    }
    apps
}

fn has_rpm_owned_child(folder: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return false;
    };
    entries
        .filter_map(|e| e.ok())
        .take(3)
        .any(|e| rpm_owner(&e.path()).is_some())
}

/// Native executables and libraries belonging to the app.
fn elf_files(app: &App) -> Vec<PathBuf> {
    const LIMIT: usize = 400;
    let mut found: Vec<PathBuf> = Vec::new();
    let main = PathBuf::from(&app.meta);
    if !app.meta.is_empty() && is_elf(&main) {
        found.push(main);
    }
    let folder = PathBuf::from(&app.id);
    if folder.is_dir() {
        let candidates = walkdir::WalkDir::new(&folder)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .filter(|e| {
                let is_library = e.file_name().to_string_lossy().contains(".so");
                let is_executable = e
                    .metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
                is_library || is_executable
            });
        for entry in candidates {
            if found.len() >= LIMIT {
                break;
            }
            if is_elf(entry.path()) && !found.iter().any(|f| f == entry.path()) {
                found.push(entry.path().to_path_buf());
            }
        }
    } else if folder.is_file() && is_elf(&folder) && !found.contains(&folder) {
        found.push(folder);
    }
    found
}

impl Backend for Manual {
    fn available(&self) -> bool {
        true
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(discover()
            .into_iter()
            .filter(|(folder, _)| !is_empty_folder(folder))
            .map(|(folder, found)| {
                let kind = if is_unreadable_folder(&folder) {
                    "Folder (readable by root only)"
                } else if folder.join("pyvenv.cfg").exists()
                    || folder.join("venv/pyvenv.cfg").exists()
                {
                    "Python virtual environment"
                } else if folder.is_dir() {
                    "Extracted archive (tar/zip)"
                } else {
                    "Standalone executable"
                };
                let size = (!is_unreadable_folder(&folder)).then(|| {
                    disk_usage(&folder)
                        + found.extra_files.iter().map(|f| disk_usage(f)).sum::<u64>()
                });
                App {
                    source: Source::Manual,
                    id: folder.to_string_lossy().into_owned(),
                    name: found.name.unwrap_or_else(|| file_name(&folder)),
                    version: version_in_folder_name(&folder),
                    size,
                    location: folder.to_string_lossy().into_owned(),
                    summary: kind.into(),
                    gui: found.gui,
                    meta: found
                        .executable
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                }
            })
            .collect())
    }

    /// Empty leftover folders and menu launchers pointing to programs that are gone.
    fn orphans(&self) -> Result<Vec<Orphan>> {
        let empty_folders = discover()
            .into_keys()
            .filter(|path| is_empty_folder(path))
            .map(|path| Orphan {
                source: Source::Manual,
                target: Some(Target::File { path: path.clone() }),
                id: path.to_string_lossy().into_owned(),
                name: path.display().to_string(),
                version: String::new(),
                size: Some(0),
                reason: "Empty folder left behind by an uninstall".into(),
                risk: None,
                last_used: None,
            });

        let broken_launchers = user_desktop_entries()
            .into_iter()
            .filter(|launcher| !launcher.is_foreign_launcher())
            .filter(|launcher| launcher.program().is_some_and(|p| which(&p).is_none()))
            .map(|launcher| Orphan {
                source: Source::Manual,
                target: Some(Target::File {
                    path: launcher.path.clone(),
                }),
                id: launcher.path.to_string_lossy().into_owned(),
                name: if launcher.name.is_empty() {
                    file_name(&launcher.path)
                } else {
                    launcher.name.clone()
                },
                version: String::new(),
                size: launcher.path.metadata().ok().map(|m| m.len()),
                reason: format!(
                    "Broken menu launcher: \"{}\" no longer exists ({})",
                    launcher.program().unwrap_or_default(),
                    launcher.path.display()
                ),
                risk: None,
                last_used: None,
            });

        Ok(empty_folders.chain(broken_launchers).collect())
    }

    /// The system RPM packages the app relies on, read from its ELF headers.
    fn details(&self, app: &App) -> Result<Details> {
        let mut details = Details::default();
        let files = elf_files(app);
        if files.is_empty() {
            details.notes.push(
                "No native executable found (it may be a script), so its libraries can't be inspected."
                    .into(),
            );
            return Ok(details);
        }

        let bundled_names: HashSet<String> = files.iter().map(|f| file_name(f)).collect();
        let mut system: BTreeSet<PathBuf> = BTreeSet::new();
        let mut not_found: BTreeSet<String> = BTreeSet::new();
        let mut bundled_uses = 0;
        for info in files.iter().filter_map(|f| elf::inspect(f)) {
            for soname in info.needed {
                if bundled_names.contains(&soname) {
                    bundled_uses += 1;
                } else if let Some(path) = elf::system_library(&soname, info.is_64_bit) {
                    system.insert(path.clone());
                } else {
                    not_found.insert(soname);
                }
            }
        }

        let system: Vec<PathBuf> = system.into_iter().collect();
        details.uses = rpm_owners(&system)
            .into_iter()
            .flatten()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        details.notes.push(format!(
            "Inspected {} native file(s): they link {} system libraries directly and use {} bundled ones.",
            files.len(),
            system.len(),
            bundled_uses
        ));
        if !not_found.is_empty() {
            details.notes.push(format!(
                "Not found on the system or in the app folder: {}. The app may load them from elsewhere, or they may be missing.",
                not_found.into_iter().collect::<Vec<_>>().join(", ")
            ));
        }
        details.notes.push(
            "dnf doesn't know this app needs these packages. Removing one of them may break it."
                .into(),
        );
        Ok(details)
    }
}
