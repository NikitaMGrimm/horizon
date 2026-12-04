"""The rules of Horizon's mirror catalog, as launcher/src/mirror_catalog.rs applies them, for the
publishing tools (make_catalog.py, verify_catalog.py). The launcher's own check is the one that
counts for the rules: `horizon-launcher mirror-catalog --verify <stage>` runs it on a staged catalog.
Whether every listed file is staged or published before is verify_catalog.py's, with the signer's
record (--state)."""
import hashlib
import json
import os
import re

FORMAT = 1
DOMAIN = b"horizon mirror catalog v1\n"
FLOOR_DATE = "2026-11-22"
MAX_FILE = 512 * 1024 * 1024
MAX_BASES = 8
INDEX_URL = "https://horizon-rust.github.io/horizon-mods/index.json"
# release_mirror::FROZEN_PLACES: the addresses an object may have.
PLACES = (
    "https://horizon-rust.github.io/horizon-mods/",
    "https://github.com/horizon-rust/horizon-mods/releases/download/",
    "https://codeload.github.com/horizon-rust/horizon-mixins/tar.gz/",
    "https://codeload.github.com/horizon-rust/horizon/tar.gz/",
)
RESERVED = {"releases.json", "catalog.json", "catalog.json.sig", "launchers.json"}

BUILD_TAG = re.compile(r"^nightly-(\d{4}-\d{2}-\d{2})-([0-9a-f]{7,40})-mirror\.(0|[1-9]\d{0,8})$")
SDK_TAG = re.compile(r"^sdk-[0-9a-f]{40}$")
TOOL_TAG = re.compile(r"^mixins-tool-[0-9a-f]{12}-[0-9a-f]{12}$")
PATH_CHARS = re.compile(r"^[A-Za-z0-9._+/-]+$")
TIME = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
SHA = re.compile(r"^[0-9a-f]{64}$")
BASE = re.compile(r"^(https://|http://127\.0\.0\.1:|http://localhost:)[\x21-\x7e]+$")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def is_path(p):
    return (isinstance(p, str) and 0 < len(p) <= 512 and PATH_CHARS.match(p) is not None
            and all(c not in ("", ".", "..") for c in p.split("/")))


def reserved(p):
    return p in RESERVED or p.startswith("launcher@") or p.startswith("launcher%40")


def built_in(repo):
    """The paths the launcher's built-in table serves, and what each holds."""
    paths = {}
    mirror = os.path.join(repo, "launcher", "release-mirror")
    with open(os.path.join(mirror, "frozen.txt"), encoding="utf-8") as f:
        for line in f:
            parts = line.split()
            if len(parts) == 3:
                paths[parts[2]] = parts[0]
    for tag in os.listdir(mirror):
        folder = os.path.join(mirror, tag)
        if not os.path.isdir(folder):
            continue
        for name in os.listdir(folder):
            paths[f"{tag}/{name}"] = sha256_file(os.path.join(folder, name))
            if name == "SHA256SUMS":
                with open(os.path.join(folder, name), encoding="utf-8") as f:
                    for line in f:
                        if line.strip():
                            digest, listed = line.split(None, 1)
                            paths[f"{tag}/{listed.strip().lstrip('*')}"] = digest.lower()
    tags = {t for t in os.listdir(mirror) if os.path.isdir(os.path.join(mirror, t))}
    frozen_urls = {}
    for key, digest in paths.items():
        for place, prefix, suffix in (
            (PLACES[0], "mods/pages/", ""), (PLACES[1], "mods/releases/", ""),
            (PLACES[2], "source/horizon-mixins/", ".tar.gz"), (PLACES[3], "source/horizon/", ".tar.gz")):
            if key.startswith(prefix) and key.endswith(suffix):
                rest = key[len(prefix):len(key) - len(suffix) if suffix else None]
                frozen_urls[place + rest] = digest
    return paths, tags, frozen_urls


def check(catalog, repo):
    """Every rule the launcher applies to a catalog; the first one broken, else None."""
    if catalog.get("format") != FORMAT:
        return f"format is {catalog.get('format')!r}, the launcher reads {FORMAT}"
    if not isinstance(catalog.get("seq"), int) or catalog["seq"] < 1:
        return "seq is missing"
    if not TIME.match(str(catalog.get("issued_at", ""))):
        return "issued_at is not a UTC time"
    bases = catalog.get("bases", [])
    if len(set(bases)) > MAX_BASES or any(not BASE.match(b) or b.endswith("/") or len(b) > 256
                                          or any(c in b for c in '?#\\"') for b in bases):
        return "a base is not a base address"
    paths, built_in_tags, frozen_urls = built_in(repo)

    def claim(path, digest):
        if not is_path(path) or reserved(path):
            return f"{path!r} is not a path it may list"
        if paths.get(path, digest) != digest:
            return f"{path} is listed with other bytes than the file already there"
        paths[path] = digest
        return None

    def file_ok(f):
        if not isinstance(f.get("size"), int) or not 1 <= f["size"] <= MAX_FILE:
            return f"{f.get('path')} has no size up to the cap"
        if not SHA.match(str(f.get("sha256", ""))):
            return f"{f.get('path')}'s sha256 is not 64 lowercase hex digits"
        return None

    tags, dates, commits = set(), set(), set()
    for r in catalog.get("releases", []):
        tag = r.get("tag", "")
        if tag in built_in_tags or tag in tags:
            return f"{tag} is listed twice or is built in"
        tags.add(tag)
        m = BUILD_TAG.match(tag)
        if m:
            b = r.get("build") or {}
            date, short = m.group(1), m.group(2)
            commit = b.get("commit", "")
            if not (date > FLOOR_DATE and re.fullmatch(r"[0-9a-f]{40}", commit) and commit.startswith(short)
                    and str(b.get("title", "")).strip() and len(b["title"]) <= 200
                    and TIME.match(str(b.get("published_at", "")))):
                return f"{tag} is not a build it may list"
            if date in dates:
                return f"it lists two builds of {date}"
            dates.add(date)
            commits.add(commit)
        elif SDK_TAG.match(tag) or TOOL_TAG.match(tag):
            if r.get("build") is not None:
                return f"{tag} is not a game build"
        else:
            return f"{tag} is not a tag it may list"
        names = set()
        if not r.get("files"):
            return f"{tag} lists no file"
        for f in r["files"]:
            name = f.get("name", "")
            if not is_path(name) or "/" in name or name in names:
                return f"{tag} lists {name!r} twice or by a bad name"
            names.add(name)
            why = file_ok(f) or claim(f.get("path", ""), f["sha256"])
            if why:
                return why
    for r in catalog.get("releases", []):
        if SDK_TAG.match(r["tag"]) and r["tag"][4:] not in commits:
            return f"{r['tag']} is not the SDK of a build it lists"
    urls = set()
    for o in catalog.get("objects", []):
        url = o.get("url", "")
        if (not any(url.startswith(p) and len(url) > len(p) for p in PLACES) or url in urls
                or any(c in url for c in "?# \\") or len(url) > 512):
            return f"{url} is not an address it may list"
        urls.add(url)
        why = file_ok(o)
        if why:
            return why
        if url in frozen_urls and frozen_urls[url] != o["sha256"] and url != INDEX_URL:
            return f"{url} is built in with other bytes, and only the registry's index may change"
        why = claim(o.get("path", ""), o["sha256"])
        if why:
            return why
    return None


def listed_files(catalog):
    """(path, size, sha256) of every file the catalog lists."""
    for r in catalog.get("releases", []):
        for f in r["files"]:
            yield f["path"], f["size"], f["sha256"]
    for o in catalog.get("objects", []):
        yield o["path"], o["size"], o["sha256"]


def load(path):
    with open(path, "rb") as f:
        raw = f.read()
    return raw, json.loads(raw)
