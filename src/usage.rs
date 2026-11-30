//! Estimates when an installed package was last used, from file access times.
//!
//! Linux records when each file was last read (atime). With the default
//! `relatime` mount option it is refreshed at most once a day, which is plenty
//! to tell "used last week" from "untouched for months".
//!
//! The catch is bulk readers: `ldconfig` after an update, Steam probing every
//! 32-bit library, GStreamer rebuilding its plugin registry. They read a large
//! share of a folder within the same minute without anything really using
//! those files. Such minutes are detected per folder and ignored.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, PartialEq)]
pub enum LastUse {
    /// Something genuinely read the package's programs or libraries at this time.
    Used(i64),
    /// No real use seen. Activity before `since` can no longer be told apart.
    NoUseSince(i64),
    /// Access times aren't recorded on this system (mounted with `noatime`).
    Unknown,
}

impl LastUse {
    pub fn describe(&self) -> Option<String> {
        match *self {
            LastUse::Used(t) => Some(format!("Last used {}", ago(t))),
            LastUse::NoUseSince(t) => Some(format!("No use seen since {}", date(t))),
            LastUse::Unknown => None,
        }
    }

    pub fn days_since_use(&self) -> Option<i64> {
        match *self {
            LastUse::Used(t) => Some((now() - t) / 86_400),
            _ => None,
        }
    }
}

/// A folder minute is "bulk" when at least this share of its files was read in it.
const BULK_SHARE: f64 = 0.3;
const BULK_MIN_FILES: usize = 8;

pub struct UsageProbe {
    tracking: bool,
    bulk_minutes: HashMap<PathBuf, HashSet<i64>>,
}

impl UsageProbe {
    pub fn new() -> Self {
        UsageProbe {
            tracking: !mounted_noatime("/usr"),
            bulk_minutes: HashMap::new(),
        }
    }

    /// Last real use of a package, given its files and its install time.
    pub fn last_use(&mut self, files: &[PathBuf], installed_at: i64) -> LastUse {
        // Packages without programs or libraries (wallpapers, macros, …) can't be judged.
        if !self.tracking || !files.iter().any(|f| counts_as_use(f)) {
            return LastUse::Unknown;
        }
        let mut used: Option<i64> = None;
        let mut quiet_since = installed_at;
        for file in files.iter().filter(|f| counts_as_use(f)) {
            let Ok(meta) = std::fs::symlink_metadata(file) else {
                continue;
            };
            let atime = meta.atime();
            // Installing writes the file; reads must come a little later to count.
            if !meta.is_file() || atime <= installed_at + 120 {
                continue;
            }
            let folder = file.parent().unwrap_or(Path::new("/"));
            if self.bulk_minutes_of(folder).contains(&(atime / 60)) {
                quiet_since = quiet_since.max(atime);
            } else {
                used = used.max(Some(atime));
            }
        }
        match used {
            Some(t) => LastUse::Used(t),
            None => LastUse::NoUseSince(quiet_since),
        }
    }

    fn bulk_minutes_of(&mut self, folder: &Path) -> &HashSet<i64> {
        self.bulk_minutes
            .entry(folder.to_path_buf())
            .or_insert_with(|| find_bulk_minutes(folder))
    }
}

/// Only reading programs and libraries means "using" a package; docs and data don't.
fn counts_as_use(path: &Path) -> bool {
    let in_program_dir = ["/usr/bin/", "/usr/sbin/", "/usr/libexec/"]
        .iter()
        .any(|dir| path.starts_with(dir));
    let is_library = path
        .file_name()
        .is_some_and(|name| name.to_string_lossy().contains(".so"));
    in_program_dir || is_library
}

fn find_bulk_minutes(folder: &Path) -> HashSet<i64> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return HashSet::new();
    };
    let atimes: Vec<i64> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.atime())
        .collect();

    let mut per_minute: HashMap<i64, usize> = HashMap::new();
    for atime in &atimes {
        *per_minute.entry(atime / 60).or_default() += 1;
    }
    let threshold = ((atimes.len() as f64 * BULK_SHARE) as usize).max(BULK_MIN_FILES);
    per_minute
        .into_iter()
        .filter(|&(_, count)| count >= threshold)
        .map(|(minute, _)| minute)
        .collect()
}

/// Whether the filesystem holding `path` is mounted with `noatime`.
fn mounted_noatime(path: &str) -> bool {
    let mounts = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mount_point = fields.nth(1)?;
            let options = fields.nth(1)?;
            let covers = path == mount_point
                || mount_point == "/"
                || path.starts_with(&format!("{mount_point}/"));
            covers.then_some((mount_point.len(), options.contains("noatime")))
        })
        .max_by_key(|&(depth, _)| depth)
        .is_some_and(|(_, noatime)| noatime)
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn ago(timestamp: i64) -> String {
    match (now() - timestamp) / 86_400 {
        0 => "today".into(),
        1 => "yesterday".into(),
        days if days < 60 => format!("{days} days ago"),
        _ => format!("on {}", date(timestamp)),
    }
}

/// "28 Nov 2026" (UTC), using the civil-from-days algorithm by Howard Hinnant.
fn date(timestamp: i64) -> String {
    let days = timestamp.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!("{day} {} {year}", MONTHS[(month - 1) as usize])
}

/// "30 Nov 2026, 17:42" in local time.
pub fn format_timestamp(timestamp: i64) -> String {
    // SAFETY: localtime_r only writes into the struct we pass it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let time = timestamp as libc::time_t;
    if unsafe { libc::localtime_r(&time, &mut tm) }.is_null() {
        return date(timestamp);
    }
    let local = timestamp + tm.tm_gmtoff;
    format!("{}, {:02}:{:02}", date(local), tm.tm_hour, tm.tm_min)
}

/// "2026-11-30T17:42:05" in local time, as the trash spec wants.
pub fn format_iso8601(timestamp: i64) -> String {
    // SAFETY: localtime_r only writes into the struct we pass it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let time = timestamp as libc::time_t;
    unsafe { libc::localtime_r(&time, &mut tm) };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}
