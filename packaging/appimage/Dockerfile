# Build the distributable AppImage on Ubuntu 22.04 (glibc 2.35), the oldest
# baseline we support. An AppImage requires glibc only up to the version of the
# machine it is built on, so building here is what lets the artifact run on older
# distros; `make appimage` on Arch instead produces a binary needing glibc 2.44.
#
#   make appimage-docker                 # build, pack, smoke-test, copy artifact out
#   WITH_LIBAV=1 make appimage-docker    # also bundle libav for m4a decoding
FROM ubuntu:22.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential pkg-config curl ca-certificates patchelf file \
      libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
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
ENV VCS_REF=${VCS_REF} WITH_LIBAV=${WITH_LIBAV}

# Separate layers so a packaging-only change does not recompile Rust.
RUN cargo build --release -p samplebrowser

# Packs the AppDir into an AppImage and smoke-tests it under Xvfb, so a broken
# bundle fails the image build. The cargo build above makes this step's own
# `cargo build` a no-op.
RUN make appimage
