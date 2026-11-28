#!/usr/bin/env bash
# Smoke test for a running snapbolt-server.
#
#   scripts/smoke-server.sh <server-base-url> <upstream-base-url> [expect-private=allow|deny]
#
# The upstream must serve packages/server/tests/fixtures (e.g. `python3 -m http.server`).
# With `allow` the server must run with ALLOW_PRIVATE_NETWORKS=true and every image
# check runs; with `deny` (default policy) the loopback upstream must be refused.
set -euo pipefail

SERVER="${1:?server base url}"
UPSTREAM="${2:?upstream base url}"
MODE="${3:-allow}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

enc() { python3 -c 'import sys,urllib.parse;print(urllib.parse.quote(sys.argv[1],safe=""))' "$1"; }

# request <name> <query> [accept] → writes $TMP/<name>.{body,headers}, echoes status
request() {
  local name="$1" query="$2" accept="${3:-*/*}"
  curl -sS -o "$TMP/$name.body" -D "$TMP/$name.headers" -H "Accept: $accept" \
    -w '%{http_code}' "$SERVER/image?$query"
}
header() { grep -i "^$2:" "$TMP/$1.headers" | head -1 | cut -d' ' -f2- | tr -d '\r'; }
magic() { head -c 12 "$TMP/$1.body" | xxd -p; }

curl -fsS "$SERVER/health" | grep -q '"ok"' || fail "health"

SRC="$(enc "$UPSTREAM/gradient.png")"

if [ "$MODE" = "deny" ]; then
  [ "$(request deny "url=$SRC")" = 403 ] || fail "loopback upstream must be refused by default"
  [ "$(request meta "url=$(enc http://169.254.169.254/latest/meta-data/)")" = 403 ] || fail "metadata IP must be refused"
  echo "OK: default policy refuses private destinations"
  exit 0
fi

[ "$(request webp "url=$SRC&w=160&fmt=webp")" = 200 ] || fail "webp status"
[ "$(header webp content-type)" = "image/webp" ] || fail "webp content-type"
magic webp | grep -q '^52494646........57454250' || fail "webp magic: $(magic webp)"

[ "$(request avif "url=$SRC&w=64" 'image/avif,image/webp,*/*')" = 200 ] || fail "avif status"
[ "$(header avif content-type)" = "image/avif" ] || fail "avif content-type"
header avif vary | grep -qi accept || fail "vary: accept missing"

[ "$(request jpeg "url=$SRC&w=100&fmt=jpeg")" = 200 ] || fail "jpeg status"
magic jpeg | grep -q '^ffd8ff' || fail "jpeg magic"

ETAG="$(header webp etag)"
code="$(curl -sS -o /dev/null -w '%{http_code}' -H "If-None-Match: $ETAG" "$SERVER/image?url=$SRC&w=160&fmt=webp")"
[ "$code" = 304 ] || fail "conditional request returned $code"

[ "$(request bad "url=$SRC&w=0")" = 400 ] || fail "w=0 must be 400"
[ "$(request scheme "url=$(enc file:///etc/passwd)")" = 400 ] || fail "file:// must be 400"

echo "OK: webp, avif (negotiated), jpeg, 304, validation"
