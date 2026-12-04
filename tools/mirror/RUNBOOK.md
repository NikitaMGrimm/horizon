# Horizon's download mirror: cutting a version

This runbook is for a council member who holds a **mirror key** and a token for the mirror's bucket. It covers three jobs:

- publishing new content (a game build, its mod SDK, the registry index, mod files, sources) through the signed catalog;
- publishing a mirror launcher update;
- adding a signer.

Everything here applies only while GitHub hides the horizon-rust organisation. Launchers use the mirror only then (`release_mirror::gate_open`). Once GitHub shows the org again, launchers go back to GitHub and ignore the mirror.

## What the catalog can and can't do

- **What it does:** `catalog.json` at the mirror root lists files by relative path, with size and SHA-256. Mirror launchers (0.2.109-mirror.3 and later) read it and use what it lists.
  - **Game builds** (`nightly-<date>-<commit7>-mirror.<n>`) become the normal game update.
  - **Their SDKs** (`sdk-<commit>`) serve native mod builds.
  - **The mixins tool** release (`mixins-tool-…`).
  - **Objects:** a file of a hidden repository, by the address the launcher asks for. Examples: the registry index, mod files, icons, and the source archives on codeload.
- **Signature:** the catalog counts only with `catalog.json.sig`. That file holds signature lines over `horizon mirror catalog v1\n` + the exact bytes of `catalog.json`, by a key in `launcher/release-mirror/mirror-launcher-keys.txt`.
- **seq:** each launcher remembers the highest `seq` it has taken. A lower seq, or the same seq with other bytes, is refused, and the launcher keeps the last catalog it took.
- **Floor:**
  - No build dated on or before 2026-11-22 can be listed.
  - Built-in tags (`nightly`, `v0.2.97`, `sdk-f1bb66f…`) can't be relisted.
  - No path the launcher's built-in table serves can be given other bytes.
  - The registry index is the only built-in address a catalog may override.
  - Only one build per date can be listed.
- **Every file is checked:** each one is read only up to its listed size and is refused unless its SHA-256 matches. Unlisted paths are never requested.
- **What you can't change this way:** the launcher itself (see "Mirror launcher update") and the list of keys.

## What you need

- **A checkout of Horizon** at the commit of the mirror launcher in use (branch `launcher/mirror-fallback`). The tools read the launcher's built-in table from it.
- **Python 3.10 or later and OpenSSL 3** (`openssl pkeyutl -rawin`).
- **Your mirror key** as base64 PKCS#8, held in a secret manager. Put it in the `MIRROR_KEY` environment variable for one command only: never in a file, never as an argument, never in shell history (start the command with a space, or use your secret manager's `run` wrapper).
  - It must be one of the public keys in `mirror-launcher-keys.txt` of the launchers players have. See "Adding a signer".
- **A bucket token** scoped to the mirror bucket only, and an S3 client (`rclone`, `aws s3`, or `wrangler r2 object put`). Delete the token afterwards.
- **A mirror launcher** for the final check: `horizon-launcher mirror-catalog --verify` applies the launcher's own rules.

## Rules that are easy to get wrong

1. **Anything signed with a real key is live as soon as it is on the mirror, under any path.**
   - A catalog uploaded to a staging prefix and copied to the root verifies on every launcher, if its seq is high enough.
   - Never sign a test catalog with a real key. Test with a test key and a launcher built with that key in `mirror-launcher-keys.txt`.
   - What you stage for a real test must be the exact bytes you publish.
2. **A signed mirror launcher version is spent.** Once `launcher@X.Y.Z-mirror.N` is signed with a real key, a rebuild is `mirror.N+1`, even if it was only uploaded to staging.
3. **Run staging tests in scratch homes:** `HORIZON_LAUNCHER_HOME`, `HORIZON_HOME`, `HORIZON_LAUNCHER_LOCATION_FILE` pointed at an empty folder. A catalog taken by your everyday launcher raises its remembered seq.
4. **Never overwrite a published path with other bytes.** Published launchers pin what they know. `make_catalog.py` puts every file at `objects/<sha256>` (content-addressed), so this holds as long as only its stage is uploaded.
5. **Don't request a path before uploading it.** The CDN caches a 404 for a few minutes, so the first check after the upload would fail.
6. **Seq only goes up, from your record.** To withdraw a build, publish the next seq without it. Players who installed it keep it, but nobody new is offered it.

## Publishing content through the catalog

**Your record.** Each signer keeps a folder of their own (`~/.horizon-mirror` below), never on the mirror:
- `record`: one line, `<seq> <sha256>`, the seq and the SHA-256 of the exact bytes of the last catalog published;
- `catalog.json` and `catalog.json.sig`: that catalog, as signed.

The tools take the previous catalog only if it is the one `record` names and is signed by a listed key, and the next seq comes from `record`. A catalog the mirror serves is never trusted on its own: a mirror that answers with a tampered or older catalog can't get its entries signed again. `verify_catalog.py --record` writes all three once a published catalog checks out.

**Another signer's record.** A second signer takes the folder from the last signer through the council's private channel, never from the mirror. The two compare the `record` line by voice or a signed message before it is used. Until then, the second signer can't make a catalog: `make_catalog.py` refuses to run without a record.

Run each block below as a script (`bash block.sh`), not pasted into an interactive shell. It stops at the first failed check.

```sh
# A. Make, sign and check the next catalog.
set -euo pipefail
KEEP=~/.horizon-mirror; STAGE=$KEEP/next
rm -rf "$STAGE"
# 1. The next catalog: the recorded one plus what is new. A build's folder holds its release files
#    in the official layout (archives, sdk.json for its copy of the SDK index, SHA256SUMS);
#    the SDK's folder holds sdk.json and its slices.
python3 tools/mirror/make_catalog.py --stage "$STAGE" --state "$KEEP/record" --previous "$KEEP/catalog.json" \
  --build nightly-2026-12-05-1234567-mirror.1 --commit <40-hex commit> \
  --title "Nightly 2026-12-05 · 1234567 (mirror build 1)" --published 2026-12-05T18:00:00Z \
  --build-dir ./release --sdk <40-hex commit> ./sdk \
  --objects objects.tsv          # optional: "<url>\t<local file>" lines (registry index, mod files)
# 2. Sign (the key only in the environment, for this one command).
 MIRROR_KEY="$(your-secret-manager get mirror-key)" tools/mirror/sign_catalog.sh "$STAGE/catalog.json"
# 3. Check, with the tools and with a mirror launcher. A file left out of the stage passes only if
#    the recorded catalog lists the same bytes (it is on the mirror already).
python3 tools/mirror/verify_catalog.py "$STAGE/catalog.json" --stage "$STAGE" \
  --state "$KEEP/record" --previous "$KEEP/catalog.json"
horizon-launcher mirror-catalog --verify "$STAGE/catalog.json" --above "$(cut -d' ' -f1 "$KEEP/record")"
```

**The first catalog** (none published yet, and no record). Pass `--first` instead of `--previous …`, to both `make_catalog.py` and `verify_catalog.py`, and `--above 0` to `horizon-launcher mirror-catalog --verify` (there is no record to read yet); the catalog starts at seq 1. `--first` is refused once a record exists. Mirror launchers already ask for `catalog.json` every 10 minutes, so the CDN may still hold their 404: purge that one URL after the upload, or expect block B to see the 404 for a few minutes.

**Upload.** First upload every file in `$STAGE/MANIFEST.tsv` except `catalog.json`. Then upload `catalog.json.sig`, then `catalog.json` last. Paths are relative to the bucket root (or to the prefix the mirror serves).
- A launcher that reads between the last two uploads sees a catalog that doesn't verify. It keeps its last one, so no harm is done.

```sh
# B. Check the live mirror, then record what was published.
set -euo pipefail
MIRROR=https://dl.playhorizon.dev; KEEP=~/.horizon-mirror; STAGE=$KEEP/next
LIVE=$(mktemp -d)
curl -fsS -o "$LIVE/catalog.json" "$MIRROR/catalog.json"
curl -fsS -o "$LIVE/catalog.json.sig" "$MIRROR/catalog.json.sig"
cmp "$LIVE/catalog.json" "$STAGE/catalog.json"
cmp "$LIVE/catalog.json.sig" "$STAGE/catalog.json.sig"
# Every listed file read back from the mirror; then the record names the staged bytes (never the
# mirror's), and the catalog is kept beside it. Add --first for the first catalog.
python3 tools/mirror/verify_catalog.py "$STAGE/catalog.json" --mirror "$MIRROR" --state "$KEEP/record" --record
HORIZON_LAUNCHER_HOME=$(mktemp -d) horizon-launcher mirror-catalog   # shows the new seq, no "refused"
```

If block B stops after the upload, fix the cause and run it again: recording is done last, and running it twice records once.

**A signed seq is spent**, like a signed launcher version (rule 2). If a catalog was signed but never published, don't publish another one at that seq. Make the next one with `--seq` above it, so the two can never meet on a launcher.

**Registry index refresh.** Put the new `index.json` in `objects.tsv` under `https://horizon-rust.github.io/horizon-mods/index.json`, together with every mod file, icon and screenshot it names that the mirror doesn't have yet, each under its own address.
- Its takedowns apply as soon as launchers take the catalog. A newer seq can't be undone by an older one.

**Source archives.** A native build fetches Horizon at its SDK's commit, `https://codeload.github.com/horizon-rust/horizon/tar.gz/<commit>`. The mixins tool fetches its own source at its pin, `https://codeload.github.com/horizon-rust/horizon-mixins/tar.gz/<rev>`.
- List both as objects, with the exact `git archive`-style tarball GitHub served. A new build needs its source archive listed, or native builds against it fail.

**Adding packages to an SDK later** (one system's game package first, another's later). Make the next catalog with `--sdk <commit> <folder>`, where the folder holds every file the SDK has now, the new `sdk.json` included. If the build's own copy of `sdk.json` changed too, pass its `--build …` again with its whole folder. The release is listed anew; files that didn't change keep their `objects/<sha256>` path, and launchers drop a kept SDK index whose SHA-256 the catalog no longer lists. Until a system's package is listed, native builds on that system stop with "Horizon has no game package for its system yet".

**Build names.** A build's tag is `nightly-<date>-<commit>-mirror.<n>`. The game inside may call itself `nightly-<date>-<commit>`, as an official Nightly would; the launcher never matches by that name. It installs, lists and updates by the tag. The tag never has an official form, so no official signature check ever takes it, and no GitHub release is ever taken for it. The catalog's hashes are the only check of its files. The version list shows the build's `title`: end it with "(mirror build <n>)".

## Mirror launcher update

The catalog doesn't change the launcher. A launcher update is its own release, checked by its own signature:

1. **Build** `X.Y.Z-mirror.N+1` from the branch, Linux and Windows (`launcher.yml`'s steps), with `mirror-launcher-keys.txt` as it should be from then on.
2. **Write and sign the checksums.** In a folder holding only `horizon-launcher-linux-x86_64.tar.gz`, `horizon-launcher-windows-x64.zip` and `horizon-launcher-setup.exe`, run:
   ```sh
    RELEASE_SIGNING_KEY="$(your-secret-manager get mirror-key)" tools/ci/sign_release.sh launcher@X.Y.Z-mirror.N+1 <the files>
   ```
   This writes `SHA256SUMS` and `SHA256SUMS.sig`.
3. **Upload** the folder as `launcher@X.Y.Z-mirror.N+1/`. Then update `launchers.json` at the root. Keep the entries already there and add:
   - an `id` that no GitHub release can have (9000000000 and up, one more than the last);
   - `tag_name`, `name`, `prerelease: false`, `published_at` (the upload time, UTC), `body`;
   - `assets`, with each file's **exact** size: a launcher refuses a download longer than its listed size.
4. **Check** with a scratch-home copy of the previous mirror launcher. It must offer the update, install it, and restart as the new version.
   - Checking from a staging prefix (`HORIZON_RELEASE_MIRROR=<prefix>`): put a `releases.json` holding `[]` there too. `horizon-launcher update` reads the game list first and stops on a 404; an empty list lets it go on to the launcher. Never copy that file to the root.

## Adding (or removing) a signer

Launchers trust exactly the keys built into them, so a signer is added by a launcher update:

1. **The new signer makes a key pair** and keeps the private half in their own secret manager:
   ```sh
   openssl genpkey -algorithm ed25519 -outform DER | base64 -w0      # private, base64 PKCS#8: MIRROR_KEY
   # public: the last 32 bytes of the SubjectPublicKeyInfo, base64 — one line in the keys file
   printf '%s' "$MIRROR_KEY" | base64 -d | openssl pkey -inform DER -pubout -outform DER | tail -c 32 | base64
   ```
2. **Add the public line** to `launcher/release-mirror/mirror-launcher-keys.txt` in a commit.
3. **Publish a mirror launcher update** built from that commit (above), signed by a key that is already trusted.
4. **The new key works** for launchers that took that update.
   - Players still on an older mirror launcher don't trust it until they update. Until most have, sign catalogs with an older key too: `sign_catalog.sh` appends a line, and one valid line is enough.
5. **Removing a key** works the same way, without the line. Launchers that haven't updated still trust it, so treat a lost key as lost until those launchers are gone.

## After a move off GitHub

`release_mirror::MIRROR_PRIMARY` is the one switch. Set to true in a launcher build, it opens the gate for good, so the mirror and its catalog are used whatever GitHub answers.
- The release list, the files, the frozen copies, the catalog, the registry index and mirror launcher updates all go through that gate.
- Moving hosts needs no launcher change. Publish a catalog whose `bases` names the new host.
- The catalog itself is read from the base built into the launcher (`HORIZON_RELEASE_MIRROR` overrides it), so keep the old address answering until launchers built with the new one are out.
