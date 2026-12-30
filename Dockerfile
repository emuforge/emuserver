# syntax=docker/dockerfile:1

# emuserver's image, built from its sources: tools/image.sh builds it, with forge and frontend beside
# emuserver as the build contexts `forge` and `frontend`. Selkies comes from its own repository at the
# commit session/Cargo.toml pins. BASE is the linuxserver Ubuntu image's tag for the processor:
# `resolute` or `arm64v8-resolute`.
ARG BASE=resolute

# The build: on the same Ubuntu as the image, so that what it links is what the image has.
FROM ghcr.io/linuxserver/baseimage-ubuntu:${BASE} AS build
ARG VERSION
ARG TARGETARCH
ENV CARGO_HOME=/usr/local/cargo \
    RUSTUP_HOME=/usr/local/rustup \
    PATH=/usr/local/cargo/bin:$PATH
RUN \
  apt-get update && \
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    binaryen \
    build-essential \
    ca-certificates \
    clang \
    cmake \
    curl \
    git \
    libasound2-dev \
    libclang-dev \
    libdav1d-dev \
    libde265-dev \
    libdrm-dev \
    libgbm-dev \
    libinput-dev \
    libopus-dev \
    libpixman-1-dev \
    libpulse-dev \
    libsvtav1enc-dev \
    libudev-dev \
    libva-dev \
    libvpx-dev \
    libx264-dev \
    libx265-dev \
    libxkbcommon-dev \
    nasm \
    pkg-config \
    python3 && \
  curl -fsSL https://sh.rustup.rs | \
    sh -s -- -y --no-modify-path --profile minimal --default-toolchain stable --target wasm32-unknown-unknown
COPY --from=forge . /src/forge
COPY --from=frontend . /src/frontend
COPY . /src/emuserver
WORKDIR /src/emuserver
RUN \
  --mount=type=cache,target=/usr/local/cargo/registry \
  --mount=type=cache,target=/usr/local/cargo/git \
  --mount=type=cache,target=/src/emuserver/target \
  --mount=type=cache,target=/src/emuserver/session/target \
  --mount=type=cache,target=/src/forge/target \
  tools/package.sh "${VERSION}" && \
  mkdir -p /out && \
  cp dist/*.tar.gz /out/ && \
  tar -C /out -xzf dist/*.tar.gz && \
  tools/runtime-packages.sh /out/emuserver > /out/packages.txt && \
  cat /out/packages.txt

# Built-in CGNAT breakout helpers (Cloudflare Tunnel + Tailscale), installed as multi-arch static binaries.
RUN \
  mkdir -p /out/bin /tmp/tailscale && \
  curl -fsSL "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-${TARGETARCH}" \
    -o /out/bin/cloudflared && \
  chmod 755 /out/bin/cloudflared && \
  TS_FILE="$(curl -fsSL 'https://pkgs.tailscale.com/stable/?mode=json' | python3 -c "import json,sys; print(json.load(sys.stdin)['Tarballs']['${TARGETARCH}'])")" && \
  curl -fsSL "https://pkgs.tailscale.com/stable/${TS_FILE}" -o /tmp/tailscale.tgz && \
  curl -fsSL "https://pkgs.tailscale.com/stable/${TS_FILE}.sha256" -o /tmp/tailscale.tgz.sha256 && \
  echo "$(cat /tmp/tailscale.tgz.sha256)  /tmp/tailscale.tgz" | sha256sum -c - && \
  tar -C /tmp/tailscale --strip-components=1 -xzf /tmp/tailscale.tgz && \
  cp /tmp/tailscale/tailscale /tmp/tailscale/tailscaled /out/bin/ && \
  chmod 755 /out/bin/tailscale /out/bin/tailscaled && \
  rm -rf /tmp/tailscale /tmp/tailscale.tgz /tmp/tailscale.tgz.sha256

# The release's archive alone, for tools/image.sh --dist.
FROM scratch AS dist
COPY --from=build /out/*.tar.gz /

FROM ghcr.io/linuxserver/baseimage-ubuntu:${BASE}

# set version label
ARG BUILD_DATE
ARG VERSION
ARG TARGETARCH
LABEL build_version="emuserver version:- ${VERSION} Build-date:- ${BUILD_DATE}"
LABEL maintainer="thelamer"
LABEL org.opencontainers.image.source="https://github.com/emuforge/emuserver"
LABEL org.opencontainers.image.licenses="MPL-2.0"

# environment settings
ENV HOME="/config" \
    ATTACHED_DEVICES_PERMS="/dev/dri -type c" \
    NVIDIA_DRIVER_CAPABILITIES="all" \
    __GL_SYNC_TO_VBLANK="0" \
    EMUSERVER_BIND="0.0.0.0:8000" \
    EMUSERVER_HTTPS_BIND="0.0.0.0:8443" \
    EMUSERVER_CERT="/config/ssl/cert.pem" \
    EMUSERVER_KEY="/config/ssl/cert.key" \
    EMUSERVER_CORES_DIR="/config/own-cores" \
    EMUSERVER_DATA_DIR="/config" \
    EMUSERVER_ROMS_DIR="/roms" \
    EMUSERVER_WEB_DIR="/app/emuserver/web" \
    EMUSERVER_SESSION_BIN="/app/emuserver/emuserver-session"

# What the programs link and open (tools/runtime-packages.sh), and the GPU's drivers: VA-API and
# Vulkan for Intel (both iHD and legacy i965 shaders) and AMD, Mesa DRI/GLES2/Gallium and EGL on
# GBM for headless GPU scaling and NVIDIA, libx11/libxext for NVIDIA's Vulkan ICD, vainfo for
# init-video's legacy Intel i965 detection, and V4L2 / ARM64 SBC video drivers (best-effort).
COPY --from=build /out/packages.txt /tmp/packages.txt
RUN \
  apt-get update && \
  if [ "${TARGETARCH}" = "amd64" ]; then \
    drivers="i965-va-driver-shaders intel-media-va-driver-non-free"; \
  fi && \
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    $(cat /tmp/packages.txt) \
    ${drivers:-} \
    ca-certificates \
    libegl-mesa0 \
    libegl1 \
    libgbm1 \
    libgl1-mesa-dri \
    libgles2 \
    libnvidia-egl-gbm1 \
    libvulkan1 \
    libx11-6 \
    libxext6 \
    mesa-libgallium \
    mesa-va-drivers \
    mesa-vulkan-drivers \
    vainfo && \
  optional_drivers="v4l-utils libv4l-0t64 libv4l-0 libv4lconvert0t64 libv4lconvert0 mesa-vdpau-drivers"; \
  if [ "${TARGETARCH}" = "arm64" ]; then \
    optional_drivers="${optional_drivers} libdrm-freedreno1 libdrm-etnaviv1 libdrm-tegra0 libdrm-exynos1 libdrm-nouveau2 libdrm-amdgpu1 libdrm-radeon1 librockchip-mpp1 librga2"; \
  fi; \
  avail=""; \
  for pkg in ${optional_drivers}; do \
    if apt-cache show "${pkg}" > /dev/null 2>&1; then \
      avail="${avail} ${pkg}"; \
    fi; \
  done; \
  if [ -n "${avail}" ]; then \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ${avail} || \
      for pkg in ${avail}; do \
        DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends "${pkg}" || true; \
      done; \
  fi && \
  apt-get clean && \
  rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/*

COPY --from=build /out/emuserver /app/emuserver
COPY --from=build /out/bin/ /usr/local/bin/

# add local files
COPY root/ /

# ports and volumes: 8000 has no https, and is for a reverse proxy beside it;
# publish 8443/udp alongside 8443/tcp when EMUSERVER_WEBTRANSPORT=true.
EXPOSE 8443/tcp 8443/udp

VOLUME /config
