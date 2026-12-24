#!/usr/bin/env bash
# DplyAgent — Build Script for Linux & macOS
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_JSON="$ROOT_DIR/build.json"
DIST_DIR="$ROOT_DIR/dist"
ICON_PNG="$ROOT_DIR/assets/icon.png"

OS_NAME="$(uname -s | tr '[:upper:]' '[:lower:]')"
case "$OS_NAME" in
  darwin*) OS_TAG="macos" ;;
  linux*)  OS_TAG="linux" ;;
  *)       OS_TAG="$OS_NAME" ;;
esac

get_next_build_number() {
  if [ ! -f "$BUILD_JSON" ]; then
    printf '{\n  "build": 0,\n  "last_build_at": "dev"\n}\n' > "$BUILD_JSON"
  fi
  local current
  current="$(grep -oE '"build":[[:space:]]*[0-9]+' "$BUILD_JSON" | grep -oE '[0-9]+' | head -n 1 || echo 0)"
  local next=$((current + 1))
  local stamp
  stamp="$(date +"%Y-%m-%d_%H-%M-%S-000")"
  printf '{\n  "build": %d,\n  "last_build_at": "%s"\n}\n' "$next" "$stamp" > "$BUILD_JSON"
  echo "$next"
}

stop_running_instances() {
  if pkill -f "dply(_${OS_TAG})?_b[0-9]+" 2>/dev/null || pkill -x "dply_${OS_TAG}" 2>/dev/null || pkill -x "dply" 2>/dev/null; then
    echo "Fechando instancias abertas do DplyAgent..."
    sleep 0.4
  fi
}

run_build() {
  cd "$ROOT_DIR"
  stop_running_instances

  if [ ! -f "$ICON_PNG" ]; then
    echo "Erro: icone da aplicacao nao encontrado em $ICON_PNG" >&2
    exit 1
  fi

  local build_num
  build_num="$(get_next_build_number)"
  echo ""
  echo "=== Iniciando Build #${build_num} (${OS_TAG} release) ==="

  cargo build --release

  mkdir -p "$DIST_DIR"
  local out_bin="$DIST_DIR/dply_${OS_TAG}"
  cp "$ROOT_DIR/target/release/dply" "$out_bin"
  chmod +x "$out_bin"

  # Mantem apenas uma versao do binario por SO em dist/ (remove versoes antigas)
  rm -f "$DIST_DIR/dply" "$DIST_DIR"/dply_"${OS_TAG}"_b*
  if [ "$OS_TAG" = "macos" ]; then
    rm -f "$DIST_DIR/dply_mac" "$DIST_DIR"/dply_mac_b*
  fi

  echo ""
  echo "Build #${build_num} concluido com sucesso!"
  echo "Executavel: $out_bin"
  echo ""
  LAST_BIN="$out_bin"
}

while true; do
  run_build
  while true; do
    read -r -p "Escolha uma acao: [G] Gerar outro build | [E] Executar build (fecha instancias abertas) | [S] Sair: " choice
    choice="$(echo "$choice" | tr '[:lower:]' '[:upper:]' | xargs)"

    if [ "$choice" = "G" ]; then
      break
    elif [ "$choice" = "E" ]; then
      stop_running_instances
      echo "Executando $LAST_BIN ..."
      "$LAST_BIN" &
    elif [ "$choice" = "S" ]; then
      echo "Encerrado."
      exit 0
    else
      echo "Opcao invalida. Use G, E ou S."
    fi
  done
done
