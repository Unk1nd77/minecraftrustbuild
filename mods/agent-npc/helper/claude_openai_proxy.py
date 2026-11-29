#!/usr/bin/env python3
"""Прокладка «OpenAI-совместимый адрес → claude -p по подписке» для Mindcraft (проба, 27.11).

Mindcraft умеет ходить к модели по OpenAI-совместимому адресу (`chat.completions`). Ключа API у
владельца нет, есть подписка Claude — поэтому каждый запрос отдаём `claude -p` (без инструментов,
без настроек проекта). Эмбеддинги (поиск похожих примеров в Mindcraft) — простые: слова → хеш-вектор.

Запуск: python3 mods/agent-npc/helper/claude_openai_proxy.py   (слушает только 127.0.0.1:8765)
Переменные: PROXY_MODEL (sonnet), PROXY_PORT (8765).

Рецепт (28.11): слово владельца «успех» в чате — модель так же разбирает журнал и записывает себе рецепт
того, что сработало (в том же файле, kind=recipe, в подсказке отдельным списком).

Уроки (27.11): при провале — смерть бота («You died at…»), слово владельца «провал» в чате или
POST /lesson (так зовёт reset_skyblock.sh перед откатом) — модель получает журнал своих последних
действий и сама выводит одно правило себе. Правила лежат в ~/.cache/agent_npc/lessons.json и
дописываются в системную подсказку каждого запроса бота. Код уроков не придумывает — только модель.
"""
import hashlib
import json
import math
import os
import re
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODEL = os.environ.get("PROXY_MODEL", "sonnet")
# Запасная модель, если фильтр безопасности отказал основной (бывает и на обычном тексте).
FALLBACK_MODEL = os.environ.get("PROXY_FALLBACK_MODEL", "opus")
REFUSED_TEXT = "Не понял, скажи иначе."
PORT = int(os.environ.get("PROXY_PORT", "8765"))
RUN_DIR = os.path.expanduser("~/.cache/agent_npc/run")
TIMEOUT = 120
DIM = 256
OWNER = os.environ.get("BOT_OWNER", "Unk1nd77")
LESSONS_FILE = os.path.expanduser("~/.cache/agent_npc/lessons.json")
MAX_LESSONS = 40
_last_convo = []          # последний разговор бота (сообщения Mindcraft), для разбора провала
_lock = threading.Lock()
_seen_triggers = set()
_last_reflect = 0.0


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, flush=True)


def as_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):  # [{type:text,text:...}]
        return "\n".join(c.get("text", "") for c in content if isinstance(c, dict))
    return str(content)


def load_lessons():
    try:
        with open(LESSONS_FILE, encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return []


def lessons_text():
    items = load_lessons()
    rules = [x for x in items if x.get("kind") != "recipe"]
    recipes = [x for x in items if x.get("kind") == "recipe"]
    out = ""
    if rules:
        out += ("\n\nТвои уроки из прошлых провалов (ты сам их вывел; соблюдай, они важнее привычек):\n"
                + "\n".join(f"- {x['rule']}" for x in rules))
    if recipes:
        out += ("\n\nЧто у тебя уже получилось (твой рецепт, ты сам его записал после успеха; повторяй его):\n"
                + "\n".join(f"- {x['rule']}" for x in recipes))
    return out


def is_bot_request(messages):
    """Запрос «разговорного» мозга бота (не сводка памяти и не другое)."""
    first = as_text(messages[0].get("content", "")) if messages else ""
    return "Minecraft bot named" in first and "Summarize your old memory" not in first


def success_in(messages):
    """Слово владельца «успех» в последнем сообщении."""
    if not messages:
        return None
    last = as_text(messages[-1].get("content", ""))
    if re.search(rf"(^|\n){re.escape(OWNER)}:\s*успех\b", last, re.IGNORECASE):
        return "хозяин сказал «успех» — миссия выполнена"
    return None


def failure_in(messages):
    """Провал в последнем сообщении: смерть бота или слово владельца «провал»."""
    if not messages:
        return None
    last = as_text(messages[-1].get("content", ""))
    if "You died at position" in last:
        return "бот погиб: " + last[:300]
    if re.search(rf"(^|\n){re.escape(OWNER)}:\s*провал\b", last, re.IGNORECASE):
        return "хозяин сказал «провал» — миссия провалена"
    return None


def reflect(reason, messages, success=False):
    """Модель сама разбирает провал (или успех) и выводит одно правило (или рецепт); код только сохраняет ответ."""
    convo = "\n\n".join(f"[{m.get('role')}] {as_text(m.get('content', ''))[:1500]}"
                         for m in messages[1:][-30:])
    old = "\n".join(f"- {x['rule']}" for x in load_lessons()) or "(пока нет)"
    if success:
        system = ("Ты — бот Minecraft по имени Aleks. Только что у тебя получилось выполнить миссию. Ниже — журнал "
                  "твоих последних сообщений, команд и их результатов. Найди, какие ТВОИ действия и в каком порядке "
                  "привели к успеху, и запиши себе ОДИН короткий рецепт (до 300 знаков, по-русски). Пиши не шаги и не "
                  "команды, а ПРИНЦИП: как было устроено то, что сработало, и почему оно сработало, — чтобы ты мог "
                  "повторить это в любом другом месте. Без точных координат. Если в описании успеха есть, что стоит "
                  "вокруг клетки, опирайся на это: журнал мог не застать, как ты строил. "
                  "Если из журнала не видно, что сработало, ответь ровно: НЕТ.\n\nТвои уроки и рецепты:\n" + old)
        msgs = [{"role": "system", "content": system},
                {"role": "user", "content": f"Успех: {reason}\n\nЖурнал:\n{convo}\n\nТвой рецепт:"}]
        return _save_reflection(reason, msgs, "recipe")
    system = ("Ты — бот Minecraft по имени Aleks. Только что случился провал. Ниже — журнал твоих последних "
              "сообщений, команд и их результатов. Найди, какие ТВОИ действия (или их отсутствие) привели к "
              "провалу, и выведи себе ОДНО короткое правило на будущее (до 200 знаков, по-русски): общее, "
              "о том, как действовать, а не про координаты. Не повторяй уже имеющиеся уроки. Если причина "
              "не в твоих действиях или нового урока нет — ответь ровно: НЕТ.\n\nУже есть уроки:\n" + old)
    msgs = [{"role": "system", "content": system},
            {"role": "user", "content": f"Провал: {reason}\n\nЖурнал:\n{convo}\n\nТвоё правило:"}]
    return _save_reflection(reason, msgs, "rule")


def _save_reflection(reason, msgs, kind):
    text, stop = ask_claude(msgs)
    rule = text.strip().strip('"').strip()
    log(f"разбор {'успеха' if kind == 'recipe' else 'провала'} ({reason[:60]}): {rule[:200]!r}")
    if stop == "refusal" or not rule or rule.upper().startswith("НЕТ") or rule.startswith("API Error"):
        return None
    rule = rule[:300]
    with _lock:
        items = load_lessons()
        rec = {"rule": rule, "reason": reason[:200], "at": time.strftime("%Y-%m-%d %H:%M")}
        if kind == "recipe":
            rec["kind"] = "recipe"
        items.append(rec)
        items = items[-MAX_LESSONS:]
        os.makedirs(os.path.dirname(LESSONS_FILE), exist_ok=True)
        with open(LESSONS_FILE, "w", encoding="utf-8") as f:
            json.dump(items, f, ensure_ascii=False, indent=1)
    return rule


def reflect_later(reason, messages, success=False):
    threading.Thread(target=reflect, args=(reason, list(messages), success), daemon=True).start()


def ask_claude(messages, model=MODEL):
    system = "\n\n".join(as_text(m.get("content", "")) for m in messages if m.get("role") == "system")
    convo = []
    for m in messages:
        role = m.get("role")
        if role == "system":
            continue
        who = {"user": "Пользователь/игра", "assistant": "Ты (бот)"}.get(role, role)
        convo.append(f"[{who}]\n{as_text(m.get('content', ''))}")
    prompt = "\n\n".join(convo) + "\n\n[Ты (бот)]\n"
    os.makedirs(RUN_DIR, exist_ok=True)
    cmd = ["claude", "-p", "--model", model, "--setting-sources", "", "--strict-mcp-config",
           "--tools", "", "--no-session-persistence", "--output-format", "json"]
    if system:
        cmd += ["--system-prompt", system]
    r = subprocess.run(cmd, input=prompt, capture_output=True, text=True, timeout=TIMEOUT, cwd=RUN_DIR)
    try:
        d = json.loads(r.stdout)
        return str(d.get("result", "")), d.get("stop_reason")
    except ValueError:
        return r.stdout.strip() or r.stderr.strip()[:300], "error"


def embed(text):
    v = [0.0] * DIM
    for w in re.findall(r"\w+", text.lower()):
        h = int(hashlib.md5(w.encode()).hexdigest(), 16)
        v[h % DIM] += 1.0
    n = math.sqrt(sum(x * x for x in v)) or 1.0
    return [x / n for x in v]


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def send(self, code, obj):
        body = json.dumps(obj, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.rstrip("/").endswith("/models"):
            return self.send(200, {"object": "list", "data": [{"id": MODEL, "object": "model"}]})
        self.send(404, {"error": "not found"})

    def do_POST(self):
        n = int(self.headers.get("content-length", 0))
        try:
            req = json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            return self.send(400, {"error": "bad json"})
        if self.path.rstrip("/").endswith("/embeddings"):
            inp = req.get("input", "")
            items = inp if isinstance(inp, list) else [inp]
            return self.send(200, {"object": "list", "model": "hash",
                                   "data": [{"object": "embedding", "index": i, "embedding": embed(str(t))}
                                            for i, t in enumerate(items)]})
        if self.path.rstrip("/").endswith("/chat/completions"):
            t = time.time()
            messages = req.get("messages", [])
            if is_bot_request(messages):
                global _last_convo
                _last_convo = messages
                won = success_in(messages)
                why = won or failure_in(messages)
                key = hashlib.md5(as_text(messages[-1].get("content", "")).encode()).hexdigest() if why else None
                global _last_reflect
                # Один провал (успех) — один разбор: Mindcraft может прислать то же событие в двух запросах подряд.
                if why and key not in _seen_triggers and time.time() - _last_reflect > 60:
                    _seen_triggers.add(key)
                    _last_reflect = time.time()
                    reflect_later(why, messages, success=bool(won))
                extra = lessons_text()
                if extra:
                    messages = [dict(messages[0], content=as_text(messages[0].get("content", "")) + extra)] + messages[1:]
            try:
                try:
                    text, stop = ask_claude(messages)
                except subprocess.TimeoutExpired:
                    text, stop = "", "timeout"
                # Модель затормозила или ответила пустотой: пустой ответ Mindcraft считает «делать нечего»
                # и встаёт, поэтому один раз переспрашиваем.
                if not text.strip():
                    log(f"пустой ответ ({stop}); переспрашиваю")
                    text, stop = ask_claude(messages)
                # Отказ фильтра: один раз спросить запасную модель; текст ошибки в игру не отдаём.
                if stop == "refusal" or text.startswith("API Error"):
                    log(f"отказ ({stop}): {text[:120]!r}; спрашиваю {FALLBACK_MODEL}")
                    text, stop = ask_claude(messages, FALLBACK_MODEL)
                    if stop == "refusal" or text.startswith("API Error"):
                        text, stop = REFUSED_TEXT, "refusal"
            except subprocess.TimeoutExpired:
                text, stop = "", "timeout"
            log(f"ответ за {time.time() - t:.1f} с ({stop}): {text[:120]!r}")
            return self.send(200, {"id": "cc", "object": "chat.completion", "model": MODEL,
                                   "choices": [{"index": 0, "finish_reason": "stop",
                                                "message": {"role": "assistant", "content": text}}],
                                   "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}})
        if self.path.rstrip("/").endswith("/lesson"):
            # Провал снаружи (например, откат мира): разобрать последний разговор бота.
            reason = str(req.get("reason", "мир откатили: хозяин счёл миссию проваленной"))[:200]
            if not _last_convo:
                return self.send(200, {"rule": None, "note": "разговора бота ещё не было"})
            return self.send(200, {"rule": reflect(reason, _last_convo, success=bool(req.get("success")))})
        self.send(404, {"error": "not found"})


if __name__ == "__main__":
    log(f"прокладка Claude ({MODEL}) на 127.0.0.1:{PORT}")
    try:
        ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
    except KeyboardInterrupt:
        sys.exit(0)
