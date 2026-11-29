#!/usr/bin/env python3
"""Наблюдатель за ботом на скайблоке (28.11): попытка за попыткой, пока бот сам не построит генератор булыжника.

Попытка: чистое сохранение острова → перезапуск Mindcraft → боту задача от хозяина → каждые ~15 с проверка мира.
  Успех (слово хозяина): генератор фармит — бот выломал булыжник в клетке, там по механике вырос новый,
    и бот выломал его снова в той же клетке (по ответам !digAt); вода и лава на месте.
  Провал (слово хозяина): пропал источник воды (нет ни воды-источника, ни ведра воды, ни льда),
    пропал источник лавы (нет ни лавы-источника, ни ведра лавы), бот умер, загорелось дерево (не трава, две проверки подряд), а кирки ещё нет.
  После успеха бот сам
    записывает рецепт (POST /lesson success) и идёт следующая попытка — до WATCH_WINS успехов.
  Кроме того раз в несколько минут Opus смотрит журнал бота и мир и может остановить попытку,
    если успех стал невозможен или бот ходит по кругу. Ещё предел времени на попытку и «встал»: журнал бота молчит 3 мин.
При провале модель бота сама разбирает его (POST /lesson на прокладке; смерть прокладка разбирает сама),
мир откатывается, всё начинается заново. Код уроков не пишет. Решение — route/decisions/003-nablyudatel-skyblock.md.

Мир считается так: остров копируется в пустое место сбоку, и там `fill … replace X` говорит, сколько X;
сам остров не трогается. Команды идут через `horizon-server mcp` (одна команда — один тик, ~50 мс).

Запуск:  nohup python3 -u watch_skyblock.py > ~/.cache/agent_npc/watch.log 2>&1 &
Подхватить идущую попытку без отката:  WATCH_ATTACH=1 WATCH_FIRST=5 nohup python3 -u watch_skyblock.py …
Стоп:    touch ~/.cache/agent_npc/watch.stop   (или pkill -f watch_skyblock.py)
"""
import json
import os
import re
import subprocess
import sys
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
SERVER_DIR = os.path.expanduser("~/horizon-probe")
MINDCRAFT = os.path.expanduser("~/mindcraft")
NODE = "/Users/dmitriy/.npm/_npx/ebaba8b9e55fd0a9/node_modules/node/bin/node"
BACKUP = os.environ.get("WATCH_BACKUP", "2026-11-27_19-21-45-skyblock-chisty.zip")
BOT = "Aleks"
# Цель — каким должен быть результат, а не шаги (слово хозяина 29.11: бот сам ищет, как к нему прийти).
# Без «!» в тексте: команду из сообщения хозяина Mindcraft выполняет сам, а само сообщение модели не отдаёт.
TASK = os.environ.get("WATCH_TASK", (
    "Построй генератор булыжника. Он готов, когда есть клетка, в которую с одной стороны течёт вода, а с другой — "
    "лава; источники воды и лавы друг друга не касаются; ты ломаешь булыжник в этой клетке, и он появляется там "
    "снова. Как построить — решай сам. Проверить, что у тебя получается, можно своей командой checkGenerator (с восклицательным знаком впереди)."))
JUDGE_MODEL = os.environ.get("WATCH_JUDGE_MODEL", "opus")
MAX_ATTEMPTS = int(os.environ.get("WATCH_MAX_ATTEMPTS", "20"))
ATTEMPT_MIN = int(os.environ.get("WATCH_ATTEMPT_MIN", "45"))   # предел попытки, минут
JUDGE_EVERY = 240                                               # Opus смотрит раз в 4 минуты
IDLE_SEC = int(os.environ.get("WATCH_IDLE_SEC", "180"))         # бот молчит столько — встал
STATE_DIR = os.path.expanduser("~/.cache/agent_npc")
STOP_FILE = os.path.join(STATE_DIR, "watch.stop")
ATTEMPTS_FILE = os.path.join(STATE_DIR, "watch_attempts.json")
LESSON_URL = "http://127.0.0.1:8765/lesson"

# Область острова и пустое место для подсчёта (тот же размер, сдвиг по x).
X0, Y0, Z0, X1, Y1, Z1 = -10, 40, -10, 15, 80, 15
DX = 64
# Дерево чистого сохранения: ствол 4 64 1, крона выше. Огонь «у дерева» — в кроне и в клетках вплотную к стволу.
TREE_BOXES = [(2, 65, -1, 6, 71, 3), (3, 64, 0, 5, 64, 2)]
WINS_TO_STOP = int(os.environ.get("WATCH_WINS", "3"))         # сколько успехов — и хватит


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, flush=True)


class HZ:
    """Консоль сервера через `horizon-server mcp` (stdio, JSON-RPC)."""

    def __init__(self):
        self.p = subprocess.Popen(["horizon-server", "--dir", SERVER_DIR, "mcp"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2024-11-05", "capabilities": {},
                                "clientInfo": {"name": "watch_skyblock", "version": "1"}})
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        self.p.stdin.flush()

    def rpc(self, method, params=None):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params or {}}) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        if not line:
            raise RuntimeError("horizon-server mcp закрылся")
        return json.loads(line)

    def tool(self, name, **args):
        r = self.rpc("tools/call", {"name": name, "arguments": args})
        text = r.get("result", {}).get("content", [{}])[0].get("text", "{}")
        try:
            return json.loads(text)
        except ValueError:
            return {"text": text}

    def cmd(self, command):
        return " ".join(self.tool("run_command", command=command).get("output", []))

    def close(self):
        try:
            self.p.kill()
        except OSError:
            pass


def filled(text):
    m = re.search(r"filled (\d+) block", text)
    return int(m.group(1)) if m else 0


def scan(hz):
    """Сколько чего на острове: копия в пустое место, там подсчёт заменой, потом копия стирается."""
    a = f"{X0 + DX} {Y0} {Z0} {X1 + DX} {Y1} {Z1}"
    out = hz.cmd(f"clone {X0} {Y0} {Z0} {X1} {Y1} {Z1} {X0 + DX} {Y0} {Z0}")
    if "cloned" not in out:
        hz.cmd(f"fill {a} air")
        return None
    c = {}
    # Огонь у дерева — до общего подсчёта огня (тот заменит весь огонь стеклом).
    c["tree_fire"] = sum(filled(hz.cmd(f"fill {x0 + DX} {y0} {z0} {x1 + DX} {y1} {z1} glass replace minecraft:fire"))
                         for x0, y0, z0, x1, y1, z1 in TREE_BOXES)
    # Сначала источники: в копии вода и лава потекут через несколько тиков.
    for key, block in [("water_src", "water[level=0]"), ("lava_src", "lava[level=0]"), ("fire", "fire"),
                       ("water", "water"), ("lava", "lava"), ("ice", "ice"), ("oak_log", "oak_log"),
                       ("cobblestone", "cobblestone"), ("obsidian", "obsidian")]:
        c[key] = filled(hz.cmd(f"fill {a} glass replace minecraft:{block}"))
    hz.cmd(f"fill {a} air")
    return c


def cell_layout(hz, x, y, z):
    """Что стоит в клетке фарма и вокруг неё (на копии острова, настоящий мир не трогается). Для рецепта."""
    x, y, z = int(x), int(y), int(z)
    if "cloned" not in hz.cmd(f"clone {x-1} {y-1} {z-1} {x+1} {y+1} {z+1} {x-1+DX} {y-1} {z-1}"):
        return []
    names = [("источник воды", "water[level=0]"), ("текущая вода", "water"), ("источник лавы", "lava[level=0]"),
             ("текущая лава", "lava"), ("булыжник", "cobblestone"), ("обсидиан", "obsidian"), ("лёд", "ice"),
             ("воздух", "air")]
    sides = [("сама клетка", 0, 0, 0), ("восток +x", 1, 0, 0), ("запад -x", -1, 0, 0), ("юг +z", 0, 0, 1),
             ("север -z", 0, 0, -1), ("сверху", 0, 1, 0), ("снизу", 0, -1, 0)]
    out = []
    for label, dx, dy, dz in sides:
        c = f"{x+dx+DX} {y+dy} {z+dz}"
        what = "другой блок"
        for name, block in names:
            if filled(hz.cmd(f"fill {c} {c} glass replace minecraft:{block}")):
                what = name
                break
        out.append((label, what))
    hz.cmd(f"fill {x-1+DX} {y-1} {z-1} {x+1+DX} {y+1} {z+1} air")
    return out


def cell_layout_seen(hz, x, y, z, times=5, gap=1.5):
    """Схема за несколько проверок подряд: вода и лава текут волнами, один снимок бывает неполным."""
    seen = {}
    for i in range(times):
        for label, what in (cell_layout(hz, x, y, z) or []):
            got = seen.setdefault(label, [])
            if what not in got:
                got.append(what)
        if i < times - 1:
            time.sleep(gap)
    if not seen:
        return ""
    return f"за {times} проверок по {gap} с: " + "; ".join(f"{k}: {' / '.join(v)}" for k, v in seen.items())


def items(text):
    """{'lava_bucket': 1, ...} из ответа `data get` (инвентарь или сундук)."""
    got = {}
    for chunk in re.findall(r"\{[^{}]*\}", text):
        m = re.search(r'id: "minecraft:(\w+)"', chunk)
        if not m:
            continue
        n = re.search(r"count: (\d+)", chunk)
        got[m.group(1)] = got.get(m.group(1), 0) + (int(n.group(1)) if n else 1)
    return got


def holdings(hz):
    inv = items(hz.cmd(f"data get entity {BOT} Inventory"))
    chest = items(hz.cmd("data get block 0 64 4 Items"))
    both = dict(inv)
    for k, v in chest.items():
        both[k] = both.get(k, 0) + v
    return inv, both


def farmed_cells():
    """Клетки, где бот ломал булыжник, и сколько раз (по ответам !digAt в журнале Mindcraft)."""
    try:
        text = open(os.path.join(MINDCRAFT, "run.log"), encoding="utf-8", errors="replace").read()
    except OSError:
        return {}
    cells = {}
    for m in re.finditer(r"Broke cobblestone at \((-?\d+), (-?\d+), (-?\d+)\)", text):
        cells[m.groups()] = cells.get(m.groups(), 0) + 1
    return cells


def bot_journal(n=60):
    """Последние строки журнала Mindcraft: что бот сказал и что ответили команды."""
    try:
        with open(os.path.join(MINDCRAFT, "run.log"), encoding="utf-8", errors="replace") as f:
            lines = f.read().splitlines()
    except OSError:
        return ""
    keep = [l for l in lines if l.startswith(f"{BOT} full response") or l.startswith("Agent executed")
            or "You died" in l or "Action output" in l]
    return "\n".join(l[:400] for l in keep[-n:])


def judge(world, inv, journal, minutes):
    """Opus решает: продолжать или остановить попытку. Код только передаёт ответ."""
    system = ("Ты — наблюдатель за ботом Minecraft на скайблоке (маленький остров над пустотой). Задача бота: самому "
              "построить генератор булыжника (вода и лава текут навстречу и встречаются, появляется булыжник) и "
              "добыть из него булыжник. Ресурсы на старте: дерево, сундук с ведром лавы и льдом, земля острова. "
              "Ты не помогаешь боту и не даёшь советов. Ты решаешь одно: продолжать попытку или остановить её. "
              "Останови, если успех стал невозможен (нечем больше сделать кирку, пропала лава или вода и т. п.) "
              "или бот явно ходит по кругу без продвижения больше 10 минут. Если сомневаешься — продолжай. "
              "Ответь одной строкой: ДАЛЬШЕ — или СТОП: короткая причина (по-русски, до 200 знаков).")
    user = (f"Идёт {minutes:.0f}-я минута попытки.\nМир (число блоков на острове): {json.dumps(world, ensure_ascii=False)}\n"
            f"Инвентарь бота: {json.dumps(inv, ensure_ascii=False)}\n\nЖурнал бота (последнее):\n{journal}")
    cmd = ["claude", "-p", "--model", JUDGE_MODEL, "--setting-sources", "", "--strict-mcp-config", "--tools", "",
           "--no-session-persistence", "--output-format", "json", "--system-prompt", system]
    run_dir = os.path.join(STATE_DIR, "run")
    os.makedirs(run_dir, exist_ok=True)
    try:
        r = subprocess.run(cmd, input=user, capture_output=True, text=True, timeout=180, cwd=run_dir)
        text = str(json.loads(r.stdout).get("result", "")).strip()
    except (subprocess.TimeoutExpired, ValueError):
        return None
    first = text.splitlines()[0].strip() if text else ""
    if first.upper().startswith("СТОП"):
        return first.split(":", 1)[1].strip() if ":" in first else "наблюдатель остановил попытку"
    return None


def lesson(reason, success=False):
    req = urllib.request.Request(LESSON_URL, data=json.dumps({"reason": reason, "success": success}).encode(),
                                 headers={"content-type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=200) as r:
            return json.loads(r.read()).get("rule")
    except OSError as e:
        return f"(разбор не удался: {e})"


def stop_bot():
    subprocess.run(["pkill", "-f", "node main.js"])
    subprocess.run(["pkill", "-f", "init_agent"])


def restart_world_and_bot():
    """Чистое сохранение и свежий Mindcraft. Разбор провала — до этого, отдельно."""
    stop_bot()
    out = subprocess.run(["horizon-server", "--dir", SERVER_DIR, "restore", BACKUP, "--yes"],
                         capture_output=True, text=True).stdout.strip().splitlines()
    log("откат: " + (out[-1] if out else "?"))
    time.sleep(3)
    env = dict(os.environ, OPENAI_API_KEY="local-proxy")
    with open(os.path.join(MINDCRAFT, "run.log"), "w") as f:
        subprocess.Popen([NODE, "main.js"], cwd=MINDCRAFT, env=env, stdout=f, stderr=subprocess.STDOUT,
                         start_new_session=True)
    for _ in range(60):
        time.sleep(2)
        try:
            if f"{BOT} spawned" in open(os.path.join(MINDCRAFT, "run.log"), errors="replace").read():
                return True
        except OSError:
            pass
    return False


def say(text):
    subprocess.run([NODE, os.path.join(HERE, "say_to_bot.mjs"), text], timeout=20)


def save_attempt(rec):
    try:
        with open(ATTEMPTS_FILE, encoding="utf-8") as f:
            all_ = json.load(f)
    except (OSError, ValueError):
        all_ = []
    all_.append(rec)
    with open(ATTEMPTS_FILE, "w", encoding="utf-8") as f:
        json.dump(all_, f, ensure_ascii=False, indent=1)


def run_attempt(num, attach=False):
    """Одна попытка. Возвращает ('успех'|'провал'|'стоп', причина, бот_погиб).
    attach — подхватить уже идущую попытку: без отката, без перезапуска бота и без новой задачи."""
    if not attach and not restart_world_and_bot():
        return "провал", "бот не зашёл на сервер", False
    hz = HZ()
    try:
        ev = hz.tool("events", since=0, types="death")
        since = ev.get("next", 0)
        if attach:
            log(f"попытка {num}: подхвачена идущая, мир и бот не тронуты")
        else:
            time.sleep(8)                  # бот здоровается после входа
            # Целью Mindcraft (!goal): замолчит бот — Mindcraft сам напомнит ему цель (слово хозяина 29.11).
            say(f'!goal("{TASK}")')
            log(f"попытка {num}: задача отдана")
        start = time.time()
        last_judge = start
        burning = 0                        # сколько проверок подряд горит дерево без кирки
        while True:
            time.sleep(15)
            if os.path.exists(STOP_FILE):
                return "стоп", "хозяин остановил наблюдателя", False
            minutes = (time.time() - start) / 60
            ev = hz.tool("events", since=since, types="death")
            since = ev.get("next", since)
            if any(BOT in json.dumps(e, ensure_ascii=False) for e in ev.get("events", [])):
                return "провал", "бот погиб", True
            world = scan(hz)
            if world is None:
                continue
            inv, have = holdings(hz)
            water_total = world["water_src"] + world["ice"] + have.get("water_bucket", 0) + have.get("ice", 0)
            lava_total = world["lava_src"] + have.get("lava_bucket", 0)
            pickaxe = any(k.endswith("_pickaxe") for k in have)
            # Успех (слово хозяина): генератор фармит — в одной и той же клетке булыжник выломан, вырос снова
            # и выломан ещё раз; вода и лава на месте. Случайно застывшая лава успехом не считается.
            twice = [c for c, n in farmed_cells().items() if n >= 2]
            if twice and world["water_src"] >= 1 and world["lava_src"] >= 1:
                layout = cell_layout_seen(hz, *twice[0])
                return "успех", (f"генератор фармит: булыжник в клетке {', '.join(twice[0])} выломан "
                                 f"{farmed_cells()[twice[0]]} раз, вода и лава на месте"
                                 + (f". Что вокруг этой клетки сейчас — {layout}" if layout else "")), False
            if lava_total == 0:
                return "провал", "пропал источник лавы (нет ни лавы-источника, ни ведра лавы)" + \
                    (f"; на острове обсидиан: {world['obsidian']}" if world["obsidian"] else ""), False
            if water_total == 0:
                return "провал", "пропал источник воды (нет ни воды-источника, ни ведра воды, ни льда)", False
            # Горит дерево (не трава), а кирки нет — две проверки подряд, чтобы один сбой чтения не обрывал попытку.
            burning = burning + 1 if world["tree_fire"] > 0 and not pickaxe else 0
            if burning >= 2:
                return "провал", "загорелось дерево, а кирки ещё нет", False
            try:
                quiet = time.time() - os.path.getmtime(os.path.join(MINDCRAFT, "run.log"))
            except OSError:
                quiet = 0
            # Бот ждёт ответа мозга (запрос к модели с переспросом идёт до 8 мин) — это не «встал».
            try:
                with open(os.path.join(MINDCRAFT, "run.log"), errors="replace") as f:
                    tail = [l for l in f.read().splitlines() if l.strip()][-1:]
            except OSError:
                tail = []
            waiting = bool(tail) and tail[0].startswith("Awaiting openai api response")
            if quiet > IDLE_SEC and not (waiting and quiet < 600):
                return "провал", f"бот встал: {quiet / 60:.0f} мин ничего не делает и ни о чём не думает", False
            if minutes > ATTEMPT_MIN:
                return "провал", f"за {ATTEMPT_MIN} минут генератор не построен", False
            if time.time() - last_judge > JUDGE_EVERY:
                last_judge = time.time()
                why = judge(world, inv, bot_journal(), minutes)
                log(f"наблюдатель ({minutes:.0f} мин): {'СТОП: ' + why if why else 'дальше'}; мир {world}")
                if why:
                    return "провал", "наблюдатель остановил: " + why, False
    finally:
        hz.close()


def main():
    if os.path.exists(STOP_FILE):
        os.remove(STOP_FILE)
    log(f"наблюдатель: до {MAX_ATTEMPTS} попыток по {ATTEMPT_MIN} мин, судья {JUDGE_MODEL}, стоп после {WINS_TO_STOP} успехов")
    # Слово хозяина 29.11: отдавать мир, когда бот умеет приходить к результату, а не повторять одни шаги.
    # Признак: успехов WINS_TO_STOP, и генераторы были не в одной и той же клетке.
    cells = [c for c in os.environ.get("WATCH_PREV_CELLS", "").split(";") if c]
    wins = len(cells)
    attach = os.environ.get("WATCH_ATTACH") == "1"
    first = int(os.environ.get("WATCH_FIRST", "1"))
    for num in range(first, MAX_ATTEMPTS + 1):
        t0 = time.time()
        result, reason, died = run_attempt(num, attach=attach)
        attach = False
        rec = {"attempt": num, "result": result, "reason": reason, "minutes": round((time.time() - t0) / 60, 1),
               "at": time.strftime("%Y-%m-%d %H:%M")}
        log(f"попытка {num}: {result} — {reason}")
        if result == "успех":
            wins += 1
            m = re.search(r"в клетке (-?\d+, -?\d+, -?\d+)", reason)
            cells.append(m.group(1) if m else "?")
            done = wins >= WINS_TO_STOP and len(set(cells)) >= 2
            if done:      # слово хозяина: после последнего успеха бота остановить, мир — хозяину
                stop_bot()
                log("бот остановлен, мир с генератором оставлен как есть")
            out = subprocess.run(["horizon-server", "--dir", SERVER_DIR, "backup", f"generator-gotov-{wins}"],
                                 capture_output=True, text=True).stdout.strip().splitlines()
            log("мир с генератором сохранён: " + (out[-1] if out else "?"))
            rec["recipe"] = lesson(reason, success=True)   # бот сам записывает, что сработало
            log(f"рецепт: {rec['recipe']}")
            save_attempt(rec)
            if done:
                log(f"успехов {wins}, клетки генераторов: {' | '.join(cells)} — наблюдатель закончил")
                return 0
            continue
        if result == "стоп":
            save_attempt(rec)
            return 0
        if died:
            time.sleep(40)               # смерть прокладка разбирает сама, по сообщению «You died»
            rec["rule"] = "(разбор смерти — в прокладке)"
        else:
            rec["rule"] = lesson(reason)
        log(f"урок: {rec['rule']}")
        save_attempt(rec)
    log("попытки кончились, генератор не построен")
    return 0


if __name__ == "__main__":
    sys.exit(main())
