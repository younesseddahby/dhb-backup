# dhb-backup

Backup and restore your Arch/KDE setup in one tarball: KDE configs
(panels, shortcuts, KWin, Konsole, themes…), package lists
(pacman / AUR / flatpak), enabled user services, fonts.

One Rust binary, no runtime dependencies. Works on any Arch install;
preinstalled on DHB-OS.

## Usage

```sh
# Save current setup (default name: dhb-backup-<date>.tar.gz)
dhb-backup save
dhb-backup save my-setup.tar.gz

# See what is inside a backup
dhb-backup list my-setup.tar.gz

# Preview a restore — changes nothing
dhb-backup restore my-setup.tar.gz --dry-run

# Restore configs (current configs are auto-backed up first to
# ~/dhb-backup-before-restore-<date>.tar.gz)
dhb-backup restore my-setup.tar.gz

# Compare a backup against your current setup (changed/missing/identical)
dhb-backup diff my-setup.tar.gz

# Restore only some categories
dhb-backup restore my-setup.tar.gz --only kde,shortcuts
dhb-backup restore my-setup.tar.gz --only packages,fonts,shell,wallpaper
```

Restore places config files and **prints** the package install commands
(`sudo pacman -S --needed …`, `yay -S --needed …`) instead of running
them — you stay in control of installs in this version.

## What is saved — and what never is

Saved: a curated list of KDE/desktop config files and directories
(`kdeglobals`, `kwinrc`, `kglobalshortcutsrc`, plasma applets/panels,
Konsole profiles, color schemes, fonts, `~/.config/systemd/user`, …),
only files that exist, plus package/service/font lists and a
`manifest.json` (date, hostname, distro, file list, counts).

Never saved: `~/.ssh`, `~/.gnupg`, keyrings, browser profiles,
password stores, `.env` files — an explicit denylist, enforced again
on restore. Machine-specific files (monitor layout) are skipped.
Archive paths that try to escape `$HOME` are rejected.

## Build

```sh
cargo build --release
./target/release/dhb-backup save
```

Dependencies are minimal (`tar`, `flate2`, `serde`, `serde_json`) so
the first build download stays small.

## Roadmap

- Optional package auto-install
- GUI (Tauri, same stack as To Do)
- Encrypted backups, sync to a private repo
- AUR package `dhb-backup-bin`

GPL-3.0-or-later.
