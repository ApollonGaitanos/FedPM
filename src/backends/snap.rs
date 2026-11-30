//! Snap packages (only active when snapd is installed).

use super::Backend;
use crate::model::{App, Details, Orphan, Source, Target};
use crate::util::{run, which};
use anyhow::Result;

pub struct Snap;

struct Row {
    name: String,
    version: String,
    revision: String,
    notes: String,
}

impl Row {
    fn file(&self) -> String {
        format!("/var/lib/snapd/snaps/{}_{}.snap", self.name, self.revision)
    }

    fn file_size(&self) -> Option<u64> {
        std::fs::metadata(self.file()).ok().map(|m| m.len())
    }
}

/// Parses `snap list`: Name  Version  Rev  Tracking  Publisher  Notes
fn list(include_disabled: bool) -> Result<Vec<Row>> {
    let mut args = vec!["list", "--unicode=never"];
    if include_disabled {
        args.push("--all");
    }
    Ok(run("snap", &args)?
        .lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            (f.len() >= 3).then(|| Row {
                name: f[0].into(),
                version: f[1].into(),
                revision: f[2].into(),
                notes: f.get(5).copied().unwrap_or("-").into(),
            })
        })
        .collect())
}

impl Backend for Snap {
    fn available(&self) -> bool {
        which("snap").is_some()
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(list(false)?
            .into_iter()
            .map(|row| {
                let is_base = ["base", "core", "snapd"]
                    .iter()
                    .any(|n| row.notes.contains(n));
                App {
                    source: Source::Snap,
                    id: row.name.clone(),
                    size: row.file_size(),
                    location: row.file(),
                    summary: if is_base {
                        "Base snap (runtime)".into()
                    } else {
                        String::new()
                    },
                    gui: !is_base,
                    name: row.name,
                    version: row.version,
                    meta: row.revision,
                }
            })
            .collect())
    }

    /// Old revisions snapd keeps around after an update.
    fn orphans(&self) -> Result<Vec<Orphan>> {
        Ok(list(true)?
            .into_iter()
            .filter(|row| row.notes.contains("disabled"))
            .map(|row| Orphan {
                source: Source::Snap,
                target: Some(Target::Snap {
                    name: row.name.clone(),
                    revision: row.revision.clone(),
                }),
                id: format!("{}_{}", row.name, row.revision),
                name: format!("{} (rev {})", row.name, row.revision),
                size: row.file_size(),
                version: row.version,
                reason: "Old disabled revision kept after an update".into(),
                risk: None,
                last_used: None,
            })
            .collect())
    }

    fn details(&self, app: &App) -> Result<Details> {
        let mut details = Details::default();
        if let Ok(info) = run("snap", &["info", "--verbose", &app.id]) {
            details.uses.extend(
                info.lines()
                    .filter_map(|line| line.strip_prefix("base:"))
                    .map(|base| format!("Base: {}", base.trim())),
            );
        }
        if let Ok(connections) = run("snap", &["connections", &app.id]) {
            details
                .uses
                .extend(connections.lines().skip(1).filter_map(|line| {
                    let f: Vec<&str> = line.split_whitespace().collect();
                    (f.len() >= 3 && f[2] != "-").then(|| format!("Interface: {} → {}", f[0], f[2]))
                }));
        }
        details
            .notes
            .push("Snaps bundle their own libraries and don't depend on RPM packages.".into());
        Ok(details)
    }
}
