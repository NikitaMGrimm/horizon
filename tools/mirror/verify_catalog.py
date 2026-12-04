"""Checks a catalog of Horizon's download mirror as a launcher would before anything is uploaded or
after: its signature (catalog.json.sig beside it) by a key in the mirror key list, the catalog rules
(catalog_rules.py, as launcher/src/mirror_catalog.rs), a seq above the last one published, and every
listed file, in a staging folder or on the mirror itself. Uses only Python and OpenSSL.

  python3 tools/mirror/verify_catalog.py STAGE/catalog.json [--stage STAGE | --mirror URL]
      [--state RECORD [--previous catalog.json | --first] [--record]] [--above SEQ]
      [--keys launcher/release-mirror/mirror-launcher-keys.txt]

RECORD is the signer's own record of the last catalog published: one line "<seq> <sha256>" of its exact
bytes, kept by the signer and never read from the mirror (see RUNBOOK.md). With it, the seq must be
above the recorded one. A listed file missing from the stage passes only if the previous catalog lists
the same bytes under the same path, and that catalog is the recorded one, signed by a listed key.
--record, once every check holds, keeps this catalog and its signature beside RECORD, then advances
RECORD to it.
"""
import argparse
import base64
import hashlib
import os
import subprocess
import sys
import tempfile
import urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import catalog_rules as rules  # noqa: E402

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
KEYS = os.path.join(REPO, "launcher", "release-mirror", "mirror-launcher-keys.txt")
# An Ed25519 public key's SubjectPublicKeyInfo, before its 32 bytes.
SPKI = bytes.fromhex("302a300506032b6570032100")


class Refused(Exception):
    pass


def keys_in(path):
    out = []
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if line and not line.startswith("#"):
                out.append(base64.b64decode(line))
    return out


def signed_by(raw, signature_text, keys, openssl):
    """The keys (base64) that signed the catalog, by OpenSSL."""
    found = []
    with tempfile.TemporaryDirectory() as work:
        message = os.path.join(work, "message")
        with open(message, "wb") as f:
            f.write(rules.DOMAIN + raw)
        for n, line in enumerate(signature_text.splitlines()):
            try:
                sig = base64.b64decode(line.strip(), validate=True)
            except Exception:
                continue
            sig_file = os.path.join(work, f"sig{n}")
            with open(sig_file, "wb") as f:
                f.write(sig)
            for k, key in enumerate(keys):
                pub = os.path.join(work, f"key{k}.der")
                with open(pub, "wb") as f:
                    f.write(SPKI + key)
                r = subprocess.run([openssl, "pkeyutl", "-verify", "-pubin", "-inkey", pub, "-keyform", "DER",
                                    "-rawin", "-in", message, "-sigfile", sig_file], capture_output=True)
                if r.returncode == 0:
                    found.append(base64.b64encode(key).decode())
    return found


def signature_of(path):
    sig = path + ".sig"
    return open(sig, encoding="utf-8").read() if os.path.exists(sig) else ""


def read_record(path):
    """(seq, sha256) of the signer's record at `path`, or None if there is none."""
    try:
        with open(path, encoding="utf-8") as f:
            text = f.read()
    except FileNotFoundError:
        return None
    parts = text.split()
    if len(parts) != 2 or not parts[0].isdigit() or not rules.SHA.match(parts[1]) or text != f"{parts[0]} {parts[1]}\n":
        raise Refused(f"{path} is not a record (\"<seq> <sha256>\")")
    return int(parts[0]), parts[1]


def write_durable(path, data):
    work = f"{path}.{os.getpid()}.partial"
    with open(work, "wb") as f:
        f.write(data)
        f.flush()
        os.fsync(f.fileno())
    os.replace(work, path)


def authenticated_previous(previous, state, keys, openssl):
    """The catalog at `previous`, only if it is the one the signer's record at `state` names (its seq
    and the SHA-256 of its exact bytes) and is signed by one of `keys`."""
    record = read_record(state)
    if record is None:
        raise Refused(f"no record at {state}: the first catalog is made with --first; after that the record "
                      "is the last signer's (RUNBOOK.md), never the mirror's")
    raw, catalog = rules.load(previous)
    got = (catalog.get("seq"), hashlib.sha256(raw).hexdigest())
    if got != record:
        raise Refused(f"{previous} is seq {got[0]} with SHA-256 {got[1]}, not the recorded seq {record[0]} "
                      f"with SHA-256 {record[1]}: not the catalog last published")
    if not signed_by(raw, signature_of(previous), keys, openssl):
        raise Refused(f"{previous} is not signed by a key in the list")
    return record, catalog


def unstaged(catalog, stage, inherited):
    """The listed files not in `stage` that the authenticated previous catalog doesn't list with the same
    bytes, and the count of those it does (on the mirror already)."""
    known = set(rules.listed_files(inherited)) if inherited else set()
    bad, published = [], 0
    for path, size, digest in sorted(set(rules.listed_files(catalog))):
        if os.path.exists(os.path.join(stage, *path.split("/"))):
            continue
        if (path, size, digest) in known:
            published += 1
        else:
            bad.append(f"{path}: listed, but neither staged nor in the recorded previous catalog")
    return bad, published


def fetch(url, cap):
    req = urllib.request.Request(url, headers={"User-Agent": "horizon-mirror-verify"})
    with urllib.request.urlopen(req, timeout=60) as r:
        h, n = hashlib.sha256(), 0
        while True:
            chunk = r.read(1 << 20)
            if not chunk:
                return n, h.hexdigest()
            n += len(chunk)
            if n > cap:
                return n, None
            h.update(chunk)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("catalog")
    where = p.add_mutually_exclusive_group()
    where.add_argument("--stage")
    where.add_argument("--mirror")
    p.add_argument("--state", help="the signer's record of the last catalog published")
    before = p.add_mutually_exclusive_group()
    before.add_argument("--previous", help="the catalog the record names (staged files it lists may be left out)")
    before.add_argument("--first", action="store_true", help="the first catalog: no record may exist yet")
    p.add_argument("--record", action="store_true", help="advance the record to this catalog once it holds")
    p.add_argument("--above", type=int, default=0, help="the seq last published: this one must be higher")
    p.add_argument("--keys", default=KEYS)
    p.add_argument("--repo", default=REPO)
    p.add_argument("--openssl", default=os.environ.get("OPENSSL", "openssl"))
    a = p.parse_args()
    if (a.record or a.previous or a.first) and not a.state:
        sys.exit("--record, --previous and --first need --state")
    keys = keys_in(a.keys)
    raw, catalog = rules.load(a.catalog)
    digest = hashlib.sha256(raw).hexdigest()
    bad = []
    signers = signed_by(raw, signature_of(a.catalog), keys, a.openssl)
    print(f"signature: {'signed by ' + ', '.join(signers) if signers else 'NOT signed by a mirror key'}")
    if not signers:
        bad.append("not signed by a key in the list")
    why = rules.check(catalog, a.repo)
    print(f"rules: {why or 'all hold'}")
    if why:
        bad.append(why)
    seq = catalog.get("seq", 0)
    print(f"seq {seq}, issued {catalog.get('issued_at')}, "
          f"{len(catalog.get('releases', []))} releases, {len(catalog.get('objects', []))} objects")
    record, inherited, recorded = None, None, False
    try:
        if a.state:
            record = read_record(a.state)
            if a.first and record is not None:
                raise Refused(f"--first, but {a.state} records seq {record[0]} already")
            if record is None and not a.first:
                raise Refused(f"no record at {a.state}: pass --first for the first catalog")
            if a.previous:
                record, inherited = authenticated_previous(a.previous, a.state, keys, a.openssl)
            recorded = record == (seq, digest)
            if record is not None and not recorded:
                if seq == record[0]:
                    bad.append(f"seq {seq} is recorded with other bytes ({record[1]})")
                elif seq < record[0]:
                    bad.append(f"seq {seq} is not above the recorded seq {record[0]}")
    except Refused as e:
        bad.append(str(e))
    if seq <= a.above and not recorded:
        bad.append(f"seq {seq} is not above {a.above}")
    files = sorted(set(rules.listed_files(catalog)))
    if a.stage:
        missing, published = unstaged(catalog, a.stage, inherited)
        bad += missing
        for path, size, digest_ in files:
            local = os.path.join(a.stage, *path.split("/"))
            if os.path.exists(local) and (os.path.getsize(local), rules.sha256_file(local)) != (size, digest_):
                bad.append(f"{path}: not the listed bytes")
        print(f"files: {len(files)} listed, {len(files) - len(missing) - published} checked in the stage"
              + (f", {published} in the recorded previous catalog (published before)" if published else ""))
    elif a.mirror:
        for path, size, digest_ in files:
            try:
                got = fetch(f"{a.mirror.rstrip('/')}/{path}", size)
            except Exception as e:  # noqa: BLE001
                bad.append(f"{path}: {e}")
                continue
            if got != (size, digest_):
                bad.append(f"{path}: not the listed bytes")
        print(f"files: {len(files)} listed, all read from the mirror")
    elif a.record:
        bad.append("--record needs --stage or --mirror: the files are checked first")
    for b in bad:
        print(f"REFUSED: {b}")
    if bad:
        sys.exit(1)
    if a.record and not recorded:
        keep = os.path.dirname(os.path.abspath(a.state))
        for name, data in (("catalog.json.sig", signature_of(a.catalog).encode("utf-8")), ("catalog.json", raw)):
            write_durable(os.path.join(keep, name), data)
        # Last: the record names the catalog kept beside it.
        write_durable(a.state, f"{seq} {digest}\n".encode())
        print(f"recorded: seq {seq}, {digest} in {a.state}; the catalog is kept beside it")
    elif a.record:
        print(f"recorded already: seq {seq}")


if __name__ == "__main__":
    main()
