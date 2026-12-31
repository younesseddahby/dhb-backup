//! dhb-backup — backup and restore your Arch/KDE setup.
//!
//! save:    collect curated KDE configs + package lists + user services
//!          into one .tar.gz with a manifest.json. Secrets are never included.
//! restore: place configs back (auto-backup of current state first),
//!          print package install commands instead of running them.
//! list:    show what is inside a backup.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------- manifest

#[derive(Serialize, Deserialize, Debug, Default)]
struct Manifest {
    tool: String,
    version: String,
    created: String,
    hostname: String,
    distro: String,
    files: Vec<String>,
    packages: BTreeMap<String, usize>,
    /// Big stuff recorded by name only, never copied: dir -> entries.
    #[serde(default)]
    listed: BTreeMap<String, Vec<String>>,
    /// Files skipped for exceeding the size cap: "path (size)".
    #[serde(default)]
    skipped_large: Vec<String>,
}

// ---------------------------------------------------------------- what we save

/// Curated KDE/desktop config files, relative to $HOME. Only existing ones
/// are saved. Deliberately a list, not "all of ~/.config" — that would drag
/// in browser profiles, tokens and caches.
const CONFIG_FILES: &[&str] = &[
    ".config/kdeglobals",
    ".config/kwinrc",
    ".config/kglobalshortcutsrc",
    ".config/plasma-org.kde.plasma.desktop-appletsrc",
    ".config/plasmarc",
    ".config/plasmashellrc",
    ".config/kcminputrc",
    ".config/kxkbrc",
    ".config/kscreenlockerrc",
    ".config/powerdevilrc",
    ".config/konsolerc",
    ".config/dolphinrc",
    ".config/katerc",
    ".config/kactivitymanagerdrc",
    ".config/kded5rc",
    ".config/kded6rc",
    ".config/gtk-3.0/settings.ini",
    ".config/gtk-4.0/settings.ini",
    ".config/fontconfig/fonts.conf",
    ".config/mimeapps.list",
    ".config/user-dirs.dirs",
    ".gtkrc-2.0",
    ".bashrc",
    ".zshrc",
    ".profile",
];

/// Directories saved recursively (small, config-only).
const CONFIG_DIRS: &[&str] = &[
    ".config/konsole",
    ".config/plasma",
    ".local/share/konsole",
    ".local/share/color-schemes",
    ".config/systemd/user",
];

/// Big directories: recorded in the manifest by name only, never copied.
/// Packing these whole made a 264 MB backup on a real machine.
const LIST_DIRS: &[&str] = &[
    ".local/share/icons",
    ".local/share/fonts",
    ".local/share/plasma",
    ".local/share/themes",
    ".themes",
    ".icons",
    "Pictures/Wallpapers",
];

/// Per-file cap: anything bigger is skipped and reported, never packed.
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;

/// Never saved, even if a future list entry would match. Secrets stay home.
const DENYLIST: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".local/share/keyrings",
    ".config/google-chrome",
    ".config/chromium",
    ".config/BraveSoftware",
    ".config/mozilla",
    ".mozilla",
    ".local/share/TelegramDesktop",
    ".config/keepassxc",
    ".password-store",
    "id_rsa",
    "id_ed25519",
    ".env",
];

/// Machine-specific: saved nowhere, skipped on restore even if present in
/// an archive made by another version.
const MACHINE_SPECIFIC: &[&str] = &[
    ".config/kscreenrc", // monitor layout of the old machine
];

fn is_denied(rel: &str) -> bool {
    DENYLIST.iter().any(|d| {
        rel == *d
            || rel.starts_with(&format!("{d}/"))
            || rel.rsplit('/').next() == Some(*d)
    })
}

fn is_machine_specific(rel: &str) -> bool {
    MACHINE_SPECIFIC.contains(&rel)
}

/// A path from an archive is safe only if it is relative and never escapes.
fn safe_rel_path(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None, // RootDir, Prefix, ParentDir
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

// ---------------------------------------------------------------- helpers

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn run_capture(cmd: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(cmd).args(args).output().ok()?;
    if out.status.success() {
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        None
    }
}

fn hostname() -> String {
    run_capture("hostname", &[])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn distro() -> String {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                .map(|v| v.trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "unknown".into())
}

fn now_stamp() -> String {
    run_capture("date", &["+%Y-%m-%d_%H%M%S"])
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown-date".into())
}

fn human_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Returns (files to pack, files skipped for size).
fn collect_files(base: &Path) -> (Vec<String>, Vec<String>) {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let consider = |rel: String, files: &mut Vec<String>, skipped: &mut Vec<String>| {
        let size = file_size(&base.join(&rel));
        if size > MAX_FILE_BYTES {
            skipped.push(format!("{rel} ({})", human_size(size)));
        } else {
            files.push(rel);
        }
    };
    for rel in CONFIG_FILES {
        if base.join(rel).is_file() && !is_denied(rel) && !is_machine_specific(rel) {
            consider(rel.to_string(), &mut files, &mut skipped);
        }
    }
    for dir in CONFIG_DIRS {
        let root = base.join(dir);
        if root.is_dir() {
            let mut found = Vec::new();
            walk(&root, base, &mut found);
            for rel in found {
                consider(rel, &mut files, &mut skipped);
            }
        }
    }
    // Current wallpaper: include the file itself only if it is small.
    if let Some(rel) = current_wallpaper(base) {
        if !files.contains(&rel) {
            consider(rel, &mut files, &mut skipped);
        }
    }
    files.sort();
    files.dedup();
    skipped.sort();
    (files, skipped)
}

/// Wallpaper path from the plasma applets config, if inside $HOME.
fn current_wallpaper(base: &Path) -> Option<String> {
    let cfg = std::fs::read_to_string(
        base.join(".config/plasma-org.kde.plasma.desktop-appletsrc"),
    )
    .ok()?;
    for line in cfg.lines() {
        if let Some(v) = line.trim().strip_prefix("Image=") {
            let v = v.trim().trim_start_matches("file://");
            let path = Path::new(v);
            if let Ok(rel) = path.strip_prefix(base) {
                let rel = rel.to_string_lossy().replace('\\', "/");
                if !rel.is_empty() && base.join(&rel).is_file() && !is_denied(&rel) {
                    return Some(rel);
                }
            }
        }
    }
    None
}

/// Names inside big dirs (top level only), for the manifest.
fn collect_listed(base: &Path) -> BTreeMap<String, Vec<String>> {
    let mut listed = BTreeMap::new();
    for dir in LIST_DIRS {
        let root = base.join(dir);
        if let Ok(entries) = std::fs::read_dir(&root) {
            let mut names: Vec<String> = entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            if !names.is_empty() {
                names.sort();
                listed.insert(dir.to_string(), names);
            }
        }
    }
    listed
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(base) else { continue };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if is_denied(&rel) || is_machine_specific(&rel) {
            continue;
        }
        if path.is_dir() {
            walk(&path, base, out);
        } else if path.is_file() {
            out.push(rel);
        }
    }
}

/// Package/service/font lists, as name -> contents. Missing tools are
/// skipped silently (flatpak may not exist, pacman may not on non-Arch).
fn collect_lists() -> BTreeMap<String, String> {
    let mut lists = BTreeMap::new();
    let mut add = |name: &str, cmd: &str, args: &[&str]| {
        if let Some(out) = run_capture(cmd, args) {
            if !out.trim().is_empty() {
                lists.insert(name.to_string(), out);
            }
        }
    };
    add("pacman-explicit.txt", "pacman", &["-Qqe"]);
    add("pacman-aur.txt", "pacman", &["-Qqm"]);
    add("flatpak.txt", "flatpak", &["list", "--app", "--columns=application"]);
    add(
        "systemd-user-enabled.txt",
        "systemctl",
        &["--user", "list-unit-files", "--state=enabled", "--no-legend"],
    );
    add("fonts.txt", "fc-list", &[":", "family"]);
    lists
}

// ---------------------------------------------------------------- save

fn save(output: Option<PathBuf>, base: &Path) -> Result<PathBuf, String> {
    let out_path = output.unwrap_or_else(|| {
        PathBuf::from(format!("dhb-backup-{}.tar.gz", now_stamp()))
    });
    let (files, skipped_large) = collect_files(base);
    let lists = collect_lists();
    let listed = collect_listed(base);
    let total_bytes: u64 = files.iter().map(|rel| file_size(&base.join(rel))).sum();

    let manifest = Manifest {
        tool: "dhb-backup".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        created: now_stamp(),
        hostname: hostname(),
        distro: distro(),
        files: files.clone(),
        packages: lists
            .iter()
            .map(|(k, v)| (k.clone(), v.lines().filter(|l| !l.trim().is_empty()).count()))
            .collect(),
        listed,
        skipped_large: skipped_large.clone(),
    };

    let file = File::create(&out_path).map_err(|e| format!("create {}: {e}", out_path.display()))?;
    let gz = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);

    for rel in &files {
        tar.append_path_with_name(base.join(rel), format!("home/{rel}"))
            .map_err(|e| format!("add {rel}: {e}"))?;
    }
    for (name, contents) in &lists {
        append_bytes(&mut tar, &format!("lists/{name}"), contents.as_bytes())?;
    }
    let manifest_json = serde_json::to_string_pretty(&manifest).unwrap();
    append_bytes(&mut tar, "manifest.json", manifest_json.as_bytes())?;

    tar.into_inner()
        .map_err(|e| e.to_string())?
        .finish()
        .map_err(|e| e.to_string())?;

    let archive_size = file_size(&out_path);
    println!(
        "Saved {} config files ({}) to {} ({})",
        files.len(),
        human_size(total_bytes),
        out_path.display(),
        human_size(archive_size)
    );
    for (name, count) in &manifest.packages {
        println!("  {name}: {count}");
    }
    for (dir, names) in &manifest.listed {
        println!("  listed only, not copied: {dir} ({} entries)", names.len());
    }
    for skipped in &skipped_large {
        println!("  skipped, over {}: {skipped}", human_size(MAX_FILE_BYTES));
    }
    Ok(out_path)
}

fn append_bytes<W: Write>(tar: &mut tar::Builder<W>, name: &str, bytes: &[u8]) -> Result<(), String> {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    tar.append_data(&mut header, name, bytes)
        .map_err(|e| format!("add {name}: {e}"))
}

// ---------------------------------------------------------------- read archive

struct Archive {
    manifest: Manifest,
    /// home/<rel> entries: rel path -> bytes
    home_files: Vec<(String, Vec<u8>)>,
    lists: BTreeMap<String, String>,
}

fn read_archive(path: &Path) -> Result<Archive, String> {
    let file = File::open(path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gz);
    let mut manifest = None;
    let mut home_files = Vec::new();
    let mut lists = BTreeMap::new();

    for entry in tar.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| e.to_string())?;
        let raw_path = entry.path().map_err(|e| e.to_string())?.to_path_buf();
        let Some(safe) = safe_rel_path(&raw_path) else {
            eprintln!("skipping unsafe path in archive: {}", raw_path.display());
            continue;
        };
        let name = safe.to_string_lossy().replace('\\', "/");
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if name == "manifest.json" {
            manifest = Some(
                serde_json::from_slice(&bytes).map_err(|e| format!("bad manifest: {e}"))?,
            );
        } else if let Some(rel) = name.strip_prefix("home/") {
            if !is_denied(rel) && !is_machine_specific(rel) {
                home_files.push((rel.to_string(), bytes));
            } else {
                eprintln!("skipping denied/machine-specific entry: {rel}");
            }
        } else if let Some(list) = name.strip_prefix("lists/") {
            lists.insert(list.to_string(), String::from_utf8_lossy(&bytes).to_string());
        }
    }

    Ok(Archive {
        manifest: manifest.ok_or("archive has no manifest.json — not a dhb-backup file?")?,
        home_files,
        lists,
    })
}

// ---------------------------------------------------------------- list

fn list(path: &Path) -> Result<(), String> {
    let a = read_archive(path)?;
    let m = &a.manifest;
    println!("dhb-backup {} — created {}", m.version, m.created);
    println!("from: {} ({})", m.hostname, m.distro);
    println!("\n{} config files:", m.files.len());
    for f in &m.files {
        println!("  {f}");
    }
    if !m.listed.is_empty() {
        println!("\nlisted only (not copied, reinstall/re-download these):");
        for (dir, names) in &m.listed {
            println!("  {dir}: {}", names.join(", "));
        }
    }
    if !m.skipped_large.is_empty() {
        println!("\nskipped, over {}:", human_size(MAX_FILE_BYTES));
        for skipped in &m.skipped_large {
            println!("  {skipped}");
        }
    }
    if !m.packages.is_empty() {
        println!("\npackage lists:");
        for (name, count) in &m.packages {
            println!("  {name}: {count}");
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- restore

fn restore(path: &Path, dry_run: bool, base: &Path) -> Result<(), String> {
    let a = read_archive(path)?;
    println!(
        "Backup from {} ({}, {})",
        a.manifest.hostname, a.manifest.distro, a.manifest.created
    );

    if dry_run {
        println!("\n[dry-run] would write {} files under {}:", a.home_files.len(), base.display());
        for (rel, _) in &a.home_files {
            let state = if base.join(rel).exists() { "overwrite" } else { "create" };
            println!("  {state}: {rel}");
        }
        print_install_commands(&a, true);
        println!("\n[dry-run] nothing was changed.");
        return Ok(());
    }

    // Safety first: snapshot current configs before touching anything.
    let snapshot = base.join(format!("dhb-backup-before-restore-{}.tar.gz", now_stamp()));
    match save(Some(snapshot.clone()), base) {
        Ok(_) => println!("Current configs backed up to {}", snapshot.display()),
        Err(e) => eprintln!("warning: could not back up current configs: {e}"),
    }

    let mut written = 0;
    for (rel, bytes) in &a.home_files {
        let Some(safe) = safe_rel_path(Path::new(rel)) else { continue };
        let dest = base.join(safe);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        std::fs::write(&dest, bytes).map_err(|e| format!("write {}: {e}", dest.display()))?;
        written += 1;
    }
    println!("Restored {written} config files. Log out and back in for KDE to pick them up.");
    print_install_commands(&a, false);
    Ok(())
}

fn print_install_commands(a: &Archive, dry_run: bool) {
    let prefix = if dry_run { "[dry-run] " } else { "" };
    let join = |name: &str| -> Option<String> {
        a.lists.get(name).map(|s| {
            s.lines()
                .map(|l| l.split_whitespace().next().unwrap_or(""))
                .filter(|l| !l.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
    };
    if let Some(pkgs) = join("pacman-explicit.txt") {
        println!("\n{prefix}install official packages with:\n  sudo pacman -S --needed {pkgs}");
    }
    if let Some(pkgs) = join("pacman-aur.txt") {
        println!("\n{prefix}install AUR packages with:\n  yay -S --needed {pkgs}");
    }
    if let Some(pkgs) = join("flatpak.txt") {
        println!("\n{prefix}install flatpaks with:\n  flatpak install {pkgs}");
    }
    if a.lists.contains_key("systemd-user-enabled.txt") {
        println!("\n{prefix}enabled user services are listed in the backup (lists/systemd-user-enabled.txt); re-enable with: systemctl --user enable <name>");
    }
}

// ---------------------------------------------------------------- main

fn usage() {
    eprintln!(
        "dhb-backup {version} — backup/restore your Arch/KDE setup\n\n\
         USAGE:\n  dhb-backup save [output.tar.gz]\n  \
         dhb-backup restore <file.tar.gz> [--dry-run]\n  \
         dhb-backup list <file.tar.gz>",
        version = env!("CARGO_PKG_VERSION")
    );
}

fn main() {
    // Rust ignores SIGPIPE, so println! panics when piped into `head`.
    // Restore the default disposition: die quietly like other CLI tools.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(|s| s.as_str()) {
        Some("save") => save(args.get(1).map(PathBuf::from), &home()).map(|_| ()),
        Some("list") => match args.get(1) {
            Some(p) => list(Path::new(p)),
            None => Err("list needs a backup file".into()),
        },
        Some("restore") => match args.get(1) {
            Some(p) => restore(Path::new(p), args.iter().any(|a| a == "--dry-run"), &home()),
            None => Err("restore needs a backup file".into()),
        },
        _ => {
            usage();
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denylist_blocks_secrets() {
        assert!(is_denied(".ssh/id_ed25519"));
        assert!(is_denied(".config/BraveSoftware/Default/Cookies"));
        assert!(is_denied(".local/share/keyrings/login.keyring"));
        assert!(is_denied(".config/something/.env"));
        assert!(!is_denied(".config/kwinrc"));
        assert!(!is_denied(".config/plasma-org.kde.plasma.desktop-appletsrc"));
    }

    #[test]
    fn safe_paths_reject_escape() {
        assert!(safe_rel_path(Path::new("../etc/passwd")).is_none());
        assert!(safe_rel_path(Path::new("/etc/passwd")).is_none());
        assert!(safe_rel_path(Path::new("home/../../etc/passwd")).is_none());
        assert_eq!(
            safe_rel_path(Path::new("./.config/kwinrc")),
            Some(PathBuf::from(".config/kwinrc"))
        );
    }

    #[test]
    fn manifest_roundtrip() {
        let m = Manifest {
            tool: "dhb-backup".into(),
            version: "0.1.0".into(),
            created: "2026-12-31_120000".into(),
            hostname: "x395".into(),
            distro: "Arch Linux".into(),
            files: vec![".config/kwinrc".into()],
            packages: [("pacman-explicit.txt".into(), 42)].into_iter().collect(),
            listed: BTreeMap::new(),
            skipped_large: Vec::new(),
        };
        let json = serde_json::to_string(&m).unwrap();
        let back: Manifest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.files, m.files);
        assert_eq!(back.packages["pacman-explicit.txt"], 42);
    }

    #[test]
    fn save_restore_roundtrip() {
        let root = std::env::temp_dir().join(format!("dhb-backup-test-{}", std::process::id()));
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(src.join(".config")).unwrap();
        std::fs::create_dir_all(src.join(".ssh")).unwrap();
        std::fs::write(src.join(".config/kwinrc"), "[Windows]\nFocus=1\n").unwrap();
        std::fs::write(src.join(".config/kdeglobals"), "[General]\nName=test\n").unwrap();
        std::fs::write(src.join(".ssh/id_ed25519"), "SECRET").unwrap();

        let archive = root.join("backup.tar.gz");
        save(Some(archive.clone()), &src).unwrap();

        let read = read_archive(&archive).unwrap();
        assert!(read.home_files.iter().all(|(rel, _)| !rel.contains(".ssh")));
        assert_eq!(read.manifest.files.len(), 2);

        std::fs::create_dir_all(&dst).unwrap();
        restore(&archive, false, &dst).unwrap();
        assert_eq!(
            std::fs::read_to_string(dst.join(".config/kwinrc")).unwrap(),
            "[Windows]\nFocus=1\n"
        );
        // auto-backup snapshot was created in dst
        let snapshots: Vec<_> = std::fs::read_dir(&dst)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("dhb-backup-before-restore-"))
            .collect();
        assert_eq!(snapshots.len(), 1);

        std::fs::remove_dir_all(&root).ok();
    }
    #[test]
    fn large_files_listed_not_packed() {
        let root = std::env::temp_dir().join(format!("dhb-backup-big-{}", std::process::id()));
        let src = root.join("src");
        std::fs::create_dir_all(src.join(".config/konsole")).unwrap();
        std::fs::create_dir_all(src.join(".local/share/fonts")).unwrap();
        std::fs::write(src.join(".config/kwinrc"), "[Windows]\n").unwrap();
        // 6 MB file inside a config dir: over the cap, must be skipped.
        std::fs::write(
            src.join(".config/konsole/huge.profile"),
            vec![b'x'; 6 * 1024 * 1024],
        )
        .unwrap();
        // Big font: dir is listed by name, file never packed.
        std::fs::write(
            src.join(".local/share/fonts/BigFont.ttf"),
            vec![b'y'; 8 * 1024 * 1024],
        )
        .unwrap();

        let archive = root.join("backup.tar.gz");
        save(Some(archive.clone()), &src).unwrap();
        assert!(file_size(&archive) < 1024 * 1024, "archive must stay small");

        let read = read_archive(&archive).unwrap();
        assert!(read.home_files.iter().all(|(rel, _)| !rel.contains("huge")));
        assert!(read.home_files.iter().all(|(rel, _)| !rel.contains("BigFont")));
        assert_eq!(read.manifest.skipped_large.len(), 1);
        assert!(read.manifest.skipped_large[0].contains("huge.profile"));
        assert_eq!(
            read.manifest.listed[".local/share/fonts"],
            vec!["BigFont.ttf".to_string()]
        );
        std::fs::remove_dir_all(&root).ok();
    }
}
