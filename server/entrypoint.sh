#!/bin/sh
# Запуск сервера Horizon в контейнере.
# Стартует от root только чтобы отдать постоянный диск /data пользователю horizon,
# затем перезапускает себя от horizon. Дальше:
# 1. при первом старте (или после обновления Horizon) скачивает файлы Minecraft 26.3 с серверов Mojang
#    и готовит их на /data — в образ файлы Mojang не попадают;
# 2. при первом старте создаёт server.toml с нашими настройками и проверяет их;
# 3. запускает сервер.
set -eu

DATA=/data
GAME_FILES="$DATA/game-files"
MOJANG="$DATA/mojang"

if [ "$(id -u)" = "0" ]; then
    chown horizon:horizon "$DATA"
    exec setpriv --reuid=horizon --regid=horizon --init-groups "$0" "$@"
fi

if [ "${HORIZON_EULA:-}" != "true" ]; then
    echo "Нужно принять EULA Minecraft (https://aka.ms/MinecraftEULA): задайте HORIZON_EULA=true." >&2
    exit 1
fi

mkdir -p "$GAME_FILES"
ln -sfn "$GAME_FILES" /opt/horizon/.local/horizon-client

if ! check_output=$(horizon-prepare --check 2>&1); then
    echo "Файлы игры не готовы: $check_output"
    echo "Готовлю файлы игры 26.3 (скачивание с Mojang и подготовка)..."
    python3 -I /opt/horizon/fetch_mc.py "$MOJANG"
    java_bin=$(find "$MOJANG/runtime" -path '*/bin/java' -type f | head -n 1)
    if [ -z "$java_bin" ]; then
        echo "Не найден Java-рантайм Mojang в $MOJANG/runtime" >&2
        exit 1
    fi
    java_home=$(dirname "$(dirname "$java_bin")")
    horizon-prepare --prepare --minecraft-dir "$MOJANG" --server-jar "$MOJANG/server.jar" --java-home "$java_home"
    horizon-prepare --check
    rm -rf "$MOJANG"
fi

cd "$DATA"
# .configured появляется только после проверенной правки: прерванный первый старт повторит её.
if [ ! -f .configured ]; then
    if [ ! -f server.toml ]; then
        horizon-server init --eula --world "${HORIZON_WORLD:-survival}" --port 25565 --no-whitelist --yes
    fi
    sed \
        -e 's/^max_players = .*/max_players = 20             # how many players can be online at once/' \
        -e 's/^low_memory = .*/low_memory = true            # less memory for ~1 % more tick time/' \
        -e '0,/^every = .*/s//every = "1d"                 # automatic backups: once a day/' \
        -e '0,/^keep = .*/s//keep = 7                     # automatic backups kept/' \
        server.toml > server.toml.new
    for expected in '^max_players = 20 ' '^low_memory = true ' '^every = "1d" ' '^keep = 7 ' '^whitelist = false ' '^online_mode = true '; do
        if ! grep -q "$expected" server.toml.new; then
            echo "Настройка не применилась: $expected — проверьте формат server.toml" >&2
            rm -f server.toml.new
            exit 1
        fi
    done
    mv server.toml.new server.toml
    touch .configured
fi

exec horizon-server run
