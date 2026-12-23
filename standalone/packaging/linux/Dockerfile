# Bonewrite Linux build environment (spec §12: build in an older-glibc
# container for broad distro compatibility). Ubuntu 20.04 = glibc 2.31.
# Used by scripts/linux_docker.ps1 and the CI workflow; the source tree is
# mounted at /src (read-only) and the Linux target dir lives in a volume.
FROM ubuntu:20.04

ARG RUST_VERSION=1.99.1
ENV DEBIAN_FRONTEND=noninteractive \
    RUSTUP_HOME=/opt/rustup \
    CARGO_HOME=/opt/cargo \
    PATH=/opt/cargo/bin:$PATH

# Build tools; X11/Wayland/xkb/Vulkan development files for winit/wgpu;
# Mesa (llvmpipe/lavapipe) so GPU tests can run without a GPU; dpkg-dev,
# file and desktop-file-utils for packaging; zstd/xz for archives.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates curl git build-essential pkg-config \
        libx11-dev libxcursor-dev libxrandr-dev libxi-dev libx11-xcb-dev \
        libxkbcommon-dev libxkbcommon-x11-0 libwayland-dev libgl1-mesa-dev libegl1-mesa-dev \
        libvulkan1 mesa-vulkan-drivers libgl1-mesa-dri \
        libgtk-3-dev \
        dpkg-dev fakeroot file desktop-file-utils appstream xz-utils zstd \
    && rm -rf /var/lib/apt/lists/*

RUN curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain ${RUST_VERSION} --component clippy \
    && rustup target add wasm32-unknown-unknown \
    && chmod -R a+rwX /opt/cargo /opt/rustup

WORKDIR /src
