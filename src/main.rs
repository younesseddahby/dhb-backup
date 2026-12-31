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
    hostname_from(
        std::env::var("HOSTNAME").ok(),
        std::fs::read_to_string("/etc/hostname").ok(),
        run_capture("hostname", &[]),
        std::fs::read_to_string("/proc/sys/kernel/hostname").ok(),
    )
}

/// First non-empty candidate wins. /etc/hostname is the reliable source on
/// Arch; the `hostname` command may be absent (inetutils not installed),
/// which is how manifests ended up saying "unknown".
fn hostname_from(
    env: Option<String>,
    etc_hostname: Option<String>,
    cmd: Option<String>,
    proc_hostname: Option<String>,
) -> String {
    for cand in [etc_hostname, proc_hostname, env, cmd] {
        if let Some(v) = cand {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return v;
            }
        }
    }
    "unknown".into()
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


// ---------------------------------------------------------------- categories

/// Restore categories for --only. Every saved file belongs to exactly one.
const CATEGORIES: &[&str] = &["kde", "shortcuts", "packages", "fonts", "shell", "wallpaper"];

fn category_of(rel: &str) -> &'static str {
    match rel {
        ".config/kglobalshortcutsrc" | ".config/kcminputrc" | ".config/kxkbrc" => "shortcuts",
        ".bashrc" | ".zshrc" | ".profile" => "shell",
        ".config/fontconfig/fonts.conf" => "fonts",
        _ if rel.starts_with("Pictures/")
            || [".jpg", ".jpeg", ".png", ".webp"]
                .iter()
                .any(|e| rel.to_lowercase().ends_with(e)) =>
        {
            "wallpaper"
        }
        _ => "kde",
    }
}

fn parse_only(args: &[String]) -> Result<Option<Vec<String>>, String> {
    let mut only = None;
    let mut i = 0;
    while i < args.len() {
        let value = if args[i] == "--only" {
            i += 1;
            args.get(i).cloned()
        } else if let Some(v) = args[i].strip_prefix("--only=") {
            Some(v.to_string())
        } else {
            None
        };
        if let Some(v) = value {
            let cats: Vec<String> = v
                .split(',')
                .map(|c| c.trim().to_lowercase())
                .filter(|c| !c.is_empty())
                .collect();
            for c in &cats {
                if !CATEGORIES.contains(&c.as_str()) {
                    return Err(format!(
                        "unknown category '{c}' (valid: {})",
                        CATEGORIES.join(", ")
                    ));
                }
            }
            if cats.is_empty() {
                return Err("--only needs at least one category".into());
            }
            only = Some(cats);
        }
        i += 1;
    }
    Ok(only)
}

fn selected(only: &Option<Vec<String>>, category: &str) -> bool {
    only.as_ref().map_or(true, |cats| cats.iter().any(|c| c == category))
}

// ---------------------------------------------------------------- diff

#[derive(Default, Debug, PartialEq)]
struct Diff {
    changed: Vec<String>,
    missing: Vec<String>,
    identical: usize,
}

fn diff_archive(a: &Archive, base: &Path) -> Diff {
    let mut d = Diff::default();
    for (rel, bytes) in &a.home_files {
        match std::fs::read(base.join(rel)) {
            Ok(current) if current == *bytes => d.identical += 1,
            Ok(_) => d.changed.push(rel.clone()),
            Err(_) => d.missing.push(rel.clone()),
        }
    }
    d
}

fn diff(path: &Path, base: &Path) -> Result<(), String> {
    let a = read_archive(path)?;
    println!(
        "Backup from {} ({}, {}) vs {}",
        a.manifest.hostname,
        a.manifest.distro,
        a.manifest.created,
        base.display()
    );
    let d = diff_archive(&a, base);
    println!(
        "\n{} changed, {} missing, {} identical (of {} files)",
        d.changed.len(),
        d.missing.len(),
        d.identical,
        a.home_files.len()
    );
    for rel in &d.changed {
        println!("  changed: {rel}");
    }
    for rel in &d.missing {
        println!("  missing: {rel}");
    }
    if d.changed.is_empty() && d.missing.is_empty() {
        println!("  everything already matches this backup.");
    }
    Ok(())
}

// ---------------------------------------------------------------- restore

fn restore(path: &Path, dry_run: bool, only: &Option<Vec<String>>, base: &Path) -> Result<(), String> {
    let a = read_archive(path)?;
    println!(
        "Backup from {} ({}, {})",
        a.manifest.hostname, a.manifest.distro, a.manifest.created
    );

    let files: Vec<&(String, Vec<u8>)> = a
        .home_files
        .iter()
        .filter(|(rel, _)| selected(only, category_of(rel)))
        .collect();
    if let Some(cats) = only {
        println!("Restoring only: {}", cats.join(", "));
    }

    if dry_run {
        println!("\n[dry-run] would write {} files under {}:", files.len(), base.display());
        for (rel, _) in &files {
            let state = if base.join(rel).exists() { "overwrite" } else { "create" };
            println!("  {state}: {rel}");
        }
        print_install_commands(&a, true, only);
        print_next_steps(&a, true, only);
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
    for (rel, bytes) in &files {
        let Some(safe) = safe_rel_path(Path::new(rel)) else { continue };
        let dest = base.join(safe);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        std::fs::write(&dest, bytes).map_err(|e| format!("write {}: {e}", dest.display()))?;
        written += 1;
    }
    println!("Restored {written} config files.");
    print_install_commands(&a, false, only);
    print_next_steps(&a, false, only);
    Ok(())
}

fn print_install_commands(a: &Archive, dry_run: bool, only: &Option<Vec<String>>) {
    if !selected(only, "packages") {
        return;
    }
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


fn print_next_steps(a: &Archive, dry_run: bool, only: &Option<Vec<String>>) {
    let prefix = if dry_run { "[dry-run] " } else { "" };
    println!("\n{prefix}next steps:");
    let mut n = 1;
    if selected(only, "packages")
        && (a.lists.contains_key("pacman-explicit.txt") || a.lists.contains_key("pacman-aur.txt"))
    {
        println!("  {n}. Run the package install commands above (official first, then AUR).");
        n += 1;
    }
    if !a.manifest.listed.is_empty()
        && (selected(only, "kde") || selected(only, "fonts") || selected(only, "wallpaper"))
    {
        println!("  {n}. Reinstall/re-download the listed-only items (never copied into the backup):");
        for (dir, names) in &a.manifest.listed {
            // fonts category: only font dirs; wallpaper: only wallpaper dirs;
            // kde: themes/icons/plasma. Default (all) shows everything.
            let show = match dir.as_str() {
                d if d.contains("fonts") => selected(only, "fonts"),
                d if d.contains("Wallpapers") => selected(only, "wallpaper"),
                _ => selected(only, "kde"),
            };
            if show {
                println!("       {dir}: {}", names.join(", "));
            }
        }
        n += 1;
    }
    if selected(only, "fonts") && a.lists.contains_key("fonts.txt") {
        println!(
            "  {n}. Fonts in the backup list ({} families) come from packages — install the font packages above, then run: fc-cache -f",
            a.manifest.packages.get("fonts.txt").copied().unwrap_or(0)
        );
        n += 1;
    }
    if selected(only, "kde") || selected(only, "shortcuts") || selected(only, "wallpaper") {
        println!("  {n}. Log out and back in — panels, shortcuts and wallpaper only apply on a fresh KDE session.");
        n += 1;
    }
    if selected(only, "shell") {
        println!("  {n}. Open a new terminal (or run: source ~/.zshrc) for shell changes.");
    }
}


// ---------------------------------------------------------------- sync

#[derive(Serialize, Deserialize, Debug, Default)]
struct SyncConfig { repo: String }

fn sync_config_path(base:&Path)->PathBuf{ base.join(".config/dhb-backup/sync.json") }
fn sync_repo_dir(base:&Path)->PathBuf{
    std::env::var_os("DHB_BACKUP_REPO_DIR").map(PathBuf::from)
        .unwrap_or_else(|| base.join(".local/share/dhb-backup/repo"))
}
fn load_sync_config(base:&Path)->Result<SyncConfig,String>{
    let path=sync_config_path(base);
    let text=std::fs::read_to_string(&path).map_err(|_| "sync is not set up yet — run: dhb-backup sync init [--create]".to_string())?;
    serde_json::from_str(&text).map_err(|e| format!("bad sync config: {e}"))
}
fn save_sync_config(base:&Path,cfg:&SyncConfig)->Result<(),String>{
    let path=sync_config_path(base);
    if let Some(parent)=path.parent(){ std::fs::create_dir_all(parent).map_err(|e|e.to_string())?; }
    std::fs::write(&path,serde_json::to_string_pretty(cfg).unwrap()).map_err(|e|e.to_string())
}
fn git(dir:Option<&Path>,args:&[&str])->Result<String,String>{
    let mut cmd=Command::new("git");
    if let Some(d)=dir{ cmd.arg("-C").arg(d); }
    let out=cmd.args(args).output().map_err(|e| format!("run git: {e} (is git installed?)"))?;
    if out.status.success(){ Ok(String::from_utf8_lossy(&out.stdout).to_string()) }
    else { Err(format!("git {} failed: {}",args.join(" "),String::from_utf8_lossy(&out.stderr).trim())) }
}
fn gh_available()->bool{ Command::new("gh").arg("--version").output().map(|o|o.status.success()).unwrap_or(false) }

/// Parse `gh repo view --json isPrivate` output. Err = refuse.
fn check_private_json(json:&str)->Result<(),String>{
    let v:serde_json::Value=serde_json::from_str(json).map_err(|e|format!("bad gh output: {e}"))?;
    if v.get("isPrivate").and_then(|b|b.as_bool())==Some(true){ Ok(()) }
    else { Err("refusing: that repository is PUBLIC. Backups contain your configs — use a private repo.".into()) }
}

fn resolve_repo(arg:Option<&str>)->Result<String,String>{
    match arg {
        Some(a) if a.contains('/') => Ok(a.trim_end_matches(".git").to_string()),
        other => {
            let name=other.unwrap_or("dhb-backup-data");
            if !gh_available(){ return Err("gh CLI not found. Install it (sudo pacman -S github-cli), run `gh auth login`, or pass the full owner/repo.".into()); }
            let owner=run_capture("gh",&["api","user","--jq",".login"])
                .map(|s|s.trim().to_string()).filter(|s|!s.is_empty())
                .ok_or("could not get your GitHub login — run `gh auth login` first, or pass owner/repo.")?;
            Ok(format!("{owner}/{name}"))
        }
    }
}

fn sync_init(arg:Option<&str>,create:bool,base:&Path)->Result<(),String>{
    let repo=resolve_repo(arg)?;
    if !gh_available(){
        return Err("gh CLI not found. Install it (sudo pacman -S github-cli) and run `gh auth login`, then retry.".into());
    }
    match run_capture("gh",&["repo","view",&repo,"--json","isPrivate"]) {
        Some(json)=> check_private_json(&json)?,
        None if create => {
            println!("Creating private repository {repo} …");
            let out=Command::new("gh").args(["repo","create",&repo,"--private"]).output().map_err(|e|e.to_string())?;
            if !out.status.success(){ return Err(format!("gh repo create failed: {}",String::from_utf8_lossy(&out.stderr).trim())); }
        }
        None => return Err(format!("repository {repo} not found (or gh is not authenticated — run `gh auth login`). Create it as a PRIVATE repo first, or rerun with --create.")),
    }
    let dir=sync_repo_dir(base);
    if dir.join(".git").is_dir(){
        println!("Already cloned at {}",dir.display());
        let _=git(Some(&dir),&["pull","--ff-only"]);
    } else {
        if let Some(parent)=dir.parent(){ std::fs::create_dir_all(parent).map_err(|e|e.to_string())?; }
        let url=format!("https://github.com/{repo}.git");
        git(None,&["clone",&url,&dir.to_string_lossy()])?;
        println!("Cloned {repo} to {}",dir.display());
    }
    save_sync_config(base,&SyncConfig{repo:repo.clone()})?;
    println!("Sync ready: {repo} (private). Next: dhb-backup push");
    Ok(())
}

/// Secret-looking patterns. Returns (file, pattern name) — never values.
fn scan_secrets(a:&Archive)->Vec<(String,String)>{
    const NEEDLES:&[(&str,&str)]=&[
        ("-----BEGIN","private key block"),
        ("ghp_","GitHub token"),("github_pat_","GitHub token"),("gho_","GitHub token"),
        ("AKIA","AWS access key"),("xoxb-","Slack token"),("xoxp-","Slack token"),
        ("sk-proj-","API key"),("AIza","Google API key"),
    ];
    const ASSIGNS:&[&str]=&["password","passwd","api_key","apikey","api-key","secret","token","access_key","private_key"];
    let mut hits=Vec::new();
    for (rel,bytes) in &a.home_files {
        let Ok(text)=std::str::from_utf8(bytes) else { continue };
        for (needle,name) in NEEDLES {
            if text.contains(needle){ hits.push((rel.clone(),name.to_string())); }
        }
        for line in text.lines() {
            let low=line.to_lowercase();
            for key in ASSIGNS {
                if let Some(pos)=low.find(key){
                    let rest=&line[pos+key.len()..];
                    let rest=rest.trim_start();
                    if let Some(v)=rest.strip_prefix('=').or_else(||rest.strip_prefix(':')){
                        let v=v.trim().trim_matches(|c|c=='"'||c=='\''||c==';');
                        // ignore empty, variable refs, placeholders
                        if v.len()>=8 && !v.starts_with('$') && !v.starts_with('{') && !v.to_lowercase().contains("example") && !v.to_lowercase().contains("your") {
                            hits.push((rel.clone(),format!("{key} assignment")));
                        }
                    }
                }
            }
        }
    }
    hits.sort(); hits.dedup(); hits
}

fn backup_files(dir:&Path)->Vec<String>{
    let mut names:Vec<String>=std::fs::read_dir(dir).map(|rd| rd.flatten()
        .map(|e|e.file_name().to_string_lossy().to_string())
        .filter(|n|n.starts_with("backup-")&&n.ends_with(".tar.gz")).collect()).unwrap_or_default();
    names.sort(); names
}
/// Names to delete so only `keep` newest remain.
fn prune_list(names:&[String],keep:usize)->Vec<String>{
    if names.len()<=keep { Vec::new() } else { names[..names.len()-keep].to_vec() }
}

fn sync_push(force:bool,base:&Path)->Result<(),String>{
    let cfg=load_sync_config(base)?;
    let dir=sync_repo_dir(base);
    if !dir.join(".git").is_dir(){ return Err("sync repo not cloned — run: dhb-backup sync init".into()); }
    let _=git(Some(&dir),&["pull","--ff-only"]);
    let tmp=std::env::temp_dir().join(format!("dhb-backup-push-{}.tar.gz",std::process::id()));
    save(Some(tmp.clone()),base)?;
    let archive=read_archive(&tmp)?;
    let hits=scan_secrets(&archive);
    if !hits.is_empty() && !force {
        let _=std::fs::remove_file(&tmp);
        eprintln!("warning: secret-looking content in saved files (values not shown):");
        for (file,pat) in &hits { eprintln!("  {file}: {pat}"); }
        return Err("push aborted. Remove the secret from that file, or rerun with --force if it is not a real secret.".into());
    }
    if !hits.is_empty(){ eprintln!("warning: pushing despite {} secret-looking hit(s) (--force).",hits.len()); }
    let host: String = hostname().chars().map(|c| if c.is_alphanumeric()||c=='-' {c} else {'-'}).collect();
    let name=format!("backup-{}-{}.tar.gz",now_stamp(),host);
    std::fs::copy(&tmp,dir.join(&name)).map_err(|e|e.to_string())?;
    let _=std::fs::remove_file(&tmp);
    for old in prune_list(&backup_files(&dir),5){
        let _=std::fs::remove_file(dir.join(&old));
        println!("pruned old backup {old}");
    }
    git(Some(&dir),&["add","-A"])?;
    git(Some(&dir),&["commit","-m",&format!("backup {} {}",now_stamp(),host)])?;
    git(Some(&dir),&["push"])?;
    println!("Pushed {name} to {} (private).",cfg.repo);
    Ok(())
}

fn sync_pull(name:Option<&str>,yes:bool,base:&Path)->Result<(),String>{
    let cfg=load_sync_config(base)?;
    let dir=sync_repo_dir(base);
    if !dir.join(".git").is_dir(){ return Err("sync repo not cloned — run: dhb-backup sync init".into()); }
    let _=git(Some(&dir),&["pull","--ff-only"]);
    let names=backup_files(&dir);
    if names.is_empty(){ return Err(format!("no backups in {} yet — run dhb-backup push first.",cfg.repo)); }
    let Some(want)=name else {
        println!("Backups in {} (newest last):",cfg.repo);
        for n in &names { println!("  {n}"); }
        println!("\nRestore one with: dhb-backup pull <name>");
        return Ok(());
    };
    let chosen=names.iter().find(|n| n.as_str()==want || n.contains(want))
        .ok_or_else(|| format!("no backup matching '{want}'. Available: {}",names.join(", ")))?;
    let path=dir.join(chosen);
    println!("Preview of {chosen}:");
    restore(&path,true,&None,base)?;
    if !yes {
        print!("\nRestore {chosen}? Current configs are auto-backed up first. [y/N] ");
        std::io::stdout().flush().ok();
        let mut answer=String::new();
        std::io::stdin().read_line(&mut answer).map_err(|e|e.to_string())?;
        if !matches!(answer.trim().to_lowercase().as_str(),"y"|"yes"){
            println!("Cancelled, nothing changed.");
            return Ok(());
        }
    }
    restore(&path,false,&None,base)
}

fn sync_status(base:&Path)->Result<(),String>{
    let cfg=load_sync_config(base)?;
    let dir=sync_repo_dir(base);
    println!("repo: {} (private)",cfg.repo);
    println!("clone: {}",dir.display());
    let names=backup_files(&dir);
    println!("backups: {}",names.len());
    for n in &names { println!("  {n}"); }
    if let Ok(log)=git(Some(&dir),&["log","-1","--format=%ci %s"]){
        println!("last commit: {}",log.trim());
    }
    Ok(())
}

// ---------------------------------------------------------------- main

const COMMANDS: &[&str] = &["save", "list", "diff", "restore", "push", "pull", "sync"];

fn main_help() -> String {
    format!(
        "dhb-backup {version} — backup and restore your Arch/KDE setup\n\
         Panels, shortcuts, themes and packages in one small .tar.gz.\n\n\
         USAGE:\n  dhb-backup <command> [arguments]\n\n\
         COMMANDS:\n  \
         save      Save your current setup to a .tar.gz backup\n  \
         list      Show what is inside a backup\n  \
         diff      Compare a backup against your current setup\n  \
         restore   Restore configs from a backup (auto-backup first)\n  \
         push      Save and push a backup to your private sync repo\n  \
         pull      List sync backups, or restore one from the repo\n  \
         sync      Set up or inspect private-GitHub-repo sync\n  \
         help      Show this help, or help for one command\n\n\
         EXAMPLES:\n  \
         dhb-backup save ~/my-setup.tar.gz\n  \
         dhb-backup list ~/my-setup.tar.gz\n  \
         dhb-backup restore ~/my-setup.tar.gz --dry-run\n  \
         dhb-backup restore ~/my-setup.tar.gz\n  \
         dhb-backup sync init --create\n  \
         dhb-backup push\n\n\
         Run 'dhb-backup help <command>' for details and examples,\n\
         e.g. 'dhb-backup help restore'.",
        version = env!("CARGO_PKG_VERSION")
    )
}

fn command_help(cmd: &str) -> Option<String> {
    let text = match cmd {
        "save" => {
            "dhb-backup save — save your current Arch/KDE setup\n\n\
             USAGE:\n  dhb-backup save [output.tar.gz]\n\n\
             Collects curated KDE/desktop configs (panels, shortcuts, Konsole,\n\
             color schemes, shell rc files, current wallpaper if under 5 MB),\n\
             package lists (pacman, AUR, flatpak), enabled user services and\n\
             font names into one .tar.gz with a manifest.json. Fonts, icons\n\
             and themes are listed by name, not copied, so a backup stays a\n\
             few MB. Secrets (~/.ssh, keyrings, browser profiles, .env) are\n\
             never included. Read-only: save changes nothing on your system.\n\n\
             ARGUMENTS:\n  \
             output.tar.gz   Where to write (default: dhb-backup-<date>.tar.gz\n                  \
             in the current directory)\n\n\
             EXAMPLES:\n  \
             dhb-backup save\n  \
             dhb-backup save ~/my-setup.tar.gz"
        }
        "list" => {
            "dhb-backup list — show what is inside a backup\n\n\
             USAGE:\n  dhb-backup list <file.tar.gz>\n\n\
             Prints the manifest: when and where the backup was made, every\n\
             config file in it, package-list counts, and the fonts/icons/\n\
             themes recorded by name only. Read-only.\n\n\
             EXAMPLES:\n  \
             dhb-backup list ~/my-setup.tar.gz"
        }
        "diff" => {
            "dhb-backup diff — compare a backup against your current setup\n\n\
             USAGE:\n  dhb-backup diff <file.tar.gz>\n\n\
             Reports how many files are changed, missing or identical\n\
             compared with your home directory, and lists the changed and\n\
             missing ones. Use it before a restore to see exactly what\n\
             would be overwritten. Read-only.\n\n\
             EXAMPLES:\n  \
             dhb-backup diff ~/my-setup.tar.gz"
        }
        "restore" => {
            "dhb-backup restore — restore configs from a backup\n\n\
             USAGE:\n  dhb-backup restore <file.tar.gz> [--dry-run]\n                     \
             [--only kde,shortcuts,packages,fonts,shell,wallpaper]\n\n\
             Places the backed-up config files back into your home\n\
             directory. Your current configs are auto-backed up first to\n\
             ~/dhb-backup-before-restore-<date>.tar.gz. Package install\n\
             commands (pacman/yay) are printed, never run for you — no\n\
             sudo, you stay in control. Ends with the exact next steps\n\
             (relogin for panels/shortcuts, fc-cache for fonts, themes and\n\
             icons to reinstall by name).\n\n\
             OPTIONS:\n  \
             --dry-run        Preview only: show what would be written,\n                   \
             change nothing\n  \
             --only <list>    Restore only these categories, comma-separated:\n                   \
             kde, shortcuts, packages, fonts, shell, wallpaper\n\n\
             EXAMPLES:\n  \
             dhb-backup restore ~/my-setup.tar.gz --dry-run\n  \
             dhb-backup restore ~/my-setup.tar.gz\n  \
             dhb-backup restore ~/my-setup.tar.gz --only shortcuts\n  \
             dhb-backup restore ~/my-setup.tar.gz --only kde,packages,fonts"
        }
        "push" => {
            "dhb-backup push — save and push a backup to your sync repo\n\n\
             USAGE:\n  dhb-backup push [--force]\n\n\
             Saves a fresh backup and pushes it to the private GitHub repo\n\
             configured by 'dhb-backup sync init'. Keeps the last 5\n\
             backups and prunes older ones. Before pushing, saved text\n\
             files are scanned for secret-looking content (tokens, API\n\
             keys, password assignments); a hit aborts the push and names\n\
             the file and pattern, never the value.\n\n\
             OPTIONS:\n  \
             --force   Push even if the secret scan found something\n            \
             (only if you are sure it is not a real secret)\n\n\
             EXAMPLES:\n  \
             dhb-backup push"
        }
        "pull" => {
            "dhb-backup pull — list or restore backups from your sync repo\n\n\
             USAGE:\n  dhb-backup pull [backup-name] [--yes]\n\n\
             With no name, lists the backups in your private sync repo.\n\
             With a name (exact or a unique part of it), shows a dry-run\n\
             preview, asks for confirmation, then restores it — your\n\
             current configs are auto-backed up first, as with restore.\n\n\
             OPTIONS:\n  \
             --yes   Skip the confirmation prompt\n\n\
             EXAMPLES:\n  \
             dhb-backup pull\n  \
             dhb-backup pull backup-2026-12-31_130031-youss.tar.gz"
        }
        "sync" => {
            "dhb-backup sync — keep backups in a private GitHub repo\n\n\
             USAGE:\n  dhb-backup sync init [owner/repo] [--create]\n  \
             dhb-backup sync status\n\n\
             Sync stores backups off-machine in a private GitHub repo\n\
             (public repos are refused). Needs git and the gh CLI\n\
             ('gh auth login'). After init, use 'dhb-backup push' and\n\
             'dhb-backup pull'.\n\n\
             COMMANDS:\n  \
             init [owner/repo]   One-time setup. Default repo name:\n                      \
             dhb-backup-data under your GitHub login.\n                      \
             --create creates it (private) if missing.\n  \
             status              Show repo, clone path and backups.\n\n\
             EXAMPLES:\n  \
             dhb-backup sync init --create\n  \
             dhb-backup sync init yourname/dhb-backup-data\n  \
             dhb-backup sync status"
        }
        _ => return None,
    };
    Some(text.to_string())
}

#[derive(Debug, PartialEq)]
enum HelpAction {
    Show(String),
    Error(String),
}

/// Decide whether `args` is a help/version request. Pure, so routing is
/// testable without spawning the binary. `None` = run the command normally.
fn help_action(args: &[String]) -> Option<HelpAction> {
    let first = args.first().map(|s| s.as_str())?;
    match first {
        "--help" | "-h" | "help" => match args.get(1).map(|s| s.as_str()) {
            None => Some(HelpAction::Show(main_help())),
            // `help sync init` / `help sync status` show the sync help.
            Some("sync") => Some(HelpAction::Show(command_help("sync").unwrap())),
            Some(cmd) => match command_help(cmd) {
                Some(text) => Some(HelpAction::Show(text)),
                None => Some(HelpAction::Error(format!(
                    "unknown help topic '{cmd}'\nRun 'dhb-backup --help' to see the commands."
                ))),
            },
        },
        "--version" | "-V" => Some(HelpAction::Show(format!(
            "dhb-backup {}",
            env!("CARGO_PKG_VERSION")
        ))),
        cmd if COMMANDS.contains(&cmd) => {
            if args[1..].iter().any(|a| a == "--help" || a == "-h") {
                Some(HelpAction::Show(command_help(cmd).unwrap()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn main() {
    // Rust ignores SIGPIPE, so println! panics when piped into `head`.
    // Restore the default disposition: die quietly like other CLI tools.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match help_action(&args) {
        Some(HelpAction::Show(text)) => {
            println!("{text}");
            return;
        }
        Some(HelpAction::Error(msg)) => {
            eprintln!("error: {msg}");
            std::process::exit(2);
        }
        None => {}
    }
    let result = match args.first().map(|s| s.as_str()) {
        Some("save") => save(args.get(1).map(PathBuf::from), &home()).map(|_| ()),
        Some("list") => match args.get(1) {
            Some(p) => list(Path::new(p)),
            None => Err("list needs a backup file (see: dhb-backup help list)".into()),
        },
        Some("diff") => match args.get(1) {
            Some(p) => diff(Path::new(p), &home()),
            None => Err("diff needs a backup file (see: dhb-backup help diff)".into()),
        },
        Some("restore") => match args.get(1) {
            Some(p) => parse_only(&args).and_then(|only| {
                restore(Path::new(p), args.iter().any(|a| a == "--dry-run"), &only, &home())
            }),
            None => Err("restore needs a backup file (see: dhb-backup help restore)".into()),
        },
        Some("sync") => match args.get(1).map(|s| s.as_str()) {
            Some("init") => sync_init(
                args.get(2).map(|s| s.as_str()).filter(|a| !a.starts_with("--")),
                args.iter().any(|a| a == "--create"),
                &home(),
            ),
            Some("status") => sync_status(&home()),
            Some(other) => Err(format!(
                "unknown sync command '{other}'\nRun 'dhb-backup help sync' for usage."
            )),
            None => Err("sync needs a subcommand: init or status\nRun 'dhb-backup help sync' for usage.".into()),
        },
        Some("push") => sync_push(args.iter().any(|a| a == "--force"), &home()),
        Some("pull") => sync_pull(
            args.get(1).map(|s| s.as_str()).filter(|a| !a.starts_with("--")),
            args.iter().any(|a| a == "--yes"),
            &home(),
        ),
        Some(other) => {
            eprintln!("error: unknown command '{other}'");
            eprintln!("Run 'dhb-backup --help' to see the commands.");
            std::process::exit(2);
        }
        None => {
            eprintln!("{}", main_help());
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
        restore(&archive, false, &None, &dst).unwrap();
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
    #[test]
    fn hostname_fallbacks() {
        assert_eq!(
            hostname_from(None, Some("x395\n".into()), None, None),
            "x395"
        );
        assert_eq!(
            hostname_from(Some("envhost".into()), Some("  \n".into()), None, Some("prochost".into())),
            "prochost"
        );
        assert_eq!(hostname_from(None, None, Some("cmdhost\n".into()), None), "cmdhost");
        assert_eq!(hostname_from(None, None, None, None), "unknown");
    }

    #[test]
    fn categories_and_only_parsing() {
        assert_eq!(category_of(".config/kglobalshortcutsrc"), "shortcuts");
        assert_eq!(category_of(".zshrc"), "shell");
        assert_eq!(category_of(".config/fontconfig/fonts.conf"), "fonts");
        assert_eq!(category_of("Pictures/pics/wall.jpg"), "wallpaper");
        assert_eq!(category_of(".config/kwinrc"), "kde");
        let args: Vec<String> = ["restore", "f", "--only", "kde, shell"].iter().map(|s| s.to_string()).collect();
        assert_eq!(parse_only(&args).unwrap(), Some(vec!["kde".into(), "shell".into()]));
        let args: Vec<String> = ["restore", "f", "--only=bogus"].iter().map(|s| s.to_string()).collect();
        assert!(parse_only(&args).is_err());
    }

    #[test]
    fn diff_and_selective_restore() {
        let root = std::env::temp_dir().join(format!("dhb-backup-diff-{}", std::process::id()));
        let src = root.join("src");
        let dst = root.join("dst");
        std::fs::create_dir_all(src.join(".config")).unwrap();
        std::fs::write(src.join(".config/kwinrc"), "new\n").unwrap();
        std::fs::write(src.join(".config/kglobalshortcutsrc"), "keys\n").unwrap();
        std::fs::write(src.join(".zshrc"), "shell\n").unwrap();
        let archive = root.join("backup.tar.gz");
        save(Some(archive.clone()), &src).unwrap();

        std::fs::create_dir_all(dst.join(".config")).unwrap();
        std::fs::write(dst.join(".config/kwinrc"), "old\n").unwrap(); // changed
        std::fs::write(dst.join(".zshrc"), "shell\n").unwrap(); // identical
        // shortcuts missing
        let read = read_archive(&archive).unwrap();
        let d = diff_archive(&read, &dst);
        assert_eq!(d.changed, vec![".config/kwinrc".to_string()]);
        assert_eq!(d.missing, vec![".config/kglobalshortcutsrc".to_string()]);
        assert_eq!(d.identical, 1);

        // Selective: shell only must not touch kde/shortcuts.
        let only = Some(vec!["shell".to_string()]);
        restore(&archive, false, &only, &dst).unwrap();
        assert_eq!(std::fs::read_to_string(dst.join(".config/kwinrc")).unwrap(), "old\n");
        assert!(!dst.join(".config/kglobalshortcutsrc").exists());
        std::fs::remove_dir_all(&root).ok();
    }
    #[test]
    fn secret_scan_and_public_refusal_and_prune() {
        assert!(check_private_json(r#"{"isPrivate":true}"#).is_ok());
        assert!(check_private_json(r#"{"isPrivate":false}"#).is_err());
        let names: Vec<String> = (1..=7).map(|i| format!("backup-2026-12-3{i}_x.tar.gz")).collect();
        assert_eq!(prune_list(&names, 5).len(), 2);
        assert!(prune_list(&names[..3], 5).is_empty());
        let a = Archive {
            manifest: Manifest::default(),
            home_files: vec![
                (".zshrc".into(), b"export TOKEN=supersecretvalue123\n".to_vec()),
                (".config/kwinrc".into(), b"[Windows]\n".to_vec()),
            ],
            lists: BTreeMap::new(),
        };
        let hits = scan_secrets(&a);
        assert!(hits.iter().any(|(f, _)| f == ".zshrc"));
        assert!(hits.iter().all(|(_, p)| !p.contains("supersecret")));
    }

    #[test]
    fn sync_roundtrip_local_bare() {
        // Local bare repo as the "private GitHub repo" remote.
        let root = std::env::temp_dir().join(format!("dhb-backup-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home_dir = root.join("home");
        let bare = root.join("remote.git");
        std::fs::create_dir_all(home_dir.join(".config")).unwrap();
        std::fs::write(home_dir.join(".config/kwinrc"), "[Windows]\nFocus=1\n").unwrap();
        git(None, &["init", "--bare", &bare.to_string_lossy()]).unwrap();
        let repo_dir = root.join("clone");
        git(None, &["clone", &bare.to_string_lossy(), &repo_dir.to_string_lossy()]).unwrap();
        git(Some(&repo_dir), &["config", "user.email", "t@t"]).unwrap();
        git(Some(&repo_dir), &["config", "user.name", "t"]).unwrap();
        std::env::set_var("DHB_BACKUP_REPO_DIR", &repo_dir);
        save_sync_config(&home_dir, &SyncConfig { repo: "test/dhb-backup-data".into() }).unwrap();

        sync_push(false, &home_dir).unwrap();
        assert_eq!(backup_files(&repo_dir).len(), 1);
        // secret aborts push
        std::fs::write(home_dir.join(".zshrc"), "export API_KEY=supersecretvalue123\n").unwrap();
        assert!(sync_push(false, &home_dir).is_err());
        assert_eq!(backup_files(&repo_dir).len(), 1);
        std::fs::remove_file(home_dir.join(".zshrc")).unwrap();
        // pull lists, then restores with --yes
        sync_pull(None, true, &home_dir).unwrap();
        std::fs::write(home_dir.join(".config/kwinrc"), "changed\n").unwrap();
        let name = backup_files(&repo_dir)[0].clone();
        sync_pull(Some(&name), true, &home_dir).unwrap();
        assert_eq!(std::fs::read_to_string(home_dir.join(".config/kwinrc")).unwrap(), "[Windows]\nFocus=1\n");
        sync_status(&home_dir).unwrap();
        std::env::remove_var("DHB_BACKUP_REPO_DIR");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn help_routing() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let shown = |a: &[&str]| match help_action(&v(a)) {
            Some(HelpAction::Show(t)) => t,
            other => panic!("expected Show for {a:?}, got {other:?}"),
        };
        // Main help via every spelling, listing all commands + examples.
        for a in [&["--help"][..], &["-h"][..], &["help"][..]] {
            let t = shown(a);
            for cmd in COMMANDS {
                assert!(t.contains(cmd), "main help missing {cmd}");
            }
            assert!(t.contains("EXAMPLES:"));
            assert!(t.contains("dhb-backup save ~/my-setup.tar.gz"));
            assert!(t.contains("help <command>"));
        }
        // Per-command help via `help <cmd>` and `<cmd> --help`/`-h`.
        for cmd in COMMANDS {
            for a in [vec!["help", cmd], vec![cmd, "--help"], vec![cmd, "-h"]] {
                let t = shown(&a);
                assert!(t.contains("USAGE:"), "{a:?} missing USAGE");
                assert!(t.contains("EXAMPLES:"), "{a:?} missing EXAMPLES");
                assert!(t.contains(&format!("dhb-backup {cmd}")), "{a:?}");
            }
        }
        // Detailed content spot checks.
        let t = shown(&["restore", "--help"]);
        assert!(t.contains("--dry-run") && t.contains("--only"));
        assert!(t.contains("auto-backed up"));
        let t = shown(&["help", "sync", "init"]);
        assert!(t.contains("--create") && t.contains("sync status"));
        let t = shown(&["sync", "init", "--help"]);
        assert!(t.contains("--create"));
        assert!(shown(&["push", "--help"]).contains("--force"));
        assert!(shown(&["pull", "--help"]).contains("--yes"));
        // Unknown help topic: error with a --help hint.
        match help_action(&v(&["help", "bogus"])) {
            Some(HelpAction::Error(m)) => {
                assert!(m.contains("bogus"));
                assert!(m.contains("dhb-backup --help"));
            }
            other => panic!("expected Error, got {other:?}"),
        }
        assert!(command_help("bogus").is_none());
        // Normal commands and unknown commands are not help requests
        // (main reports unknown commands with the same --help hint).
        assert_eq!(help_action(&v(&["save"])), None);
        assert_eq!(help_action(&v(&["restore", "f.tar.gz", "--dry-run"])), None);
        assert_eq!(help_action(&v(&["bogus"])), None);
        assert_eq!(help_action(&v(&[])), None);
        // Version.
        assert!(shown(&["--version"]).contains(env!("CARGO_PKG_VERSION")));
        assert!(shown(&["-V"]).contains("dhb-backup"));
    }
}
