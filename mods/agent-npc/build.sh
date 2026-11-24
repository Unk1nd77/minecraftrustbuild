#!/bin/sh
# Собирает мод agent_npc: копирует mod/ внутрь исходников Horizon (~/horizon-src, коммит f1bb66f)
# и собирает cargo-horizon-mod без SDK. Готовый файл: ~/horizon-src/local-mods/agent_npc/target/horizon-mod/agent_npc.hmod
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
SRC="${HORIZON_SRC:-$HOME/horizon-src}"
DEST="$SRC/local-mods/agent_npc"
export PATH="$HOME/.cargo/bin:$PATH"
mkdir -p "$DEST"
rsync -a --delete --exclude target --exclude mod.wasm "$HERE/mod/" "$DEST/"
cd "$DEST"
"$SRC/target/release/cargo-horizon-mod" horizon-mod build --wasm
ls -la "$DEST/target/horizon-mod/"
