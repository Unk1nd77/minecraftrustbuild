#!/usr/bin/env python3
"""Прокладка «OpenAI-совместимый адрес → claude -p по подписке» для Mindcraft (проба, 27.11).

Mindcraft умеет ходить к модели по OpenAI-совместимому адресу (`chat.completions`). Ключа API у
владельца нет, есть подписка Claude — поэтому каждый запрос отдаём `claude -p` (без инструментов,
без настроек проекта). Эмбеддинги (поиск похожих примеров в Mindcraft) — простые: слова → хеш-вектор.

Запуск: python3 mods/agent-npc/helper/claude_openai_proxy.py   (слушает только 127.0.0.1:8765)
Переменные: PROXY_MODEL (sonnet), PROXY_PORT (8765).
"""
import hashlib
import json
import math
import os
import re
import subprocess
import sys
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


def log(msg):
    print(time.strftime("%H:%M:%S"), msg, flush=True)


def as_text(content):
    if isinstance(content, str):
        return content
    if isinstance(content, list):  # [{type:text,text:...}]
        return "\n".join(c.get("text", "") for c in content if isinstance(c, dict))
    return str(content)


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
            try:
                text, stop = ask_claude(req.get("messages", []))
                # Отказ фильтра: один раз спросить запасную модель; текст ошибки в игру не отдаём.
                if stop == "refusal" or text.startswith("API Error"):
                    log(f"отказ ({stop}): {text[:120]!r}; спрашиваю {FALLBACK_MODEL}")
                    text, stop = ask_claude(req.get("messages", []), FALLBACK_MODEL)
                    if stop == "refusal" or text.startswith("API Error"):
                        text, stop = REFUSED_TEXT, "refusal"
            except subprocess.TimeoutExpired:
                text, stop = "", "timeout"
            log(f"ответ за {time.time() - t:.1f} с ({stop}): {text[:120]!r}")
            return self.send(200, {"id": "cc", "object": "chat.completion", "model": MODEL,
                                   "choices": [{"index": 0, "finish_reason": "stop",
                                                "message": {"role": "assistant", "content": text}}],
                                   "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}})
        self.send(404, {"error": "not found"})


if __name__ == "__main__":
    log(f"прокладка Claude ({MODEL}) на 127.0.0.1:{PORT}")
    try:
        ThreadingHTTPServer(("127.0.0.1", PORT), H).serve_forever()
    except KeyboardInterrupt:
        sys.exit(0)
