# Build the distributable AppImage on a chosen Ubuntu baseline. An AppImage
# requires glibc only up to the version of the machine it is built on, so the
# baseline chooses the user base: older baseline, wider compatibility.
#   24.04 = glibc 2.39 (default)   26.04 = glibc 2.43
# 22.04 (glibc 2.35) can no longer build: libspa 0.10 needs SPA headers with
# spa_video_info_raw.flags, which 22.04's PipeWire 0.3.48 headers lack.
# `make appimage` on Arch instead produces a binary needing glibc 2.44.
#
#   make appimage-docker                   # Ubuntu 24.04
#   make appimage-docker UBUNTU=26.04      # Ubuntu 26.04
ARG UBUNTU_VERSION=24.04
FROM ubuntu:${UBUNTU_VERSION}

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config curl ca-certificates patchelf file \
      `# PipeWire client headers + pkg-config files, probed by libspa-sys/pipewire-sys` \
      libpipewire-0.3-dev libspa-0.2-dev \
      `# pipewire-bin ships /usr/share/pipewire/client.conf; without it` \
      `# pw_context_new fails outright, so the smoke test's live-input adapter` \
      `# would log a warning. Context creation must succeed as on a real machine;` \
      `# the daemon itself is never started.` \
      pipewire-bin \
      `# libclang: pipewire-sys/libspa-sys generate bindings with bindgen at build time` \
      libclang-dev \
      ffmpeg xvfb xauth python3 \
      `# X/GL client libraries, only so the smoke test can open a window under Xvfb` \
      libxkbcommon-x11-0 libx11-6 libxcb1 libxext6 libxrender1 libxfixes3 \
      libxi6 libxcursor1 libxrandr2 libgl1 libegl1 libgl1-mesa-dri libglx-mesa0 \
    && rm -rf /var/lib/apt/lists/*

# The toolchain pinned in rust-toolchain.toml. rustup and rustc 1.100 run fine on
# glibc 2.35; the components the toolchain file asks for are fetched on first use.
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --profile minimal --default-toolchain 1.100
ENV PATH="/root/.cargo/bin:${PATH}"

WORKDIR /build
COPY . .

ARG VCS_REF=unknown
ARG UBUNTU_VERSION
# Recorded in the artifact filename so builds of different baselines never collide.
ENV VCS_REF=${VCS_REF} APPIMAGE_BASELINE=ubuntu${UBUNTU_VERSION}

# Separate layers so a packaging-only change does not recompile Rust.
RUN cargo build --release -p samplebrowser

# Packs the AppDir into an AppImage and smoke-tests it under Xvfb, so a broken
# bundle fails the image build. `make appimage` rebuilds with the fake-output
# feature the smoke test needs; the layer above keeps that incremental.
RUN make appimage
