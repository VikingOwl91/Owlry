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

# cargo check + strict clippy across both feature axes.
check:
    cargo check --locked --workspace --no-default-features
    cargo check --locked --workspace --all-features
    cargo clippy --locked --workspace --all-targets --no-default-features -- -D warnings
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

# Bump the owlry version, update Cargo.lock, commit.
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
    git add "$toml" Cargo.lock "$man"
    just aur-stage
    git commit -m "chore(owlry): bump version to {{new_version}}"

# === Tagging ===

# Tag the current owlry version as v<version>. The release workflow builds and
# publishes from the tag, and the package installs docs/releases/<version>.md,
# so the notes (and changelog entry) must be committed before tagging.
tag:
    #!/usr/bin/env bash
    set -euo pipefail
    ver=$(just version)
    tag="v$ver"
    git cat-file -e "HEAD:docs/releases/$ver.md" 2>/dev/null || { echo "docs/releases/$ver.md is not committed: commit the release notes before tagging"; exit 1; }
    git show HEAD:CHANGELOG.md | grep -q "^## $ver " || { echo "CHANGELOG.md has no committed entry for $ver"; exit 1; }
    if git rev-parse "$tag" >/dev/null 2>&1; then
        echo "Tag $tag already exists"
        exit 0
    fi
    git tag -a "$tag" -m "owlry $ver"
    echo "Created tag $tag"

# Push all local tags upstream.
push-tags:
    git push --tags

# === AUR ===
#
# Only one AUR package after the v2 collapse: aur/owlry/. It holds the recipe
# the release workflow pushes to the AUR (.gitea/workflows/release.yml). A local
# embedded .git there may still point at aur.archlinux.org; see aur-stage.

# Stage AUR files into the main repo index, working around the embedded .git
# that would otherwise make git treat aur/owlry/ as an embedded repo.
aur-stage:
    #!/usr/bin/env bash
    set -euo pipefail
    dir="aur/owlry"
    files=("$dir/PKGBUILD")
    for f in "$dir"/*.install; do
        [ -f "$f" ] && files+=("$f")
    done
    if [ -d "$dir/.git" ]; then
        mv "$dir/.git" "$dir/.git.bak"
        git add "${files[@]}"
        mv "$dir/.git.bak" "$dir/.git"
    else
        git add "${files[@]}"
    fi

# Show the current AUR PKGBUILD version.
aur-status:
    #!/usr/bin/env bash
    set -euo pipefail
    dir="aur/owlry"
    ver=$(grep '^pkgver=' "$dir/PKGBUILD" | sed 's/pkgver=//')
    rel=$(grep '^pkgrel=' "$dir/PKGBUILD" | sed 's/pkgrel=//')
    if [ -d "$dir/.git" ]; then
        printf "  ✓ owlry  %s-%s\n" "$ver" "$rel"
    else
        printf "  ✗ owlry  %s-%s  (no embedded AUR .git — clone first)\n" "$ver" "$rel"
    fi

# Stage + commit PKGBUILD/.SRCINFO/.install changes into the main repo.
aur-commit msg="chore(aur): update PKGBUILD":
    #!/usr/bin/env bash
    set -euo pipefail
    just aur-stage
    git diff --cached --quiet && { echo "No AUR changes to commit"; exit 0; }
    git commit -m "{{msg}}"

# === Release Workflow ===

# Release: bump, tag and push. CI does the rest: the v<version> tag starts
# .gitea/workflows/release.yml (gate, source tarball, Gitea release, AUR bump).
# Commit docs/releases/<version>.md and the CHANGELOG entry before running this:
# the tag has to contain them, and `just tag` refuses without them.
release-owlry new_version:
    #!/usr/bin/env bash
    set -euo pipefail
    just bump {{new_version}}
    just tag
    git push
    just push-tags
    echo
    echo "v{{new_version}} pushed; the release workflow publishes it and bumps the AUR."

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
