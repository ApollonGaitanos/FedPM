use super::Backend;
use crate::model::{App, Details, Orphan, Source};
use crate::util::{run, which};
use anyhow::Result;

pub struct Snap;

struct Row {
    name: String,
    version: String,
    rev: String,
    notes: String,
}

/// `snap list [--all]`: Name Version Rev Tracking Publisher Notes
fn list(all: bool) -> Result<Vec<Row>> {
    let args: &[&str] = if all { &["list", "--all", "--unicode=never"] } else { &["list", "--unicode=never"] };
    let out = run("snap", args)?;
    Ok(out
        .lines()
        .skip(1)
        .filter_map(|l| {
            let c: Vec<&str> = l.split_whitespace().collect();
            (c.len() >= 3).then(|| Row {
                name: c[0].into(),
                version: c[1].into(),
                rev: c[2].into(),
                notes: c.get(5).copied().unwrap_or("-").into(),
            })
        })
        .collect())
}

impl Backend for Snap {
    fn source(&self) -> Source {
        Source::Snap
    }

    fn available(&self) -> bool {
        which("snap").is_some()
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(list(false)?
            .into_iter()
            .map(|r| {
                let base = r.notes.contains("base") || r.notes.contains("snapd") || r.notes.contains("core");
                let path = format!("/var/lib/snapd/snaps/{}_{}.snap", r.name, r.rev);
                App {
                    source: Source::Snap,
                    id: r.name.clone(),
                    size: std::fs::metadata(&path).ok().map(|m| m.len()),
                    location: path,
                    summary: if base { "Βασικό snap (runtime)".into() } else { String::new() },
                    gui: !base,
                    name: r.name,
                    version: r.version,
                    meta: r.rev,
                }
            })
            .collect())
    }

    /// Παλιές, απενεργοποιημένες εκδόσεις που κρατάει το snapd.
    fn orphans(&self) -> Result<Vec<Orphan>> {
        Ok(list(true)?
            .into_iter()
            .filter(|r| r.notes.contains("disabled"))
            .map(|r| {
                let path = format!("/var/lib/snapd/snaps/{}_{}.snap", r.name, r.rev);
                Orphan {
                    source: Source::Snap,
                    name: format!("{} (rev {})", r.name, r.rev),
                    version: r.version,
                    size: std::fs::metadata(&path).ok().map(|m| m.len()),
                    reason: "Παλιά απενεργοποιημένη έκδοση".into(),
                }
            })
            .collect())
    }

    fn details(&self, app: &App) -> Result<Details> {
        let mut d = Details::default();
        if let Ok(out) = run("snap", &["info", "--verbose", &app.id]) {
            for line in out.lines() {
                if let Some(b) = line.strip_prefix("base:") {
                    d.uses.push(format!("Base: {}", b.trim()));
                }
            }
        }
        if let Ok(out) = run("snap", &["connections", &app.id]) {
            d.uses.extend(
                out.lines()
                    .skip(1)
                    .filter_map(|l| {
                        let c: Vec<&str> = l.split_whitespace().collect();
                        (c.len() >= 3 && c[2] != "-").then(|| format!("Interface: {} → {}", c[0], c[2]))
                    }),
            );
        }
        d.notes.push("Τα snaps περιέχουν τις βιβλιοθήκες τους· δεν εξαρτώνται από πακέτα RPM.".into());
        Ok(d)
    }
}
