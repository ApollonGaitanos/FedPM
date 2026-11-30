# FedPM

**One place to see and manage every application on your Fedora system** — no matter how it was installed.

FedPM is a desktop package manager written in Rust with a Material-style UI ([Slint](https://slint.dev)). Instead of juggling `dnf`, `flatpak`, `snap`, a folder full of AppImages and random tarballs in `~/.local/opt`, you get a single list of everything, what each app depends on, and what is left over.

> **Status:** early. It inventories your system, shows dependencies and orphans, and removes orphans with undo. Removing apps, cleanup and installing are next.

## Features

### Unified app inventory
| Source | How it's detected |
|---|---|
| **RPM** (dnf5) | User-installed packages (`dnf repoquery --userinstalled`); packages that ship a `.desktop` file are flagged as GUI apps |
| **Flatpak** | `flatpak list --app` (system and user installations) |
| **Snap** | `snap list` (shown as unavailable when snapd isn't installed) |
| **AppImage** | ELF files with the AppImage magic bytes in `~/AppImages`, `~/Applications`, `~/.local/bin`, `~/Downloads`, … plus anything a user `.desktop` file points to |
| **Manual / tarball** | Folders in `/opt`, `~/.local/opt`, `~/.tarball-installations`, binaries in `~/.local/bin`, Python venvs, and apps launched from user `.desktop` files. Wrapper scripts are followed to the real program, and anything owned by an RPM is excluded |

Filter by source, search by name, and hide non-GUI RPM packages with one click.

### Dependencies — who uses what
- **RPM:** the packages an app requires, and the packages that require it.
- **Flatpak:** the runtime an app uses and which other apps share it.
- **Manual installs:** the *system* RPM packages a tarball app actually relies on, found by inspecting the shared libraries its executables load. FedPM also warns about missing libraries. These dependencies are invisible to dnf, so this tells you what not to remove.
- **AppImage / Snap:** shown as self-contained, with notes on what they still need (FUSE, base snaps, interfaces).

### Orphans, with a second opinion
dnf only knows about RPM dependencies, so "unneeded" doesn't always mean unused. FedPM checks every orphan again before calling it safe:

- **Last used.** File access times show when a package's programs or libraries were really read ("Last used today", "No use seen since 28 Nov"). Bulk readers that touch everything at once, like `ldconfig` after an update or Steam probing its 32-bit libraries, are detected and ignored. On this author's machine this caught `gvfs-client` and the PipeWire aptX codec, both loaded every day while dnf calls them unneeded.
- **Manual apps.** Libraries that tarball apps link against are read straight from their ELF headers (no `ldd`, so nothing gets loaded and access times stay honest). For example, `tbb` is flagged because Blender needs it.
- **Commands and 32-bit libraries.** Packages that ship commands you may run yourself, and 32-bit libraries that games load without declaring, are marked for review.

What it lists:
- RPM dependencies nothing needs anymore (`dnf repoquery --unneeded`).
- Flatpak runtimes and extensions no app uses. FedPM follows the `[Extension …]` metadata of every runtime in use, so GL drivers and codecs needed by the KDE or GNOME runtimes are **not** reported as unused.
- Disabled old snap revisions.
- Broken menu shortcuts (`.desktop` files pointing to programs that no longer exist).
- Empty leftover folders in `/opt` and friends.

### Safe removal with undo
Select orphans (or let *Select safe items* pick the ones without warnings) and FedPM shows exactly what will go, including anything dnf would take along, before touching anything. Every removal is recorded in **History** with an **Undo** button:

| Removed | Undo |
|---|---|
| RPM packages (`pkexec dnf remove`) | `dnf history undo` of that exact transaction |
| Flatpak runtimes | reinstalled from the same remote |
| Your files (e.g. broken launchers) | moved to the desktop trash, restored from it |
| Empty root-owned folders | recreated |

Privileged steps go through `pkexec`, so FedPM itself never runs as root.

## Roadmap
- [x] Remove orphans with a preview and undo
- [ ] Remove apps (all sources), with the same preview and undo
- [ ] One-click cleanup: orphans, dnf cache, unused Flatpak runtimes, old kernels, leftover config in `~/.config`
- [ ] Search & install from Fedora repos and Flathub in one search box
- [ ] Update view across all sources
- [ ] Steam / Lutris / Heroic games as their own source

## Building

Requirements: Fedora (tested on Fedora 45 KDE), Rust (latest stable via [rustup](https://rustup.rs)) and a few development headers:

```sh
sudo dnf install fontconfig-devel freetype-devel libxkbcommon-devel
git clone https://github.com/ApollonGaitanos/FedPM.git
cd FedPM
cargo run --release
```

### Command-line dump
To inspect what FedPM detects without opening the UI:

```sh
cargo run -- --dump            # full inventory + orphans
cargo run -- --dump blender    # …plus dependency details for matching apps
```

## Project layout
```
ui/app.slint            Material UI (Slint)
src/main.rs             UI wiring, filtering, background scanning
src/model.rs            App / Orphan / Target types
src/actions.rs          removal, undo, history, desktop trash
src/usage.rs            "last used" from access times, bulk-read filtering
src/elf.rs              reads DT_NEEDED from ELF headers, resolves via ld.so.cache
src/util.rs             command helpers, .desktop parsing, ELF/AppImage detection
src/backends/
  mod.rs                Backend trait + parallel scan of all sources
  rpm.rs flatpak.rs snap.rs appimage.rs manual.rs
```

Every source implements the same `Backend` trait (`apps`, `orphans`, `details`), so adding a new source takes a single file.

## License
FedPM's own source code is released into the **public domain** under [The Unlicense](LICENSE). Take it, fork it, sell it, no strings attached.

### Third-party: Slint
The UI toolkit, [Slint](https://slint.dev), is **not** public domain. FedPM uses it under the Slint Royalty-free License, which requires visible attribution in the app; the *About* page provides this through the `AboutSlint` widget. If you distribute a build or a fork, keep that attribution or pick another Slint license (GPLv3 or commercial).
