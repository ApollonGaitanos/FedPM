//! Small helpers: running commands, sizes, file detection and .desktop parsing.

use anyhow::{bail, Context, Result};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Runs a command and returns its stdout; fails on a non-zero exit code.
pub fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("could not run `{cmd}`"))?;
    if !out.status.success() {
        bail!(
            "`{cmd} {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs a command and returns its stdout even when it exits with an error.
/// Useful for queries like `rpm -qf a b c` where some arguments may not match.
pub fn run_lenient(cmd: &str, args: &[String]) -> String {
    Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Resolves a program name through $PATH (absolute paths are checked as-is).
pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        let path = PathBuf::from(program);
        return path.exists().then_some(path);
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/".into())
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Parses sizes as printed by flatpak, e.g. "91.6 MB", "650.2 kB", "1.1 GB".
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim().replace('\u{a0}', " ");
    let (number, unit) = text.split_once(' ')?;
    let number: f64 = number.replace(',', ".").parse().ok()?;
    let factor = match unit.trim().to_ascii_lowercase().as_str() {
        "b" | "bytes" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        _ => return None,
    };
    Some((number * factor) as u64)
}

/// Total size of a file or folder (symlinks are not followed).
pub fn disk_usage(path: &Path) -> u64 {
    if path.is_file() {
        return path.metadata().map(|m| m.len()).unwrap_or(0);
    }
    walkdir::WalkDir::new(path)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .filter_map(|entry| entry.metadata().ok())
        .map(|m| m.len())
        .sum()
}

fn file_header(path: &Path) -> Option<[u8; 16]> {
    let mut header = [0u8; 16];
    std::fs::File::open(path)
        .ok()?
        .read_exact(&mut header)
        .ok()?;
    Some(header)
}

pub fn is_elf(path: &Path) -> bool {
    file_header(path).is_some_and(|h| h.starts_with(b"\x7fELF"))
}

/// AppImages are ELF files carrying "AI" plus a type byte (1 or 2) at offset 8.
pub fn is_appimage(path: &Path) -> bool {
    file_header(path)
        .is_some_and(|h| h.starts_with(b"\x7fELF") && &h[8..10] == b"AI" && matches!(h[10], 1 | 2))
}

/// The RPM package owning `path`, if any.
pub fn rpm_owner(path: &Path) -> Option<String> {
    let out = Command::new("rpm")
        .args(["-qf", "--qf", "%{NAME}\n"])
        .arg(path)
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    (!name.is_empty()).then_some(name)
}

/// The owning RPM package for each path, in order, using a single `rpm` call.
pub fn rpm_owners(paths: &[PathBuf]) -> Vec<Option<String>> {
    if paths.is_empty() {
        return Vec::new();
    }
    let mut args = vec!["-qf".to_string(), "--qf".into(), "%{NAME}\n".into()];
    args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
    let out = run_lenient("rpm", &args);
    let lines: Vec<&str> = out.lines().collect();
    if lines.len() != paths.len() {
        // rpm printed "not owned" messages elsewhere; fall back to one query per path.
        return paths.iter().map(|p| rpm_owner(p)).collect();
    }
    lines
        .into_iter()
        .map(|line| {
            let line = line.trim();
            (!line.is_empty() && !line.contains(' ')).then(|| line.to_string())
        })
        .collect()
}

/// The parts of a `.desktop` launcher we care about (the [Desktop Entry] group only).
#[derive(Clone, Debug, Default)]
pub struct DesktopEntry {
    pub path: PathBuf,
    pub name: String,
    pub exec: String,
    pub hidden: bool,
}

impl DesktopEntry {
    pub fn parse(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut entry = DesktopEntry {
            path: path.to_path_buf(),
            ..Default::default()
        };
        let mut in_main_group = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                in_main_group = line == "[Desktop Entry]";
            } else if in_main_group {
                if let Some(value) = line.strip_prefix("Name=") {
                    entry.name = value.to_string();
                } else if let Some(value) = line.strip_prefix("Exec=") {
                    entry.exec = value.to_string();
                } else if line == "NoDisplay=true" || line == "Hidden=true" {
                    entry.hidden = true;
                }
            }
        }
        (!entry.exec.is_empty()).then_some(entry)
    }

    /// The program the launcher starts, skipping `env VAR=value` prefixes.
    pub fn program(&self) -> Option<String> {
        let mut words = exec_words(&self.exec).into_iter();
        let first = words.next()?;
        if first == "env" || first.ends_with("/env") {
            return words.find(|w| !w.contains('=') && !w.starts_with('-'));
        }
        Some(first)
    }

    /// Launchers that go through another app manager (Steam, Flatpak, …) aren't ours to judge.
    pub fn is_foreign_launcher(&self) -> bool {
        let program = self.program().unwrap_or_default();
        let base = program.rsplit('/').next().unwrap_or(&program);
        matches!(
            base,
            "steam" | "flatpak" | "snap" | "xdg-open" | "lutris" | "heroic" | "gtk-launch"
        )
    }
}

/// Splits an Exec= value into words, honouring quotes and dropping %f-style field codes.
fn exec_words(exec: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => word.extend(chars.next()),
            ' ' | '\t' if !quoted => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words.retain(|w| !(w.len() == 2 && w.starts_with('%')));
    words
}

/// All launchers in ~/.local/share/applications.
pub fn user_desktop_entries() -> Vec<DesktopEntry> {
    let Ok(dir) = std::fs::read_dir(home().join(".local/share/applications")) else {
        return Vec::new();
    };
    dir.filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "desktop"))
        .filter_map(|path| DesktopEntry::parse(&path))
        .collect()
}
