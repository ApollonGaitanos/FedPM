//! One backend per installation source, all behind the same trait.

use crate::model::{App, Details, Inventory, Orphan, Source, Status};
use anyhow::Result;
use std::collections::BTreeMap;

mod appimage;
mod flatpak;
mod manual;
mod rpm;
mod snap;

/// What every installation source must provide.
/// Read-only for now; install and remove operations will be added here.
pub trait Backend: Send + Sync {
    /// Whether the underlying tool exists on this system (e.g. `snap`).
    fn available(&self) -> bool;
    fn apps(&self) -> Result<Vec<App>>;
    fn orphans(&self) -> Result<Vec<Orphan>>;
    fn details(&self, app: &App) -> Result<Details>;
}

pub fn backend_for(source: Source) -> Box<dyn Backend> {
    match source {
        Source::Rpm => Box::new(rpm::Rpm),
        Source::Flatpak => Box::new(flatpak::Flatpak),
        Source::Snap => Box::new(snap::Snap),
        Source::AppImage => Box::new(appimage::AppImage),
        Source::Manual => Box::new(manual::Manual),
    }
}

/// Scans every source in parallel and cross-checks the results.
pub fn scan_all() -> Inventory {
    let results: Vec<_> = std::thread::scope(|scope| {
        let workers: Vec<_> = Source::ALL
            .iter()
            .map(|&source| scope.spawn(move || scan_source(source)))
            .collect();
        workers
            .into_iter()
            .map(|w| w.join().expect("scan thread panicked"))
            .collect()
    });

    let mut inventory = Inventory::default();
    for (apps, orphans, status) in results {
        inventory.apps.extend(apps);
        inventory.orphans.extend(orphans);
        inventory.statuses.push(status);
    }

    flag_orphans_used_by_manual_apps(&mut inventory);

    inventory.apps.sort_by_key(|app| app.name.to_lowercase());
    // Risky items first, then the biggest ones.
    inventory.orphans.sort_by(|a, b| {
        b.risk
            .is_some()
            .cmp(&a.risk.is_some())
            .then(b.size.cmp(&a.size))
    });
    inventory
}

fn scan_source(source: Source) -> (Vec<App>, Vec<Orphan>, Status) {
    let backend = backend_for(source);
    if !backend.available() {
        let status = Status {
            source,
            ok: false,
            message: "not installed".into(),
        };
        return (Vec::new(), Vec::new(), status);
    }

    let mut errors = Vec::new();
    let apps = backend.apps().unwrap_or_else(|e| {
        errors.push(e.to_string());
        Vec::new()
    });
    let orphans = backend.orphans().unwrap_or_else(|e| {
        errors.push(e.to_string());
        Vec::new()
    });
    let status = Status {
        source,
        ok: errors.is_empty(),
        message: if errors.is_empty() {
            format!("{} apps", apps.len())
        } else {
            errors.join("; ")
        },
    };
    (apps, orphans, status)
}

/// dnf only knows about RPM dependencies. A tarball app that links against a system
/// library is invisible to it, so dnf may call that library "unneeded". Catch those.
fn flag_orphans_used_by_manual_apps(inventory: &mut Inventory) {
    let manual = backend_for(Source::Manual);
    let mut users: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for app in inventory.apps.iter().filter(|a| a.source == Source::Manual) {
        if let Ok(details) = manual.details(app) {
            for package in details.uses {
                users.entry(package).or_default().push(app.name.clone());
            }
        }
    }

    for orphan in inventory
        .orphans
        .iter_mut()
        .filter(|o| o.source == Source::Rpm)
    {
        if let Some(apps) = users.get(&orphan.id) {
            orphan.risk =
                Some(format!(
                "Used by {} (installed manually), which dnf can't see. Removing it will break {}.",
                apps.join(", "),
                if apps.len() == 1 { "that app" } else { "those apps" }
            ));
        }
    }
}
