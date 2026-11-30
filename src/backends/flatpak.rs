use super::Backend;
use crate::model::{App, Details, Orphan, Source};
use crate::util::{parse_size, run, which};
use anyhow::Result;
use std::collections::HashSet;

pub struct Flatpak;

#[derive(Clone, Debug)]
struct Ref {
    id: String,
    branch: String,
    /// π.χ. "org.kde.Platform/x86_64/6.10"
    full: String,
    installation: String,
    name: String,
    version: String,
    size: Option<u64>,
    runtime: String,
}

fn list(kind: &str) -> Result<Vec<Ref>> {
    let out = run(
        "flatpak",
        &[
            "list",
            kind,
            "--columns=application,name,version,size,runtime,installation,ref,branch",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            (c.len() >= 8).then(|| Ref {
                id: c[0].into(),
                name: c[1].into(),
                version: c[2].into(),
                size: parse_size(c[3]),
                runtime: c[4].into(),
                installation: c[5].into(),
                full: c[6].into(),
                branch: c[7].into(),
            })
        })
        .collect())
}

/// Extension points που δηλώνει ένα ref: (id επέκτασης, αποδεκτές εκδόσεις).
fn extension_points(r: &Ref) -> Vec<(String, Vec<String>)> {
    let inst = format!("--{}", r.installation);
    let Ok(meta) = run("flatpak", &["info", &inst, "--show-metadata", &r.full]) else {
        return vec![];
    };
    let mut points = Vec::new();
    let mut cur: Option<(String, Vec<String>)> = None;
    for line in meta.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            points.extend(cur.take());
            if let Some(id) = line.strip_prefix("[Extension ").and_then(|s| s.strip_suffix(']')) {
                cur = Some((id.to_string(), vec![]));
            }
        } else if let (Some((_, versions)), Some((k, v))) = (cur.as_mut(), line.split_once('=')) {
            // Το flatpak γράφει άλλοτε "key=value" κι άλλοτε "key = value".
            match k.trim() {
                "versions" | "version" => versions.extend(
                    v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
                ),
                _ => {}
            }
        }
    }
    points.extend(cur);
    for (_, v) in points.iter_mut() {
        if v.is_empty() {
            v.push(r.branch.clone());
        }
    }
    points
}

impl Backend for Flatpak {
    fn source(&self) -> Source {
        Source::Flatpak
    }

    fn available(&self) -> bool {
        which("flatpak").is_some()
    }

    fn apps(&self) -> Result<Vec<App>> {
        Ok(list("--app")?
            .into_iter()
            .map(|r| App {
                source: Source::Flatpak,
                id: r.full.clone(),
                name: r.name,
                version: r.version,
                size: r.size,
                location: format!("{} · {}", r.installation, r.id),
                summary: String::new(),
                gui: true,
                meta: r.runtime,
            })
            .collect())
    }

    /// Runtimes/επεκτάσεις που δεν τις χρειάζεται καμία εφαρμογή.
    /// Ξεκινάμε από τα apps και τα runtimes τους και ακολουθούμε τα
    /// [Extension …] των metadata μέχρι να μη βρεθεί τίποτα νέο.
    fn orphans(&self) -> Result<Vec<Orphan>> {
        let apps = list("--app")?;
        let runtimes = list("--runtime")?;

        let mut used: HashSet<String> = HashSet::new();
        let mut queue: Vec<Ref> = apps.clone();
        for a in &apps {
            if let Some(rt) = runtimes.iter().find(|r| r.full == a.runtime) {
                if used.insert(rt.full.clone()) {
                    queue.push(rt.clone());
                }
            }
        }

        while let Some(r) = queue.pop() {
            for (ext, versions) in extension_points(&r) {
                for rt in &runtimes {
                    let id_match = rt.id == ext || rt.id.starts_with(&format!("{ext}."));
                    if id_match && versions.contains(&rt.branch) && used.insert(rt.full.clone()) {
                        queue.push(rt.clone());
                    }
                }
            }
        }

        Ok(runtimes
            .into_iter()
            .filter(|r| !used.contains(&r.full))
            .map(|r| Orphan {
                source: Source::Flatpak,
                name: format!("{} ({})", r.id, r.branch),
                version: r.version,
                size: r.size,
                reason: "Runtime/επέκταση που δεν τη χρησιμοποιεί καμία εφαρμογή".into(),
            })
            .collect())
    }

    fn details(&self, app: &App) -> Result<Details> {
        let mut d = Details::default();
        if !app.meta.is_empty() {
            d.uses.push(format!("Runtime: {}", app.meta));
        }
        d.used_by = list("--app")?
            .into_iter()
            .filter(|a| a.runtime == app.meta && a.full != app.id)
            .map(|a| format!("{} (μοιράζεται το ίδιο runtime)", a.name))
            .collect();
        d.notes.push(
            "Οι εφαρμογές Flatpak τρέχουν σε sandbox και δεν χρησιμοποιούν πακέτα RPM του συστήματος."
                .into(),
        );
        if d.used_by.is_empty() {
            d.notes.push("Είναι η μόνη εφαρμογή σε αυτό το runtime· αν τη διαγράψεις, το runtime θα μείνει ορφανό.".into());
        }
        Ok(d)
    }
}
