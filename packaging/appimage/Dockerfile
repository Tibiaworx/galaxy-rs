# Builds the release AppImage on Ubuntu 22.04 (glibc 2.35), so it runs on
# older and other distros too (SteamOS included). An AppImage only runs
# where glibc is at least as new as the one it was built against.
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential ca-certificates curl wget file pkg-config xdg-utils xz-utils \
        libwebkit2gtk-4.1-dev libxdo-dev libssl-dev libayatana-appindicator3-dev librsvg2-dev libudev-dev \
    && rm -rf /var/lib/apt/lists/*

# Node (Tauri CLI) and Rust.
ARG NODE_VERSION=22.11.0
RUN curl -fsSL "https://nodejs.org/dist/v${NODE_VERSION}/node-v${NODE_VERSION}-linux-x64.tar.xz" \
        | tar -xJ -C /usr/local --strip-components=1
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
ENV PATH=/root/.cargo/bin:$PATH

# linuxdeploy is itself an AppImage; there's no FUSE in the container.
ENV APPIMAGE_EXTRACT_AND_RUN=1
