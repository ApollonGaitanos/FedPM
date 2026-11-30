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

    /// Σταθερό κλειδί που χρησιμοποιεί και το UI (ui/app.slint).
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
            Source::Manual => "Χειροκίνητη",
        }
    }
}

#[derive(Clone, Debug)]
pub struct App {
    pub source: Source,
    /// Μοναδικό αναγνωριστικό μέσα στην πηγή (όνομα πακέτου, flatpak ref, path…).
    pub id: String,
    pub name: String,
    pub version: String,
    pub size: Option<u64>,
    pub location: String,
    pub summary: String,
    /// Έχει .desktop αρχείο (γραφική εφαρμογή).
    pub gui: bool,
    /// Βοηθητικό πεδίο του backend (π.χ. runtime του flatpak, εκτελέσιμο χειροκίνητης).
    pub meta: String,
}

#[derive(Clone, Debug)]
pub struct Orphan {
    pub source: Source,
    pub name: String,
    pub version: String,
    pub size: Option<u64>,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct Details {
    /// Πακέτα/runtimes που χρησιμοποιεί η εφαρμογή.
    pub uses: Vec<String>,
    /// Ποιοι τη χρειάζονται (ή μοιράζονται τους ίδιους πόρους).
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
