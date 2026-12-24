#!/bin/bash
# Full smoke test of the AppImage inside a foreign distro container.
# Usage: docker run -v <repo>:/repo:ro -v <appimage>:/app/sb.AppImage:ro <image> bash /repo/packaging/appimage/container-verify.sh
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends \
  ffmpeg xvfb xauth python3 \
  libxkbcommon-x11-0 libx11-6 libxcb1 libxext6 libxrender1 libxfixes3 \
  libxi6 libxcursor1 libxrandr2 libgl1 libegl1 libgl1-mesa-dri libglx-mesa0 \
  >/dev/null 2>&1
echo "glibc: $(ldd --version | head -1)"
echo "gstreamer installed: $(dpkg -l | grep -c gstreamer || true) packages"
/repo/packaging/appimage/verify-appimage.sh /app/sb.AppImage
