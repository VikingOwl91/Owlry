# Changelog

User-facing changes for Owlry. Older releases are documented at
<https://somegit.dev/Owlibou/owlry/releases>.

## 2.9.0 - 2026-12-05

### Added

- `owlry --print` (with `-m <mode>` or a profile): picking a result writes its
  text to stdout instead of running it, unchanged and without a trailing
  newline, and Esc exits 1. Covers emoji, clipboard history, rofimoji and
  dmenu entries, so a wrapper can hand the pick to a typer:
  `text=$(owlry -m emoji --print) && wtype -- "$text"`. Results that only run
  something are refused with a notification. See "Print mode" in
  `docs/usage.md`.

### Changed

- The GTK window is the new `gtk-ui` cargo feature, on by default and in
  `full`. Packaged builds are unchanged. A build with `--no-default-features`
  is the daemon and the CLI only and says so when asked for a window.
- The AUR build no longer ships an empty `owlry-debug` package.
- `owlry-git`, a package that builds `main`, is published to the AUR next to
  `owlry`.

### Fixed

- `-m clip`, `web`, `file` and `bm` (and the same names in a profile's `modes`
  or the tab list) opened an empty list: the short names from `--help` were
  only understood by the `:name` search prefixes. They now resolve to their
  providers.
- `-m auto` opens the default mixed view instead of a provider that does not
  exist.

### Also in this release

- The release is now built and tested by CI before anything is published, and
  `owlry-git` shows the release's version on the AUR.
- Dependencies are up to date: zbus 6, notify-rust 4.19, and fixes for the
  `url`, `rustix` and yanked-crate advisories. The `chrono` advisory stays
  accepted, as before (see `docs/dependency-audit.md`).
- The build uses Rust 1.100.1 and no longer raises cargo 1.100's manifest
  warnings.
- Two flaky tests are fixed: the launch scope test and the socket directory
  mode test.
- For developers: the `bench-exit` feature and `scripts/bench-client` count a
  UI client's instructions from exec to the first frame, to results, or per
  keystroke.

## 2.8.2 - 2026-11-20

### Fixed

- With `use_uwsm = false`, every launched app is moved into its own transient
  systemd user scope (`app-owlry-<appid>-<rand>.scope` under
  `app-graphical.slice`) via the user manager's `StartTransientUnit`, so
  owlry's scope contains only owlry afterwards — monitoring, systemd-cgtop, OOM
  handling and stopping the scope no longer hit the apps together with owlry.
  The scope contains the spawned process and any children it forks after the
  move. Non-D-Bus-activatable `.desktop` entries with a plain `Exec` line are
  spawned directly from the parsed argv, so the scoped PID is the app process
  itself; `Terminal=true` entries launch in owlry's configured
  `terminal_command` (default `xterm`) rather than whatever terminal gio/glib
  would pick. D-Bus-activatable entries, and entries whose `Exec` is
  shell-invoking or unparseable, still go through `gio launch` (D-Bus
  activation / gio's own handling) and get their own unit from the user
  manager. Without a session bus / systemd user manager, apps are spawned
  directly as before.

## 2.8.1 - 2026-11-02

### Fixed

- The Arch package automatically migrates active systemd sockets at the packaged
  default path when upgrading from 2.7.0. It stops the old daemon and socket
  together before restoring the listener, so the legacy daemon cannot unlink
  the replacement socket. Normal upgrades in this configuration need no manual
  recovery.
- Interrupted migrations retain pending state for a retry. Healthy sockets,
  deliberately inactive units and custom socket paths are left alone.
- Report a missing inherited socket with recovery steps, and document upgrade
  handling for service-only and manually started daemons.

### Upgrade notes

- Service-only users must restart `owlry.service` after upgrading. Manually
  started daemons must also be restarted; custom socket paths need manual
  upgrade handling. See [Upgrading](docs/upgrading.md).
- Check pacman output for migration failures. A failed migration does not roll
  back the package transaction; the upgrade guide explains how to retry.

## 2.8.0 - 2026-10-28

Security hardening release. The launcher no longer builds shell command
strings from provider results, desktop entries, or implicit direct commands.

### Security

- IPC clients and the daemon verify each other's effective UID with
  `SO_PEERCRED`. The socket must live in a user-owned, private directory.
- Provider results use typed argv, stdin, and pipe activations. Legacy shell
  payloads are refused, and script-provider items can no longer reach `sh -c`
  through the old prefix allowlist.
- Desktop `Exec` lines are parsed into argv with field-code expansion. Handlers
  that explicitly invoke a shell are refused.
- `fd` and `locate` searches pass `--` before the user pattern.
- Frecency files are created and tightened to 0600 and reject symlinks,
  hardlinks, FIFOs, and foreign owners.
- systemd submenu actions validate unit names and carry argv.
- Currency fetches have connect and total timeouts, a 1 MiB response cap, and
  per-line parse resilience.

### Changed

- Shell syntax in the search field requires the explicit `:shell` prefix.
  `:cmd` remains a PATH-command filter.
- Lua providers should use `program`, `args`, and `stdin`. `command` strings
  are still parsed, but unquoted shell metacharacters are rejected.
- The IPC activation schema changed. Restart the daemon after upgrading.

### Fixed

- The daemon backs off on transient accept errors instead of spinning.
- Stdin activation no longer risks blocking the UI thread.
- Lock files are validated and tightened before use.

### Dependencies

- tokio updated to 1.53.3 for RUSTSEC-2026-0386.
- Three unmaintained zbus-family advisories are documented exceptions until
  notify-rust moves to zbus 6.
