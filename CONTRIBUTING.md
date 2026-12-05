# Contributing to Owlry

Owlry is developed on [Gitea](https://somegit.dev/Owlibou/owlry). Issues and
pull requests are welcome there. For security problems, contact the maintainer
privately instead of opening a public issue. The maintainer address is in
`aur/owlry/PKGBUILD`.

## Development setup

The development toolchain is pinned in `rust-toolchain.toml` (Rust 1.100).
The crate MSRV is Rust 1.90, declared in `crates/owlry/Cargo.toml`.

System dependencies:

```bash
# Arch
sudo pacman -S gtk4 gtk4-layer-shell

# Ubuntu / Debian
sudo apt install libgtk-4-dev libgtk4-layer-shell-dev

# Fedora
sudo dnf install gtk4-devel gtk4-layer-shell-devel
```

Build and run:

```bash
cargo build --release --features full   # matches the AUR build
cargo run -p owlry                      # UI
cargo run -p owlry -- -d                # daemon
```

`just install-local` installs a development build into `/usr/bin` and the
systemd user units. Prefer the AUR package for normal use.

## Tests and checks

```bash
just fmt-check     # rustfmt
just check         # cargo check and strict Clippy on both feature axes
just test          # tests on both feature axes
just audit         # cargo audit --deny warnings
just verify        # all of the above
```

`just verify` is the gate used by CI. Run it before opening a pull request.
The test suite runs both `--all-features` and `--no-default-features`; changes
to feature-gated providers should keep both green.

Tests that touch environment variables, sockets, or temporary files should
use isolated temporary directories and restore any process state they change.

## Code and commit style

- Keep changes focused. Do not mix unrelated refactors with a fix.
- Follow the existing conventional commit style (`fix:`, `feat:`, `docs:`,
  `chore:`).
- Run `cargo fmt --all` and keep Clippy clean with `-D warnings`.
- Add regression tests for behavior changes, especially provider parsing,
  launch paths, socket handling, and configuration.
- Do not add comments or docstrings to code you did not change.
- Keep user-facing documentation in sync with behavior. The README is the
  landing page; detailed material lives under `docs/`.

## Documentation and media

The README is intentionally short. Put detailed usage, configuration,
theming, architecture, and upgrade notes in `docs/` and link them from the
README.

The media guide in [docs/media.md](docs/media.md) describes how to capture
screenshots and the demo GIF from a real Owlry session. Do not use generated
or synthetic UI images.

## Packaging

The AUR recipe lives in `aur/owlry/`. Releases are cut by CI: pushing a
`v<version>` tag starts `.gitea/workflows/release.yml`, which runs the quality
gate, builds `owlry-<version>.tar.gz` from the tag, builds and tests the
package from it with makepkg, and only then attaches the tarball to the Gitea
release (body: `docs/releases/<version>.md`) and pushes the recipe to the AUR.
A broken recipe therefore stops the run before anything is public.

`main` is protected, so a release is a PR followed by a tag:

```bash
git switch -c release/<version> origin/main
just bump <version>     # crate version, Cargo.lock, man page, PKGBUILD pkgver; commits
# add the CHANGELOG.md entry and docs/releases/<version>.md, commit, open a PR
# once it is merged:
git fetch origin
git tag -a v<version> origin/main -m "owlry <version>"
git push origin v<version>      # starts release.yml; only the Owners team may push v* tags
```

Write the release notes for the people who run the package, not for the
commit log:

- `CHANGELOG.md` entry: `### Added`, `### Changed` and `### Fixed` hold what a
  user sees or has to know, one bullet each, with the flag or option in code
  and a pointer to the docs when there is one. Anything a user cannot see
  (dependency bumps, toolchain, CI, tests, developer tooling) goes under
  `### Also in this release`, as short plain statements of what was done, not
  as features. Leave out what is not worth a line.
- `docs/releases/<version>.md` (the release page and the installed notes): a
  short intro, `## What changed` for the visible changes, a short
  `## Also in this release` paragraph for the rest, and `## Upgrading`. It
  points to `CHANGELOG.md` for the full list.
- The title is `owlry <version>`, which the workflow sets.

The workflow refuses a tag that is not on `main`, does not match the crate
version or `pkgver` in `aur/owlry/PKGBUILD`, or lacks the release notes or
changelog entry. To try a change to the workflow before tagging, run it by
hand from the Actions tab (`workflow_dispatch`) with `tag` set to `main`: it
builds and tests everything and proves the AUR key, but publishes nothing.

Repo settings it needs: the secret `VIKINGOWL_AUR_SSH_KEY` (a private key
without a passphrase, used only by this workflow, whose public half is on the
AUR account) and the variable `VIKINGOWL_AUR_GIT_EMAIL` (optionally
`VIKINGOWL_AUR_GIT_NAME`) for the AUR commit author. The release itself uses the run's own token, so no
`GITEA_TOKEN` secret exists (Gitea refuses secret names starting with `GITEA_`
or `GITHUB_`).

`aur/owlry-git/` holds the recipe of `owlry-git`, which builds `main` on the
user's machine and takes its version from `git describe`. Its helper files are
symlinks to `aur/owlry/`'s. The release workflow pushes it with each release,
but only when the recipe changed; new commits on `main` never need a push,
since `paru -Syu --devel` (or yay's) notices them. Keep its `depends`, build
steps and `package()` in step with `aur/owlry/PKGBUILD`.

The workflow always sets `pkgrel=1`, and a tag must match the crate version,
so a packaging-only fix (`pkgrel=2`) cannot go through it. Do not hand-edit the
AUR repository: the next release overwrites it. Ship a patch release instead.

Anyone with write access can read the AUR key: a `workflow_dispatch` on a
branch runs that branch's `release.yml` with the repo's secrets. Keep write
access to people and sessions you would hand the AUR account to.

## License

Contributions are accepted under the GNU General Public License v3.0 or later.
See [LICENSE](LICENSE).
