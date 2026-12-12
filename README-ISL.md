# ISL - Insider Minecraft Launcher (phase 0 + 1)

Base: https://github.com/modrinth/code at commit dabab6e (2026-12-10).

## How to push this

Option A - copy the files over a clone (simplest)

    git clone https://github.com/modrinth/code isl
    cd isl
    git checkout dabab6e
    # unzip this archive on top of the clone (overwrite when asked)
    git remote set-url origin <YOUR-REPO-URL>
    git add -A && git commit -m "ISL: Slint UI" && git push -u origin HEAD:main

Option B - apply the patch

    git checkout dabab6e
    git am isl-phase-0-1.patch

The overlay replaces these existing files: Cargo.toml, Cargo.lock and a few files
in packages/app-lib. If your base is newer than dabab6e use Option B so Git can
merge instead of overwrite.

## Build locally

    cp packages/app-lib/.env.prod packages/app-lib/.env
    export SQLX_OFFLINE=true          # PowerShell: $env:SQLX_OFFLINE="true"
    cargo run -p isl                  # never use --workspace

Needs Rust 1.95.0 (pinned by rust-toolchain.toml) and a JDK 17 (Gradle jars).
On Linux install: pkg-config libfontconfig1-dev libxkbcommon-dev
libxkbcommon-x11-dev libwayland-dev libx11-dev libxcb1-dev libgl1-mesa-dev libssl-dev

## Release

Pushing to main runs .github/workflows/isl-release.yml, which builds Windows and
Linux and publishes a GitHub Release tagged vYY.MM.DD.N (N = releases that day,
Vietnam time). In the repo settings, Actions must be allowed to create releases
(Settings > Actions > General > Workflow permissions > Read and write).
