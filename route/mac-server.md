# Сервер Horizon на маке — памятка

**Адрес для игроков:** `wap-timed.tun.ply.gg` (Minecraft Java 26.3 или Horizon; игра сама берёт порт 6135 из DNS).

## Что должно работать
1. Агент playit — прямо на маке, без Docker (с 25.11): служба `gg.playit.minecraft` стартует при входе в систему и перезапускается при падении, ≈15 МБ. Программа — `~/.local/share/playit/` (v2.0.2), ключ — `.secrets/playit-secret`, лог — `~/Library/Logs/playit.log`. На playit.gg у туннеля Local IP `127.0.0.1`, порт `25565`. Docker для сервера не нужен.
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
- `tail -20 ~/Library/Logs/playit.log` — ищи «playit connected»; «timed out connecting to local TCP server» — проверь Local IP туннеля на playit.gg (должен быть `127.0.0.1`).
- Перезапуск playit: `launchctl kickstart -k gui/$(id -u)/gg.playit.minecraft`.
- Старый контейнер `playit-probe` в Docker остановлен (автозапуск выключен); вернуть: `launchctl bootout gui/$(id -u)/gg.playit.minecraft`, на playit.gg Local IP `192.168.65.254`, `docker update --restart=unless-stopped playit-probe && docker start playit-probe`.
- `horizon-server status --dir ~/horizon-probe` — сервер должен быть «Running».

## Настройки
`~/horizon-probe/server.toml`: с 25.11 online-mode выкл., whitelist вкл. (Unk1nd77, Aleks) — решение в `mods/agent-npc/ROUTE.md`, 20 игроков, автобэкап каждые 6 ч (хранится 12).
Мак уснул или выключен — сервер недоступен.
