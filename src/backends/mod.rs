use crate::model::{App, Details, Inventory, Orphan, Source, Status};
use anyhow::Result;

mod appimage;
mod flatpak;
mod manual;
mod rpm;
mod snap;

/// Κοινή διεπαφή για κάθε πηγή εφαρμογών.
/// Στο MVP όλα είναι read-only· η εγκατάσταση/διαγραφή θα μπει εδώ αργότερα.
pub trait Backend: Send + Sync {
    fn source(&self) -> Source;
    /// Αν το εργαλείο υπάρχει στο σύστημα (π.χ. `snap`).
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

/// Σαρώνει όλες τις πηγές παράλληλα.
pub fn scan_all() -> Inventory {
    let results: Vec<_> = std::thread::scope(|s| {
        let handles: Vec<_> = Source::ALL
            .iter()
            .map(|&src| s.spawn(move || scan_one(src)))
            .collect();
        handles.into_iter().map(|h| h.join().expect("scan thread panicked")).collect()
    });

    let mut inv = Inventory::default();
    for (apps, orphans, status) in results {
        inv.apps.extend(apps);
        inv.orphans.extend(orphans);
        inv.statuses.push(status);
    }
    inv.apps.sort_by_key(|a| a.name.to_lowercase());
    inv.orphans.sort_by(|a, b| b.size.cmp(&a.size));
    inv
}

fn scan_one(src: Source) -> (Vec<App>, Vec<Orphan>, Status) {
    let b = backend_for(src);
    if !b.available() {
        let status = Status { source: src, ok: false, message: "δεν είναι εγκατεστημένο".into() };
        return (vec![], vec![], status);
    }
    let mut errors = Vec::new();
    let apps = b.apps().unwrap_or_else(|e| {
        errors.push(e.to_string());
        vec![]
    });
    let orphans = b.orphans().unwrap_or_else(|e| {
        errors.push(e.to_string());
        vec![]
    });
    let status = Status {
        source: src,
        ok: errors.is_empty(),
        message: if errors.is_empty() {
            format!("{} εφαρμογές", apps.len())
        } else {
            errors.join("; ")
        },
    };
    (apps, orphans, status)
}
