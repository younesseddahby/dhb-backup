# dhb-backup

Backup and restore your Arch/KDE setup in one command — panels,
shortcuts, themes and packages.

One small Rust binary, no runtime dependencies. Works on any Arch
install; part of the DHB family.

## Quickstart (60 seconds)

```sh
# 1. Install
curl -L https://github.com/younesseddahby/dhb-backup/releases/latest/download/dhb-backup-x86_64.tar.gz | tar -xz && sudo install -m755 dhb-backup /usr/local/bin/

# 2. Save your setup (panels, shortcuts, themes, package lists)
dhb-backup save ~/my-setup.tar.gz

# 3. On a fresh install: preview, then restore
dhb-backup restore ~/my-setup.tar.gz --dry-run   # changes nothing
dhb-backup restore ~/my-setup.tar.gz             # auto-backs up current configs first

# 4. Optional: keep backups in a private GitHub repo (needs gh CLI)
dhb-backup sync init --create
dhb-backup push
```

Stuck? `dhb-backup --help` lists every command, and
`dhb-backup help restore` (or any command) shows detailed help with
examples.

## Install

```sh
curl -L https://github.com/younesseddahby/dhb-backup/releases/latest/download/dhb-backup-x86_64.tar.gz | tar -xz && sudo install -m755 dhb-backup /usr/local/bin/
```

Or build from source:

```sh
git clone https://github.com/younesseddahby/dhb-backup.git
cd dhb-backup
cargo build --release
./target/release/dhb-backup save
```

Dependencies are minimal (`tar`, `flate2`, `serde`, `serde_json`) so
the first build download stays small.

## Usage

```sh
# Save current setup (default name: dhb-backup-<date>.tar.gz)
dhb-backup save
dhb-backup save ~/my-setup.tar.gz

# See what is inside a backup
dhb-backup list ~/my-setup.tar.gz

# Compare a backup against your current setup (changed/missing/identical)
dhb-backup diff ~/my-setup.tar.gz

# Preview a restore — changes nothing
dhb-backup restore ~/my-setup.tar.gz --dry-run

# Restore configs (current configs are auto-backed up first to
# ~/dhb-backup-before-restore-<date>.tar.gz)
dhb-backup restore ~/my-setup.tar.gz

# Restore only some categories
dhb-backup restore ~/my-setup.tar.gz --only kde,shortcuts
dhb-backup restore ~/my-setup.tar.gz --only packages,fonts,shell,wallpaper
```

## Sync (private GitHub repo)

Keep backups off-machine in a **private** GitHub repo (public repos
are refused). Needs `git` and the `gh` CLI (`gh auth login`).

```sh
# One-time setup (creates the private repo with --create,
# default name: dhb-backup-data)
dhb-backup sync init --create
# or: dhb-backup sync init yourname/dhb-backup-data

# Save + push a backup (keeps the last 5, prunes older)
dhb-backup push

# List backups in the repo, then restore one
# (dry-run preview first, asks before restoring; --yes skips)
dhb-backup pull
dhb-backup pull backup-2026-12-31_124821-youss.tar.gz

dhb-backup sync status
```

Before pushing, saved text files are scanned for secret-looking
content (tokens, API keys, password assignments). A hit aborts the
push and names the file and pattern — never the value. `--force`
overrides if it is not a real secret.

Categories for `--only`: `kde`, `shortcuts`, `packages`, `fonts`,
`shell`, `wallpaper`.

Restore places config files and **prints** the package install commands
(`sudo pacman -S --needed …`, `yay -S --needed …`) instead of running
them — you stay in control of installs. It ends with the exact next
steps for what you restored (relogin for panels/shortcuts, `fc-cache -f`
for fonts, themes/icons to reinstall by name).

## Example

```console
$ dhb-backup save ~/my-setup.tar.gz
Saved 56 config files (2.7 MB) to /home/youss/my-setup.tar.gz (2.6 MB)
flatpak.txt: 1
fonts.txt: 660
pacman-aur.txt: 52
pacman-explicit.txt: 162
systemd-user-enabled.txt: 14
listed only, not copied: .icons (8 entries)
listed only, not copied: .local/share/icons (23 entries)
listed only, not copied: .local/share/plasma (4 entries)
listed only, not copied: .themes (19 entries)

$ dhb-backup diff ~/my-setup.tar.gz
Backup from youss (Arch Linux, 2026-12-31_124821) vs /home/youss

0 changed, 0 missing, 56 identical (of 56 files)
Everything already matches this backup.
```

## Safety

- `save` and `list` only read; `restore --dry-run` changes nothing.
- Real `restore` first auto-backs-up your current configs to
  `~/dhb-backup-before-restore-<date>.tar.gz`.
- Secrets are never saved: `~/.ssh`, `~/.gnupg`, keyrings, browser
  profiles, password stores, `.env` files — an explicit denylist,
  enforced again on restore.
- Fonts, icons and themes are listed by name in the manifest, not
  copied — a backup stays a few MB. Per-file cap 5 MB; anything
  bigger is skipped and reported.
- Machine-specific files (monitor layout) are skipped. Archive paths
  that try to escape `$HOME` are rejected.
- No sudo, no auto-install: package commands are printed for you.

## What is saved

A curated list of KDE/desktop config files (`kdeglobals`, `kwinrc`,
`kglobalshortcutsrc`, plasma applets/panels, Konsole profiles, color
schemes, `~/.config/systemd/user`, shell rc files, current wallpaper
if under 5 MB), only files that exist, plus package/service/font
lists and a `manifest.json` (date, hostname, distro, file list,
counts).

## Roadmap

- GUI (Tauri, same stack as To Do)
- Encrypted backups
- AUR package `dhb-backup-bin`
- Optional package auto-install

## License

GPL-3.0-or-later — see [LICENSE](LICENSE).
