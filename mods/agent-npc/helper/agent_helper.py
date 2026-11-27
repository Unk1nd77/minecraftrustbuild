#!/usr/bin/env python3
"""Помощник agent_npc: читает запросы мода, спрашивает модель, пишет ответы.

Устройство — mods/agent-npc/route/design.md. Без сторонних библиотек.
Запуск (в Терминале, пока работает сервер):
    python3 mods/agent-npc/helper/agent_helper.py
Папка мира по умолчанию: ~/horizon-probe/survival; другая — переменная AGENT_NPC_DATA.
Модель: `claude -p` по подписке владельца, без инструментов (модель ничего не исполняет).
"""
import datetime
import json
import os
import queue
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
DATA = Path(os.environ.get("AGENT_NPC_DATA", Path.home() / "horizon-probe/survival")) / "horizon-mod-data/agent_npc"
OUTBOX = DATA / "outbox.json"
INBOX = DATA / "inbox.json"
STATE = HERE / "state.json"
# Пустая папка вне репозитория: claude ищет CLAUDE.md и .claude/ вверх по родительским папкам.
RUN_DIR = Path.home() / ".cache/agent_npc/run"
MAX_FILE = 1_000_000
EMAIL = re.compile(r"\S+@\S+")

DAILY_LIMIT = 300
TIMEOUT = 20.0
POLL = 0.2
ACTIONS = {"come", "follow", "stop", "none"}
INBOX_KEEP = 10
SAY_MAX = 200

SYSTEM = (
    "Ты — NPC-спутник в игре Minecraft, железный голем по имени {name}. С тобой говорит только твой "
    "хозяин, игрок Unk1nd77. Ты умеешь только: подойти к нему (come), ходить за ним (follow), "
    "остановиться (stop) или ничего не делать (none). Других действий у тебя нет: не обещай их. "
    "Ответ строго в две строки. Строка 1 — одно слово из списка: come, follow, stop, none. "
    "Строка 2 — короткая дружелюбная фраза по-русски, до 20 слов, без смайликов и разметки."
)


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, flush=True)


def read_json(path, default):
    try:
        if path.stat().st_size > MAX_FILE:
            return default
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return default


def write_json_atomic(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(value, ensure_ascii=False, indent=1), encoding="utf-8")
    os.replace(tmp, path)


class Model:
    """Один постоянный процесс claude на агента: память диалога живёт внутри него."""

    def __init__(self, name, system=None, model="haiku"):
        self.model_name = model
        self.name = name
        self.system = system or SYSTEM.format(name=name)
        self.proc = None
        self.lines = queue.Queue()
        self.pending_result = False

    def start(self):
        RUN_DIR.mkdir(exist_ok=True)
        cmd = [
            "claude", "-p", "--setting-sources", "", "--strict-mcp-config", "--disable-slash-commands",
            "--model", self.model_name,
            "--tools", "", "--no-session-persistence", "--input-format", "stream-json",
            "--output-format", "stream-json", "--verbose", "--include-partial-messages",
            "--system-prompt", self.system,
        ]
        self.proc = subprocess.Popen(
            cmd, cwd=RUN_DIR, env={**os.environ, "CLAUDE_CODE_DISABLE_AUTO_MEMORY": "1"},
            stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, text=True, bufsize=1,
        )
        self.lines = queue.Queue()
        self.pending_result = False
        threading.Thread(target=self._pump, args=(self.proc, self.lines), daemon=True).start()
        log(f"модель для «{self.name}» запущена")

    @staticmethod
    def _pump(proc, lines):
        for line in proc.stdout:
            lines.put(line)
        lines.put(None)

    def stop(self):
        proc, self.proc = self.proc, None
        self.pending_result = False
        if proc is None:
            return
        if proc.poll() is None:
            proc.kill()
        try:
            proc.wait(timeout=2)
        except subprocess.TimeoutExpired:
            pass
        for pipe in (proc.stdin, proc.stdout):
            try:
                pipe.close()
            except OSError:
                pass

    def _wait_previous(self):
        """Перед новым запросом дочитать `result` прошлого хода, чтобы он не смешался с новым."""
        if not self.pending_result:
            return
        self.pending_result = False
        deadline = time.time() + 4
        while time.time() < deadline:
            try:
                line = self.lines.get(timeout=max(0.1, deadline - time.time()))
            except queue.Empty:
                continue
            if line is None:
                self.stop()
                return
            try:
                if json.loads(line).get("type") == "result":
                    return
            except ValueError:
                continue
        self.stop()  # прошлый ход так и не закончился

    def ask(self, text):
        """Текст ответа модели или None (тайм-аут, сбой). Ответ отдаётся сразу по
        `message_stop`, не дожидаясь итогового `result`: так быстрее (замер шага 2)."""
        self._wait_previous()
        if self.proc is None or self.proc.poll() is not None:
            self.start()
        msg = {"type": "user", "message": {"role": "user", "content": text}}
        try:
            self.proc.stdin.write(json.dumps(msg, ensure_ascii=False) + "\n")
            self.proc.stdin.flush()
        except OSError:
            self.stop()
            return None
        buf, deadline = "", time.time() + TIMEOUT
        while True:
            left = deadline - time.time()
            if left <= 0:
                self.stop()  # завис: перезапустим к следующему запросу
                return None
            try:
                line = self.lines.get(timeout=left)
            except queue.Empty:
                continue
            if line is None:
                self.stop()
                return None
            try:
                d = json.loads(line)
            except ValueError:
                continue
            if d.get("type") == "stream_event":
                ev = d.get("event", {})
                delta = ev.get("delta", {})
                if ev.get("type") == "content_block_delta" and delta.get("type") == "text_delta":
                    buf += delta.get("text", "")
                elif ev.get("type") == "message_stop":
                    self.pending_result = True
                    return buf
            elif d.get("type") == "result":
                if d.get("is_error"):
                    return None  # лимит или сбой: в чат уйдёт «Не расслышал», а не текст ошибки
                return buf or d.get("result", "")


def parse_reply(text):
    lines = [l.strip() for l in (text or "").splitlines() if l.strip()]
    if not lines:
        return "none", ""
    first = lines[0].lower().strip(" .:*`")
    if first in ACTIONS:
        say = " ".join(lines[1:])
    elif first.isascii() and first.replace("_", "").isalpha() and len(lines) > 1:
        # Модель выдумала действие (attack, mine…): слово выбрасываем, действие — none.
        first, say = "none", " ".join(lines[1:])
    else:
        # Первая строка — уже фраза, или выдуманное действие и фраза в одной строке.
        words = lines[0].split(maxsplit=1)
        if len(words) == 2 and words[0].isascii() and words[0].isalpha():
            lines[0] = words[1]
        first, say = "none", " ".join(lines)
    # Claude Code сам кладёт в контекст модели почту аккаунта: в общий чат её не пускаем.
    say = EMAIL.sub("[скрыто]", say)
    say = "".join(c for c in say if c not in "§<>" and c.isprintable())[:SAY_MAX].strip()
    return first, say


def main():
    state = read_json(STATE, None)
    if not isinstance(state, dict) or not isinstance(state.get("last_id"), int):
        # Первый запуск: всё, что уже лежит в outbox, считаем отвеченным.
        old = [r.get("id", 0) for r in read_json(OUTBOX, []) if isinstance(r, dict)]
        state = {"last_id": max(old, default=0), "day": "", "count": 0}
        write_json_atomic(STATE, state)
    log(f"помощник запущен; папка мода: {DATA}")
    models = {}
    replies = read_json(INBOX, [])
    if not isinstance(replies, list):
        replies = []
    while True:
        requests = read_json(OUTBOX, [])
        if not isinstance(requests, list):
            requests = []
        requests = [r for r in requests if isinstance(r, dict) and type(r.get("id")) is int
                    and 0 < r["id"] < 2**53]
        if requests and max(r["id"] for r in requests) < state["last_id"]:
            log("номера в outbox меньше прежних — мир сброшен? начинаю счёт заново")
            state["last_id"] = min(r["id"] for r in requests) - 1
        fresh = sorted(
            (r for r in requests if r["id"] > state["last_id"]),
            key=lambda r: r["id"],
        )
        for req in fresh:
            name = str(req.get("agent", "Агент"))[:16]
            text = str(req.get("text", ""))[:300]
            today = datetime.date.today().isoformat()
            if state.get("day") != today or not isinstance(state.get("count"), int):
                state["day"], state["count"] = today, 0
            if state["count"] >= DAILY_LIMIT:
                action, say = "none", "Я устал, поговорим завтра."
            else:
                state["count"] += 1
                model = models.get(name) or models.setdefault(name, Model(name))
                t0 = time.time()
                answer = model.ask(text)
                action, say = parse_reply(answer) if answer is not None else ("none", "Не расслышал, повтори.")
                log(f"#{req['id']} {name}: «{text}» → {action} «{say}» ({time.time() - t0:.1f} с)")
            replies = (replies + [{"id": req["id"], "action": action, "say": say}])[-INBOX_KEEP:]
            write_json_atomic(INBOX, replies)
            state["last_id"] = req["id"]
            write_json_atomic(STATE, state)
        time.sleep(POLL)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(0)
