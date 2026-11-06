#!/bin/sh
# Build the release AppImage in an Ubuntu 22.04 container (see
# packaging/appimage/Dockerfile). Needs Docker; run with sudo if your user
# isn't in the docker group. Output: target/jammy/release/bundle/appimage/.
set -eu

repo=$(cd "$(dirname "$0")/.." && pwd)
# Files the container writes are given back to whoever ran this.
owner="${SUDO_UID:-$(id -u)}:${SUDO_GID:-$(id -g)}"

docker build -t galaxy-rs-appimage "$repo/packaging/appimage"
docker run --rm \
    -v "$repo":/src \
    -v galaxy-rs-cargo-registry:/root/.cargo/registry \
    -e CARGO_TARGET_DIR=/src/target/jammy \
    -w /src/app \
    galaxy-rs-appimage \
    sh -c "npm install --no-audit --no-fund && npx tauri build --bundles appimage; status=\$?; chown -R $owner /src/target/jammy /src/app/node_modules; exit \$status"

ls -l "$repo"/target/jammy/release/bundle/appimage/*.AppImage
