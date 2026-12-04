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
| `forks/mindcraft/` | бот Mindcraft (взят из mindcraft-bots/mindcraft, версия e1c1fc3f от 26.10.2026) с нашими правками: профиль Aleks, порты, русский |
| `forks/seeker-craft/` | первая проба бота на Rust (взят из XJungit/seeker-craft, версия b62bac8c от 14.10.2026) с нашими правками; не используется |
| `forks/azalea/` | библиотека бота на Rust (взята из azalea-rs/azalea, версия e80695cb от 14.08.2026) с правками под MC 26.3; нужна `forks/seeker-craft` |

| Вне репозитория | Что это | Копия |
|---|---|---|
| `~/horizon-probe` | живой сервер: миры `skyblock` и `survival`, 100 автосохранений, логи | мир и мод — в релизе `skyblock-2026-12-04-v2` |
| `~/horizon-src` | исходники Horizon (форк axqmx3/horizon), в них собирается мод | чужой код, берётся с GitHub |
| `~/mindcraft` | рабочая копия бота, из неё его запускают скрипты помощника | `forks/mindcraft/` |
| `~/seeker-craft` | рабочая копия первой пробы | `forks/seeker-craft/`, `forks/azalea/` |

## Как поднять последнюю сборку

1. Сервер: `horizon-server` с папкой `~/horizon-probe`; настройки — из `server/live/`.
   В `server.properties` впиши свой `management-server-secret` (в git он заменён заглушкой).
2. Мир: распаковать `skyblock-world.tar.gz` из релиза в `~/horizon-probe/skyblock`, мод `agent_npc.hmod` —
   в `~/horizon-probe/horizon-mods/`. Пересобрать мод: `mods/agent-npc/build.sh` (нужен `~/horizon-src`).
3. Бот: `cp -R forks/mindcraft ~/mindcraft`, в ней `npm install`; правки mineflayer — `mods/agent-npc/helper/mindcraft/*.diff`
   и `physics-patch.js.txt`; память — из `bots/aleks/` в `~/mindcraft/bots/Aleks/`.
4. Запуск бота и откат мира: `mods/agent-npc/helper/reset_skyblock.sh`; наблюдатель — `helper/watch_skyblock.py`.

## История

Одна линия коммитов по времени. Взятый чужой проект появляется одним коммитом «Взяли X из Y»
со снимком той версии, от которой мы начали; дальше — наши правки с меткой `[seeker-craft]`,
`[azalea]` или `[mindcraft]`. Чужая история до этой версии не переносится — она в исходных репозиториях.

## Как ведётся работа

Проект ведёт один человек.

- `main` всегда рабочий. Мелкое законченное изменение — отдельный коммит прямо в `main`.
- Большая или рискованная переделка — в короткой ветке `тема/что-делаем`, затем pull request в `main`;
  после слияния ветка удаляется.
- Тег ставится, только если появилась версия, к которой надо уметь вернуться: аннотированный `vX.Y.Z` с описанием.
- Push, слияние и выкладка — только по команде владельца и после того, как прошли проверки.
- Временные ветки и worktree после работы удаляются.
