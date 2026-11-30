//! RPM packages, queried through dnf5 and rpm.

use super::Backend;
use crate::model::{App, Details, Orphan, Source, Target};
use crate::usage::UsageProbe;
use crate::util::{run, run_lenient, which};
use anyhow::Result;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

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

/// Install time and file list of each package, keyed by `name.arch`.
fn package_files(keys: &[String]) -> HashMap<String, (i64, Vec<PathBuf>)> {
    let mut args = vec![
        "-q".to_string(),
        "--qf".into(),
        "[%{=NAME}.%{=ARCH}\t%{=INSTALLTIME}\t%{FILENAMES}\n]".into(),
    ];
    args.extend(keys.iter().cloned());
    let mut packages: HashMap<String, (i64, Vec<PathBuf>)> = HashMap::new();
    for line in run_lenient("rpm", &args).lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(key), Some(installed), Some(file)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let entry = packages
            .entry(key.to_string())
            .or_insert_with(|| (installed.parse().unwrap_or(0), Vec::new()));
        entry.1.push(PathBuf::from(file));
    }
    packages
}

/// Names of the commands among a package's files.
fn commands(files: &[PathBuf]) -> Vec<String> {
    files
        .iter()
        .filter(|f| {
            f.parent()
                .is_some_and(|dir| dir == Path::new("/usr/bin") || dir == Path::new("/usr/sbin"))
        })
        .filter_map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect()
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
        let files = package_files(&keys);
        let mut probe = UsageProbe::new();

        Ok(unneeded
            .iter()
            .map(|pkg| {
                let key = pkg.nevra_key();
                let (installed_at, pkg_files) = files.get(&key).cloned().unwrap_or_default();
                let last_use = probe.last_use(&pkg_files, installed_at);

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

                // Real recent use beats every other hint. Multilib twins install the
                // same commands, so for 32-bit packages the 32-bit warning matters more.
                let shipped_commands = commands(&pkg_files);
                let risk = if last_use.days_since_use().is_some_and(|days| days <= 30) {
                    Some(
                        "Something read its files recently, so it is probably still in use.".into(),
                    )
                } else if pkg.arch == "i686" {
                    Some(
                        "32-bit library. Steam and Wine games may load it without declaring it."
                            .into(),
                    )
                } else if !shipped_commands.is_empty() {
                    Some(format!(
                        "Ships commands you might run yourself: {}. Keep it if you use them.",
                        shipped_commands.join(", ")
                    ))
                } else {
                    None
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
                    last_used: last_use.describe(),
                    target: Some(Target::Rpm { package: key }),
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
