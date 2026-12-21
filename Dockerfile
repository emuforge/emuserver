# syntax=docker/dockerfile:1

FROM ghcr.io/linuxserver/baseimage-ubuntu:resolute

# set version label
ARG BUILD_DATE
ARG VERSION
LABEL build_version="emuserver version:- ${VERSION} Build-date:- ${BUILD_DATE}"
LABEL maintainer="thelamer"
LABEL org.opencontainers.image.source="https://github.com/emuforge/emuserver"
LABEL org.opencontainers.image.licenses="MPL-2.0"

# environment settings
ENV HOME="/config" \
    ATTACHED_DEVICES_PERMS="/dev/dri -type c" \
    NVIDIA_DRIVER_CAPABILITIES="all" \
    EMUSERVER_BIND="0.0.0.0:8000" \
    EMUSERVER_HTTPS_BIND="0.0.0.0:8443" \
    EMUSERVER_CERT="/config/ssl/cert.pem" \
    EMUSERVER_KEY="/config/ssl/cert.key" \
    EMUSERVER_CORES_DIR="/config/own-cores" \
    EMUSERVER_DATA_DIR="/config" \
    EMUSERVER_ROMS_DIR="/roms" \
    EMUSERVER_WEB_DIR="/app/emuserver/web" \
    EMUSERVER_SELKIES_WEB_DIR="/app/emuserver/selkies-web" \
    EMUSERVER_SESSION_BIN="/app/emuserver/emuserver-session"

# GPU (Vulkan/VA-API/EGL/GBM) and software codec runtime libraries for emuserver-session,
# matching linuxserver/docker-baseimage-selkies so mounted /dev/dri or NVIDIA GPUs work zero-copy
# while CPU x264/VP9/AV1 fallback remains available on GPU-less hosts.
RUN \
  apt-get update && \
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    i965-va-driver-shaders \
    intel-media-va-driver-non-free \
    libdav1d7 \
    libde265-0 \
    libdrm2 \
    libegl-mesa0 \
    libegl1 \
    libgbm1 \
    libnvidia-egl-gbm1 \
    libopus0 \
    libpulse0 \
    libsvtav1enc2 \
    libva-drm2 \
    libva2 \
    libvpx9 \
    libvulkan1 \
    libx264-164 \
    libx265-215 \
    mesa-va-drivers \
    mesa-vulkan-drivers && \
  apt-get clean && \
  rm -rf /var/lib/apt/lists/* /tmp/* /var/tmp/*

# add the release, which tools/package.sh makes: ADD unpacks it
ADD dist/emuserver-x86_64-linux.tar.gz /app/

# add local files
COPY root/ /

# ports and volumes: 8000 has no https, and is for a reverse proxy beside it
EXPOSE 8443

VOLUME /config
