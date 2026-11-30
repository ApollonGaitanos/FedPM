use super::Backend;
use crate::model::{App, Details, Orphan, Source};
use crate::util::{run, run_lenient, which};
use anyhow::Result;
use std::collections::{BTreeSet, HashSet};

pub struct Rpm;

const QF: &str = "%{name}|%{evr}|%{installsize}|%{summary}\n";

/// `dnf repoquery` μόνο πάνω στα εγκατεστημένα (χωρίς λήψη metadata από repos).
fn repoquery(extra: &[&str]) -> Result<String> {
    let mut args = vec!["-q", "repoquery", "--disablerepo=*", "--queryformat", QF];
    args.extend_from_slice(extra);
    run("dnf", &args)
}

fn parse_line(line: &str) -> Option<(String, String, Option<u64>, String)> {
    let mut it = line.splitn(4, '|');
    Some((
        it.next()?.to_string(),
        it.next()?.to_string(),
        it.next()?.parse().ok(),
        it.next().unwrap_or("").to_string(),
    ))
}

/// Πακέτα που έχουν .desktop στο /usr/share/applications.
fn gui_packages() -> HashSet<String> {
    let Ok(rd) = std::fs::read_dir("/usr/share/applications") else { return HashSet::new() };
    let mut args: Vec<String> = vec!["-qf".into(), "--qf".into(), "%{NAME}\n".into()];
    args.extend(
        rd.filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
            .map(|p| p.to_string_lossy().into_owned()),
    );
    run_lenient("rpm", &args)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.contains(' '))
        .map(str::to_string)
        .collect()
}

impl Backend for Rpm {
    fn source(&self) -> Source {
        Source::Rpm
    }

    fn available(&self) -> bool {
        which("rpm").is_some() && which("dnf").is_some()
    }

    fn apps(&self) -> Result<Vec<App>> {
        let gui = gui_packages();
        let out = repoquery(&["--userinstalled"])?;
        Ok(out
            .lines()
            .filter_map(parse_line)
            .map(|(name, version, size, summary)| App {
                source: Source::Rpm,
                id: name.clone(),
                gui: gui.contains(&name),
                name,
                version,
                size,
                location: "/usr".into(),
                summary,
                meta: String::new(),
            })
            .collect())
    }

    fn orphans(&self) -> Result<Vec<Orphan>> {
        let out = repoquery(&["--unneeded"])?;
        Ok(out
            .lines()
            .filter_map(parse_line)
            .map(|(name, version, size, _)| Orphan {
                source: Source::Rpm,
                name,
                version,
                size,
                reason: "Εξάρτηση που δεν τη χρειάζεται πλέον κανένα πακέτο".into(),
            })
            .collect())
    }

    fn details(&self, app: &App) -> Result<Details> {
        let name = app.id.as_str();

        // Τι χρησιμοποιεί: requires → ποιο πακέτο τα παρέχει.
        let reqs: Vec<String> = run("rpm", &["-q", "--qf", "[%{REQUIRENAME}\n]", name])?
            .lines()
            .filter(|l| !l.starts_with("rpmlib(") && !l.is_empty())
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let uses = resolve(&["-q", "--whatprovides"], &reqs, name);

        // Ποιος το χρησιμοποιεί: provides → ποιο πακέτο τα απαιτεί.
        let provides: Vec<String> = run("rpm", &["-q", "--qf", "[%{PROVIDENAME}\n]", name])?
            .lines()
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let used_by = resolve(&["-q", "--whatrequires"], &provides, name);

        let mut notes = Vec::new();
        if used_by.is_empty() {
            notes.push("Κανένα άλλο πακέτο δεν το χρειάζεται — η διαγραφή του δεν σπάει τίποτα άλλο.".into());
        }
        Ok(Details { uses, used_by, notes })
    }
}

fn resolve(base: &[&str], caps: &[String], exclude: &str) -> Vec<String> {
    if caps.is_empty() {
        return vec![];
    }
    let mut args: Vec<String> = base.iter().map(|s| s.to_string()).collect();
    args.push("--qf".into());
    args.push("%{NAME}\n".into());
    args.extend(caps.iter().cloned());
    run_lenient("rpm", &args)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.contains(' ') && !l.is_empty() && *l != exclude)
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}
