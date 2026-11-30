use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Τρέχει εντολή και επιστρέφει stdout. Αποτυγχάνει αν το exit code ≠ 0.
pub fn run(cmd: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("δεν εκτελέστηκε το `{cmd}`"))?;
    if !out.status.success() {
        bail!(
            "`{cmd} {}` απέτυχε: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Όπως το `run`, αλλά κρατά το stdout ακόμα κι αν το exit code ≠ 0
/// (π.χ. `rpm -qf` όταν κάποια paths δεν ανήκουν σε πακέτο).
pub fn run_lenient(cmd: &str, args: &[String]) -> Result<String> {
    let out = Command::new(cmd)
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("δεν εκτελέστηκε το `{cmd}`"))?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn which(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        let p = PathBuf::from(bin);
        return p.exists().then_some(p);
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(bin))
            .find(|p| p.is_file())
    })
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| "/".into())
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1000.0;
        u += 1;
    }
    if u == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[u])
    }
}

/// Μετατρέπει "91.6 MB" / "650.2 kB" / "1.1 GB" σε bytes.
pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().replace('\u{a0}', " ");
    let (num, unit) = s.split_once(' ')?;
    let n: f64 = num.replace(',', ".").parse().ok()?;
    let mult = match unit.trim().to_ascii_lowercase().as_str() {
        "b" | "bytes" => 1.0,
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        _ => return None,
    };
    Some((n * mult) as u64)
}

pub fn dir_size(path: &Path) -> u64 {
    if path.is_file() {
        return path.metadata().map(|m| m.len()).unwrap_or(0);
    }
    walkdir::WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

pub fn is_elf(path: &Path) -> bool {
    read_head(path).map(|h| h.starts_with(b"\x7fELF")).unwrap_or(false)
}

/// AppImage: ELF με magic "AI\x01" ή "AI\x02" στο offset 8.
pub fn is_appimage(path: &Path) -> bool {
    read_head(path)
        .map(|h| h.starts_with(b"\x7fELF") && &h[8..10] == b"AI" && matches!(h[10], 1 | 2))
        .unwrap_or(false)
}

fn read_head(path: &Path) -> Option<[u8; 16]> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 16];
    f.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// Επιστρέφει για κάθε path το RPM πακέτο που το περιέχει (None αν δεν ανήκει σε κανένα).
pub fn rpm_owners(paths: &[PathBuf]) -> Vec<Option<String>> {
    if paths.is_empty() {
        return vec![];
    }
    let mut args: Vec<String> = vec!["-qf".into(), "--qf".into(), "%{NAME}\n".into()];
    args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
    let out = run_lenient("rpm", &args).unwrap_or_default();
    // Το rpm γράφει μία γραμμή ανά path· για όσα δεν ανήκουν γράφει
    // "file … is not owned by any package" (επίσης στο stdout).
    let lines: Vec<&str> = out.lines().collect();
    if lines.len() != paths.len() {
        // Ασφαλής fallback: ένα-ένα.
        return paths.iter().map(|p| rpm_owner(p)).collect();
    }
    lines
        .into_iter()
        .map(|l| {
            let l = l.trim();
            (!l.is_empty() && !l.contains(' ')).then(|| l.to_string())
        })
        .collect()
}

pub fn rpm_owner(path: &Path) -> Option<String> {
    let out = Command::new("rpm")
        .args(["-qf", "--qf", "%{NAME}\n"])
        .arg(path)
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).lines().next().unwrap_or("").to_string())
        .filter(|s| !s.is_empty())
}

/// Ελάχιστο parsing αρχείου .desktop (μόνο η ενότητα [Desktop Entry]).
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
        let mut in_main = false;
        let mut e = DesktopEntry { path: path.to_path_buf(), ..Default::default() };
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_main = line == "[Desktop Entry]";
                continue;
            }
            if !in_main {
                continue;
            }
            if let Some(v) = line.strip_prefix("Name=") {
                e.name = v.to_string();
            } else if let Some(v) = line.strip_prefix("Exec=") {
                e.exec = v.to_string();
            } else if line == "NoDisplay=true" || line == "Hidden=true" {
                e.hidden = true;
            }
        }
        (!e.exec.is_empty()).then_some(e)
    }

    /// Το πρόγραμμα που εκτελείται (χωρίς `env VAR=…`, field codes, ορίσματα).
    pub fn program(&self) -> Option<String> {
        let mut tokens = split_exec(&self.exec).into_iter();
        let mut tok = tokens.next()?;
        if tok == "env" || tok.ends_with("/env") {
            tok = tokens.find(|t| !t.contains('=') && !t.starts_with('-'))?;
        }
        Some(tok)
    }

    /// Exec που περνάει από άλλο launcher (steam, flatpak, snap…) — όχι δική μας ευθύνη.
    pub fn is_launcher_shortcut(&self) -> bool {
        matches!(
            self.program().as_deref().map(|p| p.rsplit('/').next().unwrap_or(p)),
            Some("steam" | "flatpak" | "snap" | "xdg-open" | "lutris" | "heroic" | "gtk-launch")
        )
    }
}

fn split_exec(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            ' ' | '\t' if !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out.retain(|t| !(t.len() == 2 && t.starts_with('%')));
    out
}

/// Όλα τα .desktop του χρήστη (~/.local/share/applications).
pub fn user_desktop_entries() -> Vec<DesktopEntry> {
    let dir = home().join(".local/share/applications");
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    rd.filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "desktop"))
        .filter_map(|p| DesktopEntry::parse(&p))
        .collect()
}
