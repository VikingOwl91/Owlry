# Owlry build and release automation.
#
# v2 collapsed the workspace from 5 crates to 1 and shipped a single AUR
# package. The multi-crate / multi-package machinery has been removed.

default:
    @just --list

# === Build ===

build:
    cargo build --workspace

# Release build with the AUR feature set (every optional provider compiled in).
release:
    cargo build --workspace --release --features full

# Release build with only the minimal default features.
release-minimal:
    cargo build --workspace --release

# === Run ===

# Launch the UI (auto mode, default features).
run *ARGS:
    cargo run -p owlry -- {{ARGS}}

# Run the daemon in the foreground (alias: `cargo run -- -d`).
run-daemon *ARGS:
    cargo run -p owlry -- -d {{ARGS}}

# Run with dev-logging feature enabled (verbose debug output).
run-debug *ARGS:
    cargo run -p owlry --features dev-logging -- {{ARGS}}

# === Quality ===

# Run the full test matrix used in CI.
test:
    bash scripts/test-aur-install-hook
    cargo test --locked --workspace --no-default-features
    cargo test --locked --workspace --all-features

# cargo check + strict clippy across the feature axes: nothing, the GTK
# client alone, the owlkit client alone, everything.
check:
    cargo check --locked --workspace --no-default-features
    cargo check --locked --workspace --no-default-features --features gtk-ui
    cargo check --locked --workspace --no-default-features --features owlkit-ui
    cargo check --locked --workspace --all-features
    cargo clippy --locked --workspace --all-targets --no-default-features -- -D warnings
    cargo clippy --locked --workspace --all-targets --no-default-features --features gtk-ui -- -D warnings
    cargo clippy --locked --workspace --all-targets --no-default-features --features owlkit-ui -- -D warnings
    cargo clippy --locked --workspace --all-targets --all-features -- -D warnings

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all --check

# Fail on vulnerabilities and informational security warnings such as unsound crates.
audit:
    cargo audit --deny warnings

# Complete local/CI quality gate.
verify: fmt-check check test audit

clean:
    cargo clean

# === Docs ===

# Draw docs/themes.png (not committed): the owlkit client in every theme owlkit ships.
themes:
    cargo test --features owlkit-ui --lib ui_owlkit::sheet -- --ignored

# === Install (local dev) ===

install-local:
    #!/usr/bin/env bash
    set -euo pipefail

    echo "Building release with --features full..."
    cargo build -p owlry --release --features full

    echo "Installing binary..."
    sudo install -Dm755 target/release/owlry /usr/bin/owlry

    echo "Installing systemd user units..."
    sudo install -Dm644 systemd/owlry.service /usr/lib/systemd/user/owlry.service
    sudo install -Dm644 systemd/owlry.socket  /usr/lib/systemd/user/owlry.socket

    echo "Installing man page..."
    sudo install -Dm644 data/owlry.1 /usr/share/man/man1/owlry.1

    echo
    echo "Done. Start daemon: systemctl --user enable --now owlry.service"

# === Version Management ===

# Print the current owlry version.
version:
    @grep '^version' crates/owlry/Cargo.toml | head -1 | sed 's/.*"\(.*\)"/\1/'

# Bump the owlry version (crate, lock, man page, PKGBUILD pkgver) and commit; run it on a release branch.
bump new_version:
    #!/usr/bin/env bash
    set -euo pipefail
    toml="crates/owlry/Cargo.toml"
    old=$(grep '^version' "$toml" | head -1 | sed 's/.*"\(.*\)"/\1/')
    if [ "$old" = "{{new_version}}" ]; then
        echo "owlry already at {{new_version}}"
        exit 0
    fi
    echo "Bumping owlry from $old to {{new_version}}"
    sed -i 's/^version = ".*"/version = "{{new_version}}"/' "$toml"
    # Keep the man page .TH header in lockstep with the crate version (date + version).
    man="data/owlry.1"
    sed -i "s|^\.TH OWLRY .*|.TH OWLRY 1 \"$(date +%F)\" \"owlry {{new_version}}\" \"User Commands\"|" "$man"
    # The AUR recipe carries the version too; the release workflow checks it.
    sed -i 's/^pkgver=.*/pkgver={{new_version}}/' aur/owlry/PKGBUILD
    cargo check -p owlry
    git add "$toml" Cargo.lock "$man" aur/owlry/PKGBUILD
    git commit -m "chore(owlry): bump version to {{new_version}}"

# === Testing ===

# Quick local PKGBUILD build (no chroot, uses host deps).
aur-test-pkg:
    #!/usr/bin/env bash
    set -euo pipefail
    cd aur/owlry
    echo "Testing PKGBUILD via makepkg -sf..."
    makepkg -sf
    echo "Package built successfully."
    ls -lh *.pkg.tar.zst

# Build aur/owlry/ from the local working tree inside a clean extra chroot.
# Patches the PKGBUILD source line to a working-tree tarball; restores on exit.
#
# Requires sudo (extra-x86_64-build runs as root). See scripts/aur-local-test
# for the full implementation.
aur-local-test *args="owlry":
    #!/usr/bin/env bash
    set -euo pipefail
    ts=$(date +%Y%m%d-%H%M%S)
    outfile="build-logs/aur-test-$ts.log"
    mkdir -p build-logs
    scripts/aur-local-test {{args}} 2>&1 | tee "$outfile"
    echo "⌁ Output saved to $outfile"
