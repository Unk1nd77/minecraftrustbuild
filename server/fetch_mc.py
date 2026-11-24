"""Скачивает официальные файлы Minecraft 26.3 и Java-рантайм Mojang в раскладке официального лаунчера.

Источники — только публичные адреса Mojang по https. Каждый файл сверяется по sha1 из манифестов,
манифесты — по sha1 из родительского манифеста; файл описания версии закреплён тем, который знает
Horizon (sha1 11f1aefe…). Список рантаймов (all.json) опирается на TLS.
Запуск: python3 -I fetch_mc.py <папка>
"""
import concurrent.futures as cf
import hashlib
import http.client
import json
import os
import platform
import re
import sys
import time
import urllib.parse
import urllib.request

VERSION_JSON_URL = (
    "https://piston-meta.mojang.com/v1/packages/11f1aefe473eefba0af62e3286c33b692807b2eb/26.3.json"
)
VERSION_JSON_SHA1 = "11f1aefe473eefba0af62e3286c33b692807b2eb"
RUNTIMES_URL = (
    "https://launchermeta.mojang.com/v1/products/java-runtime/"
    "2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json"
)
ALLOWED_HOSTS = {
    "piston-meta.mojang.com",
    "piston-data.mojang.com",
    "launchermeta.mojang.com",
    "launcher.mojang.com",
    "libraries.minecraft.net",
    "resources.download.minecraft.net",
}
USER_AGENT = {"User-Agent": "minecraftrustbuild-fetch"}
ATTEMPTS = 6
WORKERS = 4
CHUNK = 1 << 20
SHA1_RE = re.compile(r"^[0-9a-f]{40}$")
NETWORK_ERRORS = (OSError, http.client.HTTPException)


def check_url(url: str) -> str:
    parsed = urllib.parse.urlparse(url)
    if parsed.scheme != "https" or parsed.hostname not in ALLOWED_HOSTS:
        raise RuntimeError(f"адрес не с серверов Mojang: {url}")
    return url


def inside(root: str, *parts: str) -> str:
    path = os.path.realpath(os.path.join(root, *parts))
    base = os.path.realpath(root)
    if path != base and not path.startswith(base + os.sep):
        raise RuntimeError(f"путь выходит за пределы {root}: {os.path.join(*parts)}")
    return path


def get(url: str) -> bytes:
    check_url(url)
    last_error = None
    for attempt in range(ATTEMPTS):
        try:
            request = urllib.request.Request(url, headers=USER_AGENT)
            with urllib.request.urlopen(request, timeout=120) as response:
                return response.read()
        except NETWORK_ERRORS as error:
            last_error = error
            time.sleep(2 * (attempt + 1))
    raise RuntimeError(f"не скачалось после {ATTEMPTS} попыток: {url}: {last_error}")


def sha1_of(data: bytes) -> str:
    return hashlib.sha1(data).hexdigest()


def sha1_of_file(path: str) -> str:
    digest = hashlib.sha1()
    with open(path, "rb") as source:
        for block in iter(lambda: source.read(CHUNK), b""):
            digest.update(block)
    return digest.hexdigest()


def download_once(url: str, path: str, sha1: str) -> None:
    partial = path + ".part"
    digest = hashlib.sha1()
    request = urllib.request.Request(url, headers=USER_AGENT)
    with urllib.request.urlopen(request, timeout=120) as response, open(partial, "wb") as target:
        for block in iter(lambda: response.read(CHUNK), b""):
            digest.update(block)
            target.write(block)
    if digest.hexdigest() != sha1:
        os.remove(partial)
        raise RuntimeError(f"sha1 не совпал: {url}")
    os.replace(partial, path)


def fetch(url: str, path: str, sha1: str) -> None:
    if os.path.exists(path) and sha1_of_file(path) == sha1:
        return
    check_url(url)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    last_error = None
    for attempt in range(ATTEMPTS):
        try:
            download_once(url, path, sha1)
            return
        except NETWORK_ERRORS as error:
            last_error = error
            time.sleep(2 * (attempt + 1))
    raise RuntimeError(f"не скачалось после {ATTEMPTS} попыток: {url}: {last_error}")


def library_allowed(library: dict, os_name: str) -> bool:
    rules = library.get("rules")
    if not rules:
        return True
    allowed = False
    for rule in rules:
        rule_os = rule.get("os", {}).get("name")
        if rule_os in (None, os_name):
            allowed = rule["action"] == "allow"
    return allowed


def runtime_platform() -> tuple[str, str]:
    system = platform.system()
    machine = platform.machine().lower()
    if system == "Darwin":
        return "osx", "mac-os-arm64" if machine == "arm64" else "mac-os"
    if system == "Linux":
        return "linux", "linux-arm64" if machine in ("aarch64", "arm64") else "linux"
    raise RuntimeError(f"неподдерживаемая система: {system} {machine}")


def plan_jobs(root: str, version: dict, os_name: str) -> list[tuple[str, str, str]]:
    version_id = version["id"]
    downloads = version["downloads"]
    jobs = [
        (downloads["client"]["url"], inside(root, "versions", version_id, f"{version_id}.jar"),
         downloads["client"]["sha1"]),
        (downloads["server"]["url"], inside(root, "server.jar"), downloads["server"]["sha1"]),
    ]
    for library in version["libraries"]:
        artifact = library.get("downloads", {}).get("artifact")
        if artifact and library_allowed(library, os_name):
            jobs.append((artifact["url"], inside(root, "libraries", artifact["path"]), artifact["sha1"]))

    index = version["assetIndex"]
    index_raw = get(index["url"])
    if sha1_of(index_raw) != index["sha1"]:
        raise RuntimeError("sha1 индекса ресурсов не совпал")
    index_path = inside(root, "assets", "indexes", f"{index['id']}.json")
    os.makedirs(os.path.dirname(index_path), exist_ok=True)
    with open(index_path, "wb") as target:
        target.write(index_raw)
    for obj in json.loads(index_raw)["objects"].values():
        digest = obj["hash"]
        if not SHA1_RE.match(digest):
            raise RuntimeError(f"странный хеш ресурса: {digest!r}")
        url = f"https://resources.download.minecraft.net/{digest[:2]}/{digest}"
        jobs.append((url, inside(root, "assets", "objects", digest[:2], digest), digest))
    return jobs


def plan_runtime(root: str, component: str, platform_key: str) -> tuple[list, list, list, str]:
    runtime = json.loads(get(RUNTIMES_URL))[platform_key][component][0]
    manifest_raw = get(runtime["manifest"]["url"])
    if sha1_of(manifest_raw) != runtime["manifest"]["sha1"]:
        raise RuntimeError("sha1 манифеста Java-рантайма не совпал")
    files = json.loads(manifest_raw)["files"]
    runtime_root = inside(root, "runtime", component)
    jobs, directories, links = [], [], []
    for path, info in files.items():
        target = inside(runtime_root, path)
        if info["type"] == "file":
            raw = info["downloads"]["raw"]
            jobs.append((raw["url"], target, raw["sha1"]))
        elif info["type"] == "directory":
            directories.append(target)
        elif info["type"] == "link":
            inside(runtime_root, os.path.dirname(path), info["target"])
            links.append((info["target"], target))
    executables = [inside(runtime_root, p) for p, i in files.items() if i["type"] == "file" and i.get("executable")]
    return jobs, directories, links + [("exec", e) for e in executables], runtime_root


def main(root: str) -> None:
    os_name, platform_key = runtime_platform()
    version_raw = get(VERSION_JSON_URL)
    if sha1_of(version_raw) != VERSION_JSON_SHA1:
        raise RuntimeError("файл описания 26.3 не совпал с закреплённым")
    version = json.loads(version_raw)
    version_path = inside(root, "versions", version["id"], f"{version['id']}.json")
    os.makedirs(os.path.dirname(version_path), exist_ok=True)
    with open(version_path, "wb") as target:
        target.write(version_raw)

    jobs = plan_jobs(root, version, os_name)
    runtime_jobs, directories, extras, runtime_root = plan_runtime(
        root, version["javaVersion"]["component"], platform_key
    )
    for directory in directories:
        os.makedirs(directory, exist_ok=True)
    with cf.ThreadPoolExecutor(WORKERS) as pool:
        list(pool.map(lambda job: fetch(*job), jobs + runtime_jobs))
    for first, second in extras:
        if first == "exec":
            os.chmod(second, 0o755)
        elif not os.path.lexists(second):
            os.makedirs(os.path.dirname(second), exist_ok=True)
            os.symlink(first, second)
    print(f"готово: файлов {len(jobs) + len(runtime_jobs)}, java в {runtime_root}")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("запуск: python3 -I fetch_mc.py <папка>")
    main(sys.argv[1])
