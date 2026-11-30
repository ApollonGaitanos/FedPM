//! RPM packages, queried through dnf5 and rpm.

use super::Backend;
use crate::model::{App, Details, Orphan, Source};
use crate::util::{run, run_lenient, which};
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub struct Rpm;

struct Package {
    name: String,
    arch: String,
    version: String,
    size: Option<u64>,
    summary: String,
}

impl Package {
    /// `name.arch`, which tells multilib twins (x86_64 / i686) apart.
    fn nevra_key(&self) -> String {
        format!("{}.{}", self.name, self.arch)
    }
}

/// Runs `dnf repoquery` against installed packages only, so no repo metadata is downloaded.
fn query_installed(filter: &str) -> Result<Vec<Package>> {
    let format = "%{name}|%{arch}|%{evr}|%{installsize}|%{summary}\n";
    let out = run(
        "dnf",
        &[
            "-q",
            "repoquery",
            "--disablerepo=*",
            "--queryformat",
            format,
            filter,
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(5, '|');
            Some(Package {
                name: fields.next()?.to_string(),
                arch: fields.next()?.to_string(),
                version: fields.next()?.to_string(),
                size: fields.next()?.parse().ok(),
                summary: fields.next().unwrap_or_default().to_string(),
            })
        })
        .collect())
}

/// Packages that install a launcher into /usr/share/applications.
fn packages_with_launchers() -> HashSet<String> {
    let Ok(dir) = std::fs::read_dir("/usr/share/applications") else {
        return HashSet::new();
    };
    let mut args = vec!["-qf".to_string(), "--qf".into(), "%{NAME}\n".into()];
    args.extend(
        dir.filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "desktop"))
            .map(|p| p.to_string_lossy().into_owned()),
    );
    run_lenient("rpm", &args)
        .lines()
        .filter(|line| !line.contains(' '))
        .map(str::to_string)
        .collect()
}

/// Turns capabilities into the installed packages behind them.
/// `mode` is `--whatprovides` (dependencies) or `--whatrequires` (dependents).
fn packages_for(mode: &str, capabilities: &[String], exclude: &str) -> Vec<String> {
    if capabilities.is_empty() {
        return Vec::new();
    }
    let mut args = vec![
        "-q".to_string(),
        mode.into(),
        "--qf".into(),
        "%{NAME}\n".into(),
    ];
    args.extend(capabilities.iter().cloned());
    run_lenient("rpm", &args)
        .lines()
        .filter(|line| !line.is_empty() && !line.contains(' ') && *line != exclude)
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn capabilities(tag: &str, package: &str) -> Vec<String> {
    let format = format!("[%{{{tag}}}\n]");
    run_lenient("rpm", &["-q".into(), "--qf".into(), format, package.into()])
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with("rpmlib("))
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Commands each package installs into a bin directory: package → [command].
fn commands_in(packages: &[String]) -> BTreeMap<String, Vec<String>> {
    let mut args = vec![
        "-q".to_string(),
        "--qf".into(),
        "[%{=NEVRA}\t%{FILENAMES}\n]".into(),
    ];
    args.extend(packages.iter().cloned());
    let mut commands: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in run_lenient("rpm", &args).lines() {
        let Some((nevra, file)) = line.split_once('\t') else {
            continue;
        };
        let in_bin = ["/usr/bin/", "/usr/sbin/"].iter().any(|dir| {
            file.strip_prefix(dir)
                .is_some_and(|rest| !rest.is_empty() && !rest.contains('/'))
        });
        if in_bin {
            let key = packages
                .iter()
                .find(|p| nevra_matches(nevra, p))
                .cloned()
                .unwrap_or_default();
            let command = file.rsplit('/').next().unwrap_or(file).to_string();
            commands.entry(key).or_default().push(command);
        }
    }
    commands
}

/// Does a full NEVRA (`vpnc-0.5.3-5.fc45.x86_64`) belong to `name.arch`?
fn nevra_matches(nevra: &str, name_arch: &str) -> bool {
    let Some((name, arch)) = name_arch.rsplit_once('.') else {
        return false;
    };
    nevra.ends_with(&format!(".{arch}"))
        && nevra.strip_prefix(name).is_some_and(|rest| {
            rest.starts_with('-') && rest[1..].starts_with(|c: char| c.is_ascii_digit())
        })
}

impl Backend for Rpm {
    fn available(&self) -> bool {
        which("rpm").is_some() && which("dnf").is_some()
    }

    fn apps(&self) -> Result<Vec<App>> {
        let graphical = packages_with_launchers();
        Ok(query_installed("--userinstalled")?
            .into_iter()
            .map(|pkg| App {
                source: Source::Rpm,
                id: pkg.name.clone(),
                gui: graphical.contains(&pkg.name),
                name: pkg.name,
                version: pkg.version,
                size: pkg.size,
                location: "/usr".into(),
                summary: pkg.summary,
                meta: String::new(),
            })
            .collect())
    }

    /// What `dnf autoremove` would remove, with a second opinion on each package.
    fn orphans(&self) -> Result<Vec<Orphan>> {
        let unneeded = query_installed("--unneeded")?;
        let keys: Vec<String> = unneeded.iter().map(Package::nevra_key).collect();
        let unneeded_names: HashSet<&str> = unneeded.iter().map(|p| p.name.as_str()).collect();
        let commands = commands_in(&keys);

        Ok(unneeded
            .iter()
            .map(|pkg| {
                let key = pkg.nevra_key();
                let dependents = packages_for(
                    "--whatrequires",
                    &capabilities("PROVIDENAME", &key),
                    &pkg.name,
                );

                let reason = if dependents.is_empty() {
                    "Installed as a dependency; nothing requires it anymore".to_string()
                } else if dependents
                    .iter()
                    .all(|d| unneeded_names.contains(d.as_str()))
                {
                    format!("Only required by other orphans: {}", dependents.join(", "))
                } else {
                    "Installed as a dependency; dnf no longer needs it".to_string()
                };

                // Multilib twins install the same commands, so the 32-bit warning matters more.
                let risk = if pkg.arch == "i686" {
                    Some(
                        "32-bit library. Steam and Wine games may load it without declaring it."
                            .into(),
                    )
                } else {
                    commands.get(&key).map(|cmds| {
                        format!(
                            "Ships commands you might run yourself: {}. Keep it if you use them.",
                            cmds.join(", ")
                        )
                    })
                };

                Orphan {
                    source: Source::Rpm,
                    id: pkg.name.clone(),
                    name: if pkg.arch == "i686" {
                        format!("{} (32-bit)", pkg.name)
                    } else {
                        pkg.name.clone()
                    },
                    version: pkg.version.clone(),
                    size: pkg.size,
                    reason,
                    risk,
                }
            })
            .collect())
    }

    fn details(&self, app: &App) -> Result<Details> {
        let package = app.id.as_str();
        let uses = packages_for(
            "--whatprovides",
            &capabilities("REQUIRENAME", package),
            package,
        );
        let used_by = packages_for(
            "--whatrequires",
            &capabilities("PROVIDENAME", package),
            package,
        );

        let mut notes = Vec::new();
        if used_by.is_empty() {
            notes.push(
                "No other package depends on it, so removing it won't break other packages.".into(),
            );
        }
        Ok(Details {
            uses,
            used_by,
            notes,
        })
    }
}
