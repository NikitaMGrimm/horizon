#!/usr/bin/env bash
# Signs Horizon's mirror catalog (launcher/src/mirror_catalog.rs): appends to catalog.json.sig beside it
# one base64 Ed25519 signature over "horizon mirror catalog v1\n" + catalog.json's bytes, with the key in
# MIRROR_KEY (base64 PKCS#8, one of the keys in launcher/release-mirror/mirror-launcher-keys.txt). The key
# goes from the environment into a private temporary folder (0700), never an argument, never printed, and
# is overwritten and deleted after the one signature. Run verify_catalog.py afterwards.
#   MIRROR_KEY=... tools/mirror/sign_catalog.sh <stage>/catalog.json
set -euo pipefail
catalog=$1
openssl=${OPENSSL:-openssl}
[[ -f "$catalog" ]] || { echo "$catalog: no such file" >&2; exit 1; }
[[ -n "${MIRROR_KEY:-}" ]] || { echo "MIRROR_KEY is not set" >&2; exit 1; }
umask 077
work=$(mktemp -d)
chmod 700 "$work"
wipe() {
  if [[ -f "$work/key" ]]; then
    # Overwritten before it goes: the DER key never stays on disk.
    dd if=/dev/zero of="$work/key" bs=1 count="$(wc -c < "$work/key")" conv=notrunc status=none 2>/dev/null || true
  fi
  rm -rf "$work"
}
trap wipe EXIT
{ printf 'horizon mirror catalog v1\n'; cat "$catalog"; } > "$work/message"
printf '%s' "$MIRROR_KEY" | base64 --decode > "$work/key"
"$openssl" pkeyutl -sign -rawin -inkey "$work/key" -keyform DER -in "$work/message" -out "$work/signature"
public=$("$openssl" pkey -inform DER -in "$work/key" -pubout -outform DER | tail -c 32 | base64)
# base64 of the 64 bytes on one line (GNU base64 wraps at 76 characters).
{ base64 < "$work/signature" | tr -d '\n'; echo; } >> "$catalog.sig"
echo "$(basename "$catalog"): signed by $public ($(wc -l < "$catalog.sig" | tr -d ' ') signature(s) in $(basename "$catalog").sig)"
