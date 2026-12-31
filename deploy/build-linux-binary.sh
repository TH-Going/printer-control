#!/usr/bin/env bash
set -euo pipefail

# 在本地 Linux（或任意安装 Docker 的机器）上使用临时官方 Rust 容器编译纯静态单二进制
# 运行时完全不需要 Docker，也不需要宿主机安装 Rust

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_BIN="${ROOT_DIR}/deploy/printer-relay-server-linux-x86_64"

echo "[1/2] Building static musl binary via temporary rust:alpine container..."
docker run --rm \
  -v "${ROOT_DIR}:/src" \
  -w /src \
  rust:1.85-alpine \
  sh -c "apk add --no-cache musl-dev && cargo build --release -p relay-server"

cp -f "${ROOT_DIR}/target/release/printer-relay-server" "${OUT_BIN}"
chmod +x "${OUT_BIN}"

echo "[2/2] Done: ${OUT_BIN}"
ls -lh "${OUT_BIN}"
