# What sandboxes run unless `sandbox.image` says otherwise.
FROM docker.io/library/python:3.14-trixie
RUN apt-get update \
 && apt-get upgrade -y \
 && apt-get install -y --no-install-recommends chromium fonts-liberation fonts-noto-color-emoji fonts-noto-cjk nodejs npm ripgrep \
 && rm -rf /var/lib/apt/lists/*
