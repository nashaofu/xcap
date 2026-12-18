FROM mcr.microsoft.com/devcontainers/rust:2-trixie

USER root
RUN apt-get update \
  && apt-get install -y --no-install-recommends \
    libclang-dev \
    libdbus-1-dev \
    libegl-dev \
    libpipewire-0.3-dev \
    libwayland-dev \
    libxcb1-dev \
    libxrandr-dev \
    pkg-config \
    x11-utils \
    xterm \
  && rm -rf /var/lib/apt/lists/*
