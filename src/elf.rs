//! Reads which shared libraries an executable needs, straight from its ELF headers.
//!
//! Unlike `ldd`, this never loads the libraries, so inspecting an app doesn't
//! change their access times (which FedPM relies on to tell when a package was
//! last used). Only direct dependencies are reported; the libraries those need
//! belong to RPM packages whose own dependencies dnf already tracks.

use goblin::elf::Elf;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub struct ElfInfo {
    pub is_64_bit: bool,
    /// Sonames from DT_NEEDED, e.g. "libX11.so.6".
    pub needed: Vec<String>,
}

/// Opens without updating the access time when we own the file (O_NOATIME is
/// refused for other users' files, then a normal open is used).
fn open_quietly(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOATIME)
        .open(path)
        .or_else(|_| File::open(path))
        .ok()
}

pub fn inspect(path: &Path) -> Option<ElfInfo> {
    let file = open_quietly(path)?;
    // SAFETY: the mapping is read-only and only lives for this function. If the
    // file changes underneath us, goblin sees garbage and returns an error.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    let elf = Elf::parse(&map).ok()?;
    Some(ElfInfo {
        is_64_bit: elf.is_64,
        needed: elf.libraries.iter().map(|s| s.to_string()).collect(),
    })
}

/// Where the dynamic linker would find a library, according to /etc/ld.so.cache.
pub fn system_library(soname: &str, is_64_bit: bool) -> Option<&'static PathBuf> {
    static CACHE: OnceLock<HashMap<(String, bool), PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(read_linker_cache)
        .get(&(soname.to_string(), is_64_bit))
}

/// Parses `ldconfig -p` lines like
/// `libX11.so.6 (libc6,x86-64) => /lib64/libX11.so.6`.
fn read_linker_cache() -> HashMap<(String, bool), PathBuf> {
    let output = crate::util::run_lenient("ldconfig", &["-p".to_string()]);
    let mut cache = HashMap::new();
    for line in output.lines().skip(1) {
        let Some((left, path)) = line.trim().split_once(" => ") else {
            continue;
        };
        let Some((soname, flags)) = left.split_once(" (") else {
            continue;
        };
        let is_64_bit = flags.contains("64");
        cache
            .entry((soname.to_string(), is_64_bit))
            .or_insert_with(|| PathBuf::from(path));
    }
    cache
}
