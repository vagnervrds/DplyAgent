#!/usr/bin/env bash
# DplyAgent — Non-interactive Remote Build Helper for Linux & macOS (invoked via DplyAgent SSH)
set -euo pipefail

export PATH="$HOME/.cargo/bin:/usr/local/bin:/opt/homebrew/bin:$PATH"

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_JSON="$ROOT_DIR/build.json"
DIST_DIR="$ROOT_DIR/dist"
ICON_PNG="$ROOT_DIR/assets/icon.png"

if [ $# -ge 1 ] && [ -n "$1" ]; then
  OS_TAG="$1"
else
  OS_NAME="$(uname -s | tr '[:upper:]' '[:lower:]')"
  case "$OS_NAME" in
    darwin*) OS_TAG="macos" ;;
    linux*)  OS_TAG="linux" ;;
    *)       OS_TAG="$OS_NAME" ;;
  esac
fi

cd "$ROOT_DIR"

if [ ! -f "$ROOT_DIR/Cargo.toml" ]; then
  echo "Erro: Cargo.toml nao encontrado em $ROOT_DIR" >&2
  exit 1
fi

if [ ! -f "$ICON_PNG" ]; then
  echo "Erro: icone da aplicacao nao encontrado em $ICON_PNG" >&2
  exit 1
fi

if [ ! -f "$BUILD_JSON" ]; then
  printf '{\n  "build": 0,\n  "last_build_at": "dev"\n}\n' > "$BUILD_JSON"
fi

BUILD_NUM="$(grep -oE '"build":[[:space:]]*[0-9]+' "$BUILD_JSON" | grep -oE '[0-9]+' | head -n 1 || echo 0)"
echo ""
echo "=== [Remote ${OS_TAG}] Compilando DplyAgent Build #${BUILD_NUM} ==="

ensure_rust_toolchain() {
  if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
    echo "-> Rust nao encontrado em ${OS_TAG}. Instalando rustup (user-space, sem sudo)..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
    export PATH="$HOME/.cargo/bin:$PATH"
  fi

  local ver_str major minor
  ver_str="$(rustc --version | awk '{print $2}')"
  major="$(echo "$ver_str" | cut -d. -f1)"
  minor="$(echo "$ver_str" | cut -d. -f2)"
  if [ "${major:-0}" -eq 1 ] && [ "${minor:-0}" -lt 85 ]; then
    echo "-> Atualizando Rust ($ver_str -> stable >= 1.85 para edition 2024)..."
    rustup update stable
  fi

  echo "-> Toolchain ativa: $(rustc --version) | $(cargo --version)"
}

has_linux_native_deps() {
  command -v cc >/dev/null 2>&1 &&
    command -v pkg-config >/dev/null 2>&1 &&
    pkg-config --exists dbus-1 xcb-render xcb-shape xcb-xfixes xkbcommon
}

build_linux_with_docker() {
  local image_tag="dplyagent-linux-builder:bookworm"
  if ! docker image inspect "$image_tag" >/dev/null 2>&1; then
    echo "-> Preparando imagem Docker de build '$image_tag' (primeira execucao)..."
    docker build -t "$image_tag" - <<'DOCKERFILE'
FROM rust:1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libdbus-1-dev \
    libxcb-render0-dev \
    libxcb-shape0-dev \
    libxcb-xfixes0-dev \
    libxkbcommon-dev \
    libssl-dev \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*
DOCKERFILE
  fi

  local cargo_cache="$HOME/.cache/dplyagent-cargo"
  mkdir -p "$cargo_cache/registry" "$cargo_cache/git" "$ROOT_DIR/target-linux" "$DIST_DIR"

  echo "-> Compilando dentro do container '$image_tag' (cache persistente habilitado)..."
  docker run --rm \
    --user "$(id -u):$(id -g)" \
    -e HOME=/tmp \
    -e CARGO_TARGET_DIR=/work/target-linux \
    -v "$ROOT_DIR:/work" \
    -v "$cargo_cache/registry:/usr/local/cargo/registry" \
    -v "$cargo_cache/git:/usr/local/cargo/git" \
    -w /work \
    "$image_tag" \
    cargo build --release

  cp "$ROOT_DIR/target-linux/release/dply" "$DIST_DIR/dply_linux"
}

mkdir -p "$DIST_DIR"
OUT_BIN="$DIST_DIR/dply_${OS_TAG}"

case "$OS_TAG" in
  macos)
    ensure_rust_toolchain
    cargo build --release
    cp "$ROOT_DIR/target/release/dply" "$OUT_BIN"
    rm -f "$DIST_DIR/dply" "$DIST_DIR"/dply_macos_b* "$DIST_DIR/dply_mac" "$DIST_DIR"/dply_mac_b*
    ;;
  linux)
    if has_linux_native_deps; then
      echo "-> Dependencias nativas detectadas no Linux. Compilando nativamente..."
      ensure_rust_toolchain
      cargo build --release
      cp "$ROOT_DIR/target/release/dply" "$OUT_BIN"
    elif command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then
      echo "-> Headers -dev ausentes no host Linux; usando builder Docker sem sudo..."
      build_linux_with_docker
    else
      echo "Erro: dependencias nativas ausentes (pkg-config, libdbus-1-dev, libxcb-render0-dev, libxcb-shape0-dev, libxcb-xfixes0-dev, libxkbcommon-dev, libssl-dev) e Docker indisponivel." >&2
      exit 1
    fi
    rm -f "$DIST_DIR/dply" "$DIST_DIR"/dply_linux_b*
    ;;
  *)
    echo "Erro: OS_TAG desconhecido: $OS_TAG" >&2
    exit 1
    ;;
esac

chmod +x "$OUT_BIN"
echo "-> Binario gerado com sucesso:"
ls -lh "$OUT_BIN"
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "$OUT_BIN"
elif command -v shasum >/dev/null 2>&1; then
  shasum -a 256 "$OUT_BIN"
fi
