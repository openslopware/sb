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
#   WITH_LIBAV=1 make appimage-docker     # also bundle libav for m4a decoding
ARG UBUNTU_VERSION=24.04
FROM ubuntu:${UBUNTU_VERSION}

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config curl ca-certificates patchelf file \
      libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
      `# PipeWire client headers + pkg-config files, probed by libspa-sys/pipewire-sys` \
      libpipewire-0.3-dev libspa-0.2-dev \
      `# libclang: pipewire-sys/libspa-sys generate bindings with bindgen at build time` \
      libclang-dev \
      gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad \
      gstreamer1.0-alsa gstreamer1.0-pipewire gstreamer1.0-pulseaudio \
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
ARG WITH_LIBAV=0
ARG UBUNTU_VERSION
# Recorded in the artifact filename so builds of different baselines never collide.
ENV VCS_REF=${VCS_REF} WITH_LIBAV=${WITH_LIBAV} APPIMAGE_BASELINE=ubuntu${UBUNTU_VERSION}

# Separate layers so a packaging-only change does not recompile Rust.
RUN cargo build --release -p samplebrowser

# Packs the AppDir into an AppImage and smoke-tests it under Xvfb, so a broken
# bundle fails the image build. The cargo build above makes this step's own
# `cargo build` a no-op.
RUN make appimage
