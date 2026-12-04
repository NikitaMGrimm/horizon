"""Makes the next catalog of Horizon's download mirror (launcher/src/mirror_catalog.rs) in a staging
folder: the previous catalog's entries, with what is added and dropped, and the seq one higher. Every
new file is copied into the stage under the path the catalog gives it, and MANIFEST.tsv lists every
file to upload (sha256, size, path). The catalog is unsigned: sign it with sign_catalog.sh, then check
it with verify_catalog.py. See tools/mirror/RUNBOOK.md.

  python3 tools/mirror/make_catalog.py --stage STAGE --state RECORD (--previous catalog.json | --first)
      [--base https://dl.playhorizon.dev]...
      [--build TAG --commit FULL --title TITLE --published 2026-12-03T18:00:00Z [--notes FILE] DIR]...
      [--sdk COMMIT DIR]... [--tool TAG DIR]... [--objects TSV]... [--drop TAG]... [--seq N]

Every file goes to objects/<sha256>, so a path never changes its bytes: a later catalog can give a
release a new file (an SDK's packages for another system, with its new sdk.json) without touching
what earlier catalogs point at. To add files to a release already listed, pass its folder again with
every file it has now: the release is listed anew from that folder. A release's files are listed
under their names, an object (a file of a hidden repository) under its address: TSV lines are `<url>\t<local file>`. The registry's index is one: its address is
https://horizon-rust.github.io/horizon-mods/index.json.

RECORD is the signer's own record of the last catalog published ("<seq> <sha256>" of its exact bytes,
written by verify_catalog.py --record, never read from the mirror). The previous catalog is taken only
if it is the recorded one and signed by a key in the list; the seq is the recorded one plus one (--seq
may only go higher). With no record, --first makes the first catalog, from nothing.
"""
import argparse
import datetime
import json
import os
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import catalog_rules as rules  # noqa: E402
import verify_catalog  # noqa: E402

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def stage_file(stage, src, path):
    to = os.path.join(stage, *path.split("/"))
    os.makedirs(os.path.dirname(to), exist_ok=True)
    if os.path.abspath(src) != os.path.abspath(to):
        shutil.copyfile(src, to)
    return {"path": path, "size": os.path.getsize(to), "sha256": rules.sha256_file(to)}


def release_files(stage, folder, tag):
    files = []
    for name in sorted(os.listdir(folder)):
        src = os.path.join(folder, name)
        if os.path.isfile(src):
            f = stage_file(stage, src, f"objects/{rules.sha256_file(src)}")
            files.append({"name": name, **f})
    if not files:
        sys.exit(f"{folder}: no files")
    return files


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--stage", required=True)
    p.add_argument("--state", required=True, help="the signer's record of the last catalog published")
    before = p.add_mutually_exclusive_group(required=True)
    before.add_argument("--previous", help="the catalog the record names")
    before.add_argument("--first", action="store_true", help="the first catalog: no record may exist yet")
    p.add_argument("--keys", default=verify_catalog.KEYS)
    p.add_argument("--openssl", default=os.environ.get("OPENSSL", "openssl"))
    p.add_argument("--base", action="append", default=None)
    p.add_argument("--build", nargs=1, action="append", default=[], metavar="TAG")
    p.add_argument("--commit", action="append", default=[])
    p.add_argument("--title", action="append", default=[])
    p.add_argument("--published", action="append", default=[])
    p.add_argument("--notes", action="append", default=[])
    p.add_argument("--build-dir", action="append", default=[])
    p.add_argument("--sdk", nargs=2, action="append", default=[], metavar=("COMMIT", "DIR"))
    p.add_argument("--tool", nargs=2, action="append", default=[], metavar=("TAG", "DIR"))
    p.add_argument("--objects", action="append", default=[])
    p.add_argument("--drop", action="append", default=[])
    p.add_argument("--seq", type=int)
    p.add_argument("--repo", default=REPO, help="the Horizon checkout the launcher was built from")
    a = p.parse_args()
    try:
        if a.first:
            record = verify_catalog.read_record(a.state)
            if record is not None:
                sys.exit(f"refused: --first, but {a.state} records seq {record[0]} already")
            record, previous = (0, None), None
        else:
            record, previous = verify_catalog.authenticated_previous(
                a.previous, a.state, verify_catalog.keys_in(a.keys), a.openssl)
    except verify_catalog.Refused as e:
        sys.exit(f"refused: {e}")
    if a.seq is not None and a.seq <= record[0]:
        sys.exit(f"refused: --seq {a.seq} is not above the recorded seq {record[0]}")
    os.makedirs(a.stage, exist_ok=True)
    # The previous catalog's files are on the mirror already; they are listed, not staged.
    catalog = json.loads(json.dumps(previous)) if previous else {
        "format": rules.FORMAT, "bases": [], "releases": [], "objects": []}
    catalog["seq"] = a.seq if a.seq is not None else record[0] + 1
    catalog["issued_at"] = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    if a.base is not None:
        catalog["bases"] = a.base
    catalog["releases"] = [r for r in catalog["releases"] if r["tag"] not in a.drop]
    catalog["releases"] = [r for r in catalog["releases"]
                           if not (r["tag"].startswith("sdk-") and f"sdk-{r['tag'][4:]}" in a.drop)]
    tags = [b[0] for b in a.build]
    if not (len(tags) == len(a.commit) == len(a.title) == len(a.published) == len(a.build_dir)):
        sys.exit("each --build needs its --commit, --title, --published and --build-dir")
    notes = a.notes + [None] * (len(tags) - len(a.notes))
    for tag, commit, title, published, folder, note in zip(tags, a.commit, a.title, a.published, a.build_dir, notes):
        build = {"title": title, "published_at": published, "commit": commit,
                 "notes": open(note, encoding="utf-8").read() if note else ""}
        catalog["releases"] = [r for r in catalog["releases"] if r["tag"] != tag]
        catalog["releases"].append({"tag": tag, "build": build, "files": release_files(a.stage, folder, tag)})
    for commit, folder in a.sdk:
        tag = f"sdk-{commit}"
        catalog["releases"] = [r for r in catalog["releases"] if r["tag"] != tag]
        catalog["releases"].append({"tag": tag, "files": release_files(a.stage, folder, tag)})
    for tag, folder in a.tool:
        catalog["releases"] = [r for r in catalog["releases"] if r["tag"] != tag]
        catalog["releases"].append({"tag": tag, "files": release_files(a.stage, folder, tag)})
    for tsv in a.objects:
        with open(tsv, encoding="utf-8") as f:
            for line in f:
                if not line.strip():
                    continue
                url, src = line.rstrip("\n").split("\t")
                digest = rules.sha256_file(src)
                f_ = stage_file(a.stage, src, f"objects/{digest}")
                catalog["objects"] = [o for o in catalog["objects"] if o["url"] != url]
                catalog["objects"].append({"url": url, **f_})
    why = rules.check(catalog, a.repo)
    if why:
        sys.exit(f"refused: {why}")
    for name in ("catalog.json.sig", "catalog.json"):
        if os.path.exists(os.path.join(a.stage, name)):
            os.remove(os.path.join(a.stage, name))
    missing, _ = verify_catalog.unstaged(catalog, a.stage, previous)
    if missing:
        sys.exit(f"refused: {missing[0]}")
    raw = json.dumps(catalog, indent=1, ensure_ascii=False).encode("utf-8") + b"\n"
    with open(os.path.join(a.stage, "catalog.json"), "wb") as f:
        f.write(raw)
    staged = []
    for path, size, digest in rules.listed_files(catalog):
        local = os.path.join(a.stage, *path.split("/"))
        if os.path.exists(local):
            if os.path.getsize(local) != size or rules.sha256_file(local) != digest:
                sys.exit(f"{local}: not the listed bytes")
            staged.append((digest, size, path))
    staged.append((rules.sha256_file(os.path.join(a.stage, "catalog.json")), len(raw), "catalog.json"))
    with open(os.path.join(a.stage, "MANIFEST.tsv"), "w", encoding="utf-8", newline="\n") as f:
        for digest, size, path in sorted(set(staged), key=lambda x: x[2]):
            f.write(f"{digest}\t{size}\t{path}\n")
    print(f"catalog seq {catalog['seq']}: {len(catalog['releases'])} releases, {len(catalog['objects'])} objects; "
          f"{len(staged)} files staged in {a.stage} (MANIFEST.tsv). Sign it next: sign_catalog.sh.")


if __name__ == "__main__":
    main()
