FROM ubuntu:22.04
ENV FERRON_MAX_GLIBC=2.35 CXX=clang++
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    build-essential binutils ca-certificates clang cmake curl dpkg-dev git \
    libasound2-dev libclang-dev libfontconfig-dev libgit2-dev libglib2.0-dev \
    libsqlite3-dev libssl-dev libva-dev libvulkan1 libwayland-dev libx11-xcb-dev \
    libxkbcommon-x11-dev libzstd-dev lld llvm mesa-vulkan-drivers patchelf \
    pkg-config protobuf-compiler python3 squashfs-tools xauth xdotool xvfb \
    && rm -rf /var/lib/apt/lists/*
ENV PATH="/rust/bin:/tools:/usr/bin:/bin" HOME=/work CARGO_HOME=/work/cache
WORKDIR /work
