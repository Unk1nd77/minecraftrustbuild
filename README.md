# minecraftrustbuild

Открытый Minecraft-сервер на Rust (Horizon): бесплатно, вход через playit.gg, до ~10 игроков.
На нём — свой мод `agent_npc` и бот Алекс (Mindcraft + LLM), который сам учится строить на скайблоке.

**Последняя сборка (28–29.11.2026):** мир «skyblock», бот Алекс строит генератор булыжника
(вода и лава рядом, не касаются), наблюдатель `watch_skyblock.py` проверяет результат и откатывает мир при провале.

## Что где лежит

| В этом репозитории | Что это |
|---|---|
| `ROUTE.md`, `route/` | маршрут сервера: цель, решения, шаги, архив |
| `server/` | Docker-сборка сервера (`Dockerfile`, `entrypoint.sh`, `fetch_mc.py`), экспорт Horizon |
| `server/live/` | настройки живого сервера из `~/horizon-probe` на 04.12.2026: `server.toml`, `server.properties`, вайтлист, опы |
| `mods/agent-npc/` | мод agent_npc: маршрут, исходники мода (`mod/`), сборка (`build.sh`) |
| `mods/agent-npc/helper/` | помощник: мозг бота (`bot_brain.py`), наблюдатель скайблока, откат мира, прокси к модели |
| `mods/agent-npc/helper/mindcraft/` | правки Mindcraft и mineflayer (diff) и профиль Алекса |
| `bots/aleks/` | память бота (`memory.json` — скайблок, `memory-survival.json` — прежний мир), последний профиль, история разговоров |

| Вне репозитория | Что это | Копия |
|---|---|---|
| `~/horizon-probe` | живой сервер: миры `skyblock` и `survival`, 100 автосохранений, логи | мир и мод — в релизе `skyblock-2026-12-04` |
| `~/horizon-src` | исходники Horizon (форк axqmx3/horizon), в них собирается мод | чужой код, берётся с GitHub |
| `~/mindcraft` | бот Mindcraft со своими правками | репозиторий `Unk1nd77/mindcraft`, ветка `unk1nd77-edits` |
| `~/seeker-craft` | первая проба бота на Azalea (до Mindcraft) | репозиторий `Unk1nd77/seeker-craft` |

## Как поднять последнюю сборку

1. Сервер: `horizon-server` с папкой `~/horizon-probe`; настройки — из `server/live/`.
   В `server.properties` впиши свой `management-server-secret` (в git он заменён заглушкой).
2. Мир: распаковать `skyblock-world.tar.gz` из релиза в `~/horizon-probe/skyblock`, мод `agent_npc.hmod` —
   в `~/horizon-probe/horizon-mods/`. Пересобрать мод: `mods/agent-npc/build.sh` (нужен `~/horizon-src`).
3. Бот: `~/mindcraft` из `Unk1nd77/mindcraft`, память — из `bots/aleks/` в `~/mindcraft/bots/Aleks/`.
4. Запуск бота и откат мира: `mods/agent-npc/helper/reset_skyblock.sh`; наблюдатель — `helper/watch_skyblock.py`.
