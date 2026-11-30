//! Removing things, and putting them back.
//!
//! Every removal is recorded in a history file together with the steps that
//! undo it:
//! - RPM packages: `dnf history undo <transaction>` (reinstalls from the repos)
//! - Flatpaks: reinstalled from the remote they came from
//! - Files you own: moved to the desktop trash, restored from there
//! - Empty root-owned folders: recreated
//!
//! Privileged steps go through `pkexec`, so the desktop asks for your password
//! and FedPM itself never runs as root.

use crate::model::Target;
use crate::util::home;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// What a removal will really do, shown to the user before anything happens.
#[derive(Debug, Default)]
pub struct Preview {
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum UndoStep {
    DnfTransaction {
        id: u64,
    },
    FlatpakInstall {
        reference: String,
        installation: String,
        origin: String,
    },
    /// `uri` is the file's path inside the trash.
    RestoreFromTrash {
        uri: String,
        original: PathBuf,
    },
    RecreateFolder {
        path: PathBuf,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub when: i64,
    pub removed: Vec<String>,
    pub undo: Vec<UndoStep>,
    /// Things that could not be removed, or can't be brought back.
    pub problems: Vec<String>,
    pub undone: bool,
}

fn command_output(program: &str, args: &[String]) -> Result<(bool, String)> {
    let out = Command::new(program)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("could not run `{program}`"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok((out.status.success(), text))
}

fn run_checked(program: &str, args: &[String]) -> Result<String> {
    let (ok, text) = command_output(program, args)?;
    if !ok {
        // pkexec exits with 126/127 when the password prompt is dismissed.
        bail!("`{program} {}` failed:\n{}", args.join(" "), text.trim());
    }
    Ok(text)
}

fn rpm_packages(targets: &[Target]) -> Vec<String> {
    targets
        .iter()
        .filter_map(|t| match t {
            Target::Rpm { package } => Some(package.clone()),
            _ => None,
        })
        .collect()
}

/// Asks dnf what removing the selected packages would really take with it.
pub fn preview(targets: &[Target]) -> Result<Preview> {
    let mut preview = Preview::default();

    let packages = rpm_packages(targets);
    if !packages.is_empty() {
        let mut args = vec!["remove".to_string(), "--assumeno".into()];
        args.extend(packages.iter().cloned());
        let (_, text) = command_output("dnf", &args)?;

        #[derive(PartialEq)]
        enum Section {
            None,
            Selected,
            Unused,
            Dependent,
        }
        let mut section = Section::None;
        let mut understood = false;
        for line in text.lines() {
            let trimmed = line.trim_end();
            match trimmed {
                "Removing:" => section = Section::Selected,
                "Removing unused dependencies:" => section = Section::Unused,
                "Removing dependent packages:" => section = Section::Dependent,
                _ if trimmed.starts_with("Transaction Summary") => break,
                _ if line.starts_with(' ') && section != Section::None => {
                    let fields: Vec<&str> = trimmed.split_whitespace().collect();
                    let (Some(name), Some(arch)) = (fields.first(), fields.get(1)) else {
                        continue;
                    };
                    understood = true;
                    match section {
                        Section::Selected => preview.lines.push(format!("RPM  {name}.{arch}")),
                        Section::Unused => preview.lines.push(format!(
                            "RPM  {name}.{arch}  (unused dependency, removed too)"
                        )),
                        Section::Dependent => {
                            preview
                                .lines
                                .push(format!("RPM  {name}.{arch}  (depends on your selection)"));
                            preview.warnings.push(format!(
                                "{name} is not an orphan: it depends on a selected package and would be removed too."
                            ));
                        }
                        Section::None => {}
                    }
                }
                _ => {}
            }
        }
        if !understood {
            bail!("dnf refused to plan this removal:\n{}", text.trim());
        }
    }

    for target in targets.iter().filter(|t| !matches!(t, Target::Rpm { .. })) {
        preview.lines.push(target.describe());
        if let Target::Snap { .. } = target {
            preview
                .warnings
                .push("Removed snap revisions can't be brought back with Undo.".into());
        }
    }
    preview.warnings.dedup();
    Ok(preview)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Removes the targets and returns what was done, ready to be saved in the history.
pub fn remove(targets: &[Target]) -> HistoryEntry {
    let mut entry = HistoryEntry {
        when: now(),
        removed: Vec::new(),
        undo: Vec::new(),
        problems: Vec::new(),
        undone: false,
    };

    let packages = rpm_packages(targets);
    if !packages.is_empty() {
        match remove_rpms(&packages, entry.when) {
            Ok(transaction) => {
                entry
                    .removed
                    .extend(packages.iter().map(|p| format!("RPM {p}")));
                match transaction {
                    Some(id) => entry.undo.push(UndoStep::DnfTransaction { id }),
                    None => entry.problems.push(
                        "Removed, but the dnf transaction to undo could not be found.".into(),
                    ),
                }
            }
            Err(e) => entry.problems.push(e.to_string()),
        }
    }

    for target in targets {
        let result = match target {
            Target::Rpm { .. } => continue,
            Target::Flatpak {
                reference,
                installation,
                origin,
            } => run_checked(
                "flatpak",
                &[
                    "uninstall".into(),
                    format!("--{installation}"),
                    "-y".into(),
                    "--noninteractive".into(),
                    reference.clone(),
                ],
            )
            .map(|_| {
                Some(UndoStep::FlatpakInstall {
                    reference: reference.clone(),
                    installation: installation.clone(),
                    origin: origin.clone(),
                })
            }),
            Target::Snap { name, revision } => run_checked(
                "snap",
                &[
                    "remove".into(),
                    name.clone(),
                    format!("--revision={revision}"),
                ],
            )
            .map(|_| None),
            Target::File { path } => remove_file(path),
        };
        match result {
            Ok(undo) => {
                entry.removed.push(target.describe());
                entry.undo.extend(undo);
            }
            Err(e) => entry.problems.push(e.to_string()),
        }
    }
    entry
}

/// Removes RPMs in one dnf transaction and returns its ID for `dnf history undo`.
fn remove_rpms(packages: &[String], marker_time: i64) -> Result<Option<u64>> {
    let marker = format!("FedPM removal {marker_time}");
    let mut args = vec![
        "dnf".to_string(),
        "remove".into(),
        "-y".into(),
        format!("--comment={marker}"),
    ];
    args.extend(packages.iter().cloned());
    run_checked("pkexec", &args)?;

    let info = run_checked("dnf", &["history".into(), "info".into(), "last".into()])?;
    let field = |name: &str| {
        info.lines()
            .find_map(|l| l.split_once(':').filter(|(k, _)| k.trim() == name))
            .map(|(_, v)| v.trim().to_string())
    };
    let id = field("Transaction ID").and_then(|v| v.parse().ok());
    Ok(id.filter(|_| field("Comment").as_deref() == Some(marker.as_str())))
}

/// Files we own go to the trash; empty root-owned folders are deleted with pkexec.
fn remove_file(path: &Path) -> Result<Option<UndoStep>> {
    let owned_by_us = path
        .parent()
        .and_then(|dir| std::fs::metadata(dir).ok())
        .is_some_and(|m| {
            use std::os::unix::fs::MetadataExt;
            m.uid() == unsafe { libc::getuid() }
        });

    if owned_by_us {
        let trashed = trash::put(path)?;
        return Ok(Some(UndoStep::RestoreFromTrash {
            uri: trashed.to_string_lossy().into_owned(),
            original: path.to_path_buf(),
        }));
    }

    if path.is_dir() && std::fs::read_dir(path).is_ok_and(|mut d| d.next().is_none()) {
        run_checked(
            "pkexec",
            &["rmdir".into(), path.to_string_lossy().into_owned()],
        )?;
        return Ok(Some(UndoStep::RecreateFolder {
            path: path.to_path_buf(),
        }));
    }
    bail!(
        "Refusing to delete {}: it isn't yours and isn't an empty folder.",
        path.display()
    )
}

/// Reverses a removal, newest step first.
pub fn undo(entry: &HistoryEntry) -> Result<()> {
    let mut failures = Vec::new();
    for step in entry.undo.iter().rev() {
        let result = match step {
            UndoStep::DnfTransaction { id } => run_checked(
                "pkexec",
                &[
                    "dnf".into(),
                    "history".into(),
                    "undo".into(),
                    "-y".into(),
                    id.to_string(),
                ],
            ),
            UndoStep::FlatpakInstall {
                reference,
                installation,
                origin,
            } => run_checked(
                "flatpak",
                &[
                    "install".into(),
                    format!("--{installation}"),
                    "-y".into(),
                    "--noninteractive".into(),
                    origin.clone(),
                    reference.clone(),
                ],
            ),
            UndoStep::RestoreFromTrash { uri, original } => {
                trash::restore(Path::new(uri), original).map(|_| String::new())
            }
            UndoStep::RecreateFolder { path } => run_checked(
                "pkexec",
                &[
                    "mkdir".into(),
                    "-p".into(),
                    path.to_string_lossy().into_owned(),
                ],
            ),
        };
        if let Err(e) = result {
            failures.push(e.to_string());
        }
    }
    if !failures.is_empty() {
        bail!(failures.join("\n\n"));
    }
    Ok(())
}

fn history_file() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".local/state"))
        .join("fedpm/history.json")
}

/// Newest first.
pub fn load_history() -> Vec<HistoryEntry> {
    std::fs::read_to_string(history_file())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

pub fn save_history(history: &[HistoryEntry]) -> Result<()> {
    let file = history_file();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, serde_json::to_string_pretty(history)?)?;
    Ok(())
}

/// The freedesktop.org trash in ~/.local/share/Trash, so trashed files show up
/// in Dolphin's trash too. Implemented directly because `gio trash` needs gvfs.
mod trash {
    use anyhow::{bail, Context, Result};
    use std::path::{Path, PathBuf};

    fn root() -> PathBuf {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::util::home().join(".local/share"))
            .join("Trash")
    }

    /// Moves `path` to the trash and returns where it ended up.
    pub fn put(path: &Path) -> Result<PathBuf> {
        let (files, info) = (root().join("files"), root().join("info"));
        std::fs::create_dir_all(&files)?;
        std::fs::create_dir_all(&info)?;

        let base = path
            .file_name()
            .context("nothing to trash")?
            .to_string_lossy()
            .into_owned();
        let name = (0..)
            .map(|n| {
                if n == 0 {
                    base.clone()
                } else {
                    format!("{base}.{n}")
                }
            })
            .find(|n| !files.join(n).exists() && !info.join(format!("{n}.trashinfo")).exists())
            .expect("an unused name exists");

        let info_file = info.join(format!("{name}.trashinfo"));
        let deleted_at = crate::usage::format_iso8601(super::now());
        std::fs::write(
            &info_file,
            format!(
                "[Trash Info]\nPath={}\nDeletionDate={deleted_at}\n",
                encode_path(path)
            ),
        )?;
        let destination = files.join(&name);
        if let Err(e) = std::fs::rename(path, &destination) {
            let _ = std::fs::remove_file(&info_file);
            bail!("could not move {} to the trash: {e}", path.display());
        }
        Ok(destination)
    }

    pub fn restore(trashed: &Path, original: &Path) -> Result<()> {
        if original.exists() {
            bail!("{} already exists; not overwriting it", original.display());
        }
        if let Some(dir) = original.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::rename(trashed, original)
            .with_context(|| format!("could not restore {}", original.display()))?;
        if let Some(name) = trashed.file_name() {
            let info = root()
                .join("info")
                .join(format!("{}.trashinfo", name.to_string_lossy()));
            let _ = std::fs::remove_file(info);
        }
        Ok(())
    }

    /// Percent-encodes a path as the trash spec requires.
    fn encode_path(path: &Path) -> String {
        path.to_string_lossy()
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asks dnf for a plan only (`--assumeno`), so nothing is removed.
    #[test]
    fn previews_rpm_removal_with_unused_dependencies() {
        let preview = preview(&[Target::Rpm {
            package: "flashrom.x86_64".into(),
        }])
        .expect("dnf should plan the removal");
        assert!(preview.lines.iter().any(|l| l.contains("flashrom.x86_64")));
        assert!(preview
            .lines
            .iter()
            .any(|l| l.contains("libftdi") && l.contains("unused")));
    }

    /// Trashes a throwaway file and restores it through the undo step.
    #[test]
    fn trashed_file_comes_back_on_undo() {
        let dir = std::env::temp_dir().join(format!("fedpm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("broken.desktop");
        std::fs::write(&file, "[Desktop Entry]\nExec=/nonexistent\n").unwrap();

        let entry = remove(&[Target::File { path: file.clone() }]);
        assert!(entry.problems.is_empty(), "{:?}", entry.problems);
        assert!(!file.exists());
        assert!(matches!(
            entry.undo.as_slice(),
            [UndoStep::RestoreFromTrash { .. }]
        ));

        undo(&entry).expect("restore from trash");
        assert!(file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
