# Сервер Horizon на маке — памятка

**Адрес для игроков:** `wap-timed.tun.ply.gg` (Minecraft Java 26.3 или Horizon; игра сама берёт порт 6135 из DNS).

## Что должно работать
1. Docker Desktop запущен — в нём агент playit (`playit-probe`, сам стартует вместе с Docker, лимит 64 МБ).
2. Сервер Horizon — папка `~/horizon-probe`.

## Команды (Терминал)
```
horizon-server start --dir ~/horizon-probe     # запустить в фоне
horizon-server status --dir ~/horizon-probe    # TPS, игроки, память
horizon-server stop --dir ~/horizon-probe      # остановить (мир сохраняется)
horizon-server backup --dir ~/horizon-probe ручной   # бэкап вручную
horizon-server cmd --dir ~/horizon-probe "op Unk1nd77"   # любая команда сервера
```
Команды лежат в `~/.local/bin`; если терминал их не находит — `export PATH="$HOME/.local/bin:$PATH"`.

## Если не заходит
- `docker logs --tail 20 playit-probe` — ищи «playit connected»; если «failed to authenticate» — `docker restart playit-probe`.
- `horizon-server status --dir ~/horizon-probe` — сервер должен быть «Running».

## Настройки
`~/horizon-probe/server.toml`: online-mode вкл., whitelist выкл., 20 игроков, автобэкап каждые 6 ч (хранится 12).
Мак уснул или выключен — сервер недоступен.
