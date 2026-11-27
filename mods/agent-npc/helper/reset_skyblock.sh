#!/bin/bash
# Откат скайблока к чистому сохранению, а перед ним — разбор провала моделью (урок себе).
# Запуск: mods/agent-npc/helper/reset_skyblock.sh [имя-сохранения.zip]
set -u
BACKUP="${1:-2026-11-27_19-21-45-skyblock-chisty.zip}"
NODE=/Users/dmitriy/.npm/_npx/ebaba8b9e55fd0a9/node_modules/node/bin/node

echo "Разбор провала…"
curl -s -m 150 -X POST http://127.0.0.1:8765/lesson -H 'content-type: application/json' \
  -d '{"reason":"мир откатили: хозяин счёл миссию проваленной"}'
echo

horizon-server --dir ~/horizon-probe restore "$BACKUP" --yes | tail -1
sleep 3
pkill -f "node main.js"; pkill -f init_agent; sleep 2
cd ~/mindcraft && (OPENAI_API_KEY=local-proxy nohup "$NODE" main.js > ~/mindcraft/run.log 2>&1 &)
for _ in $(seq 1 30); do grep -q "Aleks spawned" ~/mindcraft/run.log 2>/dev/null && break; sleep 2; done
horizon-server --dir ~/horizon-probe cmd list | tail -1
