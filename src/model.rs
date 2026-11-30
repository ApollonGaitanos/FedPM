//! Data types shared by the backends and the UI.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    Rpm,
    Flatpak,
    Snap,
    AppImage,
    Manual,
}

impl Source {
    pub const ALL: [Source; 5] = [
        Source::Rpm,
        Source::Flatpak,
        Source::Snap,
        Source::AppImage,
        Source::Manual,
    ];

    /// Stable identifier, also used by the UI to pick badge colors.
    pub fn key(self) -> &'static str {
        match self {
            Source::Rpm => "rpm",
            Source::Flatpak => "flatpak",
            Source::Snap => "snap",
            Source::AppImage => "appimage",
            Source::Manual => "manual",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Source::Rpm => "RPM",
            Source::Flatpak => "Flatpak",
            Source::Snap => "Snap",
            Source::AppImage => "AppImage",
            Source::Manual => "Manual",
        }
    }
}

/// An installed application, whatever its origin.
#[derive(Clone, Debug)]
pub struct App {
    pub source: Source,
    /// Unique within its source: package name, Flatpak ref, file or folder path.
    pub id: String,
    pub name: String,
    pub version: String,
    pub size: Option<u64>,
    pub location: String,
    pub summary: String,
    /// Has a desktop launcher, i.e. it is a graphical application.
    pub gui: bool,
    /// Backend-specific extra data: a Flatpak's runtime, a manual app's executable, …
    pub meta: String,
}

/// Something installed that nothing appears to need anymore.
#[derive(Clone, Debug)]
pub struct Orphan {
    pub source: Source,
    /// Backend identifier (for RPM: the package name, used for cross-checks).
    pub id: String,
    pub name: String,
    pub version: String,
    pub size: Option<u64>,
    pub reason: String,
    /// Why removing it might still hurt. `None` means it looks safe to remove.
    pub risk: Option<String>,
    /// e.g. "Last used 3 days ago" or "No use seen since 28 Nov 2026".
    pub last_used: Option<String>,
    /// How to remove it; `None` when FedPM can't remove it.
    pub target: Option<Target>,
}

/// Something FedPM knows how to remove (and, where possible, bring back).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Target {
    /// An RPM package as `name.arch`.
    Rpm {
        package: String,
    },
    Flatpak {
        reference: String,
        installation: String,
        origin: String,
    },
    Snap {
        name: String,
        revision: String,
    },
    /// A launcher file or an empty leftover folder.
    File {
        path: PathBuf,
    },
}

impl Target {
    pub fn describe(&self) -> String {
        match self {
            Target::Rpm { package } => format!("RPM package {package}"),
            Target::Flatpak { reference, .. } => format!("Flatpak {reference}"),
            Target::Snap { name, revision } => format!("Snap {name} (revision {revision})"),
            Target::File { path } if path.is_dir() => format!("Empty folder {}", path.display()),
            Target::File { path } => format!("File {}", path.display()),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Details {
    /// Packages or runtimes this app relies on.
    pub uses: Vec<String>,
    /// Who relies on this app, or shares its runtime.
    pub used_by: Vec<String>,
    pub notes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Status {
    pub source: Source,
    pub ok: bool,
    pub message: String,
}

#[derive(Clone, Debug, Default)]
pub struct Inventory {
    pub apps: Vec<App>,
    pub orphans: Vec<Orphan>,
    pub statuses: Vec<Status>,
}
