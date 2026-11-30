//! Flatpak apps and runtimes, system and user installations.

use super::Backend;
use crate::model::{App, Details, Orphan, Source, Target};
use crate::util::{parse_size, run, which};
use anyhow::Result;
use std::collections::HashSet;

pub struct Flatpak;

#[derive(Clone, Debug)]
struct Installed {
    id: String,
    name: String,
    version: String,
    size: Option<u64>,
    /// The runtime an app runs on, e.g. "org.kde.Platform/x86_64/6.10".
    runtime: String,
    /// "system" or "user".
    installation: String,
    /// Full ref, e.g. "org.kde.Platform/x86_64/6.10".
    reference: String,
    branch: String,
    /// Remote it was installed from, e.g. "flathub".
    origin: String,
}

fn list(kind: &str) -> Result<Vec<Installed>> {
    let columns = "--columns=application,name,version,size,runtime,installation,ref,branch,origin";
    let out = run("flatpak", &["list", kind, columns])?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            (f.len() >= 9).then(|| Installed {
                id: f[0].into(),
                name: f[1].into(),
                version: f[2].into(),
                size: parse_size(f[3]),
                runtime: f[4].into(),
                installation: f[5].into(),
                reference: f[6].into(),
                branch: f[7].into(),
                origin: f[8].into(),
            })
        })
        .collect())
}

/// An extension point declared in a ref's metadata, e.g.
/// `[Extension org.freedesktop.Platform.GL]` with `versions = 25.08;25.08-extra`.
struct ExtensionPoint {
    id: String,
    versions: Vec<String>,
}

impl ExtensionPoint {
    fn accepts(&self, runtime: &Installed) -> bool {
        let id_matches = runtime.id == self.id || runtime.id.starts_with(&format!("{}.", self.id));
        id_matches && self.versions.contains(&runtime.branch)
    }
}

fn extension_points(item: &Installed) -> Vec<ExtensionPoint> {
    let installation = format!("--{}", item.installation);
    let Ok(metadata) = run(
        "flatpak",
        &["info", &installation, "--show-metadata", &item.reference],
    ) else {
        return Vec::new();
    };

    let mut points = Vec::new();
    let mut current: Option<ExtensionPoint> = None;
    for line in metadata.lines().map(str::trim) {
        if line.starts_with('[') {
            points.extend(current.take());
            current = line
                .strip_prefix("[Extension ")
                .and_then(|rest| rest.strip_suffix(']'))
                .map(|id| ExtensionPoint {
                    id: id.to_string(),
                    versions: Vec::new(),
                });
        } else if let (Some(point), Some((key, value))) = (current.as_mut(), line.split_once('=')) {
            // Metadata uses both "key=value" and "key = value".
            if matches!(key.trim(), "version" | "versions") {
                point.versions.extend(
                    value
                        .split(';')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(String::from),
                );
            }
        }
    }
    points.extend(current);

    // Without an explicit version, an extension must match the declaring ref's branch.
    for point in &mut points {
        if point.versions.is_empty() {
            point.versions.push(item.branch.clone());
        }
    }
    points
}

impl Backend for Flatpak {
    fn available(&self) -> bool {
        which("flatpak").is_some()
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(list("--app")?
            .into_iter()
            .map(|app| App {
                source: Source::Flatpak,
                id: app.reference,
                location: format!("{} · {}", app.installation, app.id),
                name: app.name,
                version: app.version,
                size: app.size,
                summary: String::new(),
                gui: true,
                meta: app.runtime,
            })
            .collect())
    }

    /// Runtimes and extensions no installed app can reach.
    ///
    /// Starting from the apps and their runtimes, follow every `[Extension …]`
    /// declaration until nothing new is found. Whatever is left over is unused.
    /// This keeps GL drivers and codecs that a KDE/GNOME runtime pulls in.
    fn orphans(&self) -> Result<Vec<Orphan>> {
        let apps = list("--app")?;
        let runtimes = list("--runtime")?;

        let mut reachable: HashSet<String> = HashSet::new();
        let mut to_visit: Vec<Installed> = apps.clone();
        for app in &apps {
            if let Some(runtime) = runtimes.iter().find(|r| r.reference == app.runtime) {
                if reachable.insert(runtime.reference.clone()) {
                    to_visit.push(runtime.clone());
                }
            }
        }
        while let Some(item) = to_visit.pop() {
            for point in extension_points(&item) {
                for runtime in runtimes.iter().filter(|r| point.accepts(r)) {
                    if reachable.insert(runtime.reference.clone()) {
                        to_visit.push(runtime.clone());
                    }
                }
            }
        }

        Ok(runtimes
            .into_iter()
            .filter(|r| !reachable.contains(&r.reference))
            .map(|r| Orphan {
                source: Source::Flatpak,
                target: Some(Target::Flatpak {
                    reference: r.reference.clone(),
                    installation: r.installation.clone(),
                    origin: r.origin.clone(),
                }),
                id: r.reference.clone(),
                name: format!("{} ({})", r.id, r.branch),
                version: r.version,
                size: r.size,
                reason: "Runtime or extension that no installed app uses".into(),
                risk: None,
                last_used: None,
            })
            .collect())
    }

    fn details(&self, app: &App) -> Result<Details> {
        let mut details = Details::default();
        if !app.meta.is_empty() {
            details.uses.push(format!("Runtime: {}", app.meta));
        }
        details.used_by = list("--app")?
            .into_iter()
            .filter(|other| other.runtime == app.meta && other.reference != app.id)
            .map(|other| format!("{} (shares the same runtime)", other.name))
            .collect();

        details
            .notes
            .push("Runs sandboxed and doesn't use any of the system's RPM packages.".into());
        if details.used_by.is_empty() {
            details.notes.push(
                "It's the only app on this runtime: removing it leaves the runtime unused.".into(),
            );
        }
        Ok(details)
    }
}
