#!/usr/bin/env bash
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT HUP INT TERM
EPOCH=$(git -C "$ROOT" show -s --format=%ct HEAD)
SOURCE_DATE_EPOCH="$EPOCH" OUT="$TMP/dist-a" "$ROOT/scripts/release/build-package.sh" >/dev/null
SOURCE_DATE_EPOCH="$EPOCH" OUT="$TMP/dist-b" "$ROOT/scripts/release/build-package.sh" >/dev/null
A=$(sha256sum "$TMP"/dist-a/*.tar.gz | cut -d' ' -f1)
B=$(sha256sum "$TMP"/dist-b/*.tar.gz | cut -d' ' -f1)
test "$A" = "$B"
test -z "$(git -C "$ROOT" status --porcelain)"
# A producer can fail after writing bytes while gzip still exits zero.
# Never publish that partial archive or its evidence.
mkdir -p "$TMP/bin"
cat > "$TMP/bin/tar" <<'SH'
#!/usr/bin/env bash
printf 'partial tar stream'
exit 42
SH
chmod +x "$TMP/bin/tar"
if PATH="$TMP/bin:$PATH" SOURCE_DATE_EPOCH="$EPOCH" OUT="$TMP/dist-failed" \
  "$ROOT/scripts/release/build-package.sh" >/dev/null 2>&1; then
  echo "package build accepted a failed tar producer" >&2
  exit 1
fi
test -d "$TMP/dist-failed"
test -z "$(find "$TMP/dist-failed" -mindepth 1 -print -quit)"
sha256sum "$TMP"/dist-a/* > "$TMP/prior-output.sha256"
if PATH="$TMP/bin:$PATH" SOURCE_DATE_EPOCH="$EPOCH" OUT="$TMP/dist-a" \
  "$ROOT/scripts/release/build-package.sh" >/dev/null 2>&1; then
  echo "package rebuild accepted a failed tar producer" >&2
  exit 1
fi
sha256sum -c "$TMP/prior-output.sha256" >/dev/null
test -z "$(find "$TMP/dist-a" -name '.*.tar.gz.*' -print -quit)"
echo "package-reproducibility-ok archive_sha256=$A"
