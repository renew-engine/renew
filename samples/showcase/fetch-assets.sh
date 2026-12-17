#!/usr/bin/env bash
# Downloads the glTF sample models listed in assets.lock into assets/ and checks
# each file's SHA-256 against the lock.
#
# Usage: fetch-assets.sh [Model ...]
#   With no arguments every model in assets.lock is fetched; otherwise only the
#   named model folders (for example: fetch-assets.sh Fox Lantern).
# Files already present with the right hash are left alone, so a rerun only
# downloads what is missing or wrong.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
lock="$here/assets.lock"
dest_root="$here/assets"

if command -v sha256sum >/dev/null 2>&1; then
    hash_file() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
    hash_file() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
    echo "error: need sha256sum or shasum" >&2
    exit 1
fi

# The lock pins one commit so the bytes never change under us.
commit="$(sed -n 's/^# commit \([0-9a-f]\{40\}\).*/\1/p' "$lock" | head -n 1)"
if [ -z "$commit" ]; then
    echo "error: no '# commit <sha>' line in $lock" >&2
    exit 1
fi
base="https://raw.githubusercontent.com/KhronosGroup/glTF-Sample-Assets/$commit/Models"

for model in "$@"; do
    if ! grep -q "^[0-9a-f]\{64\}  *[0-9][0-9]*  *$model/" "$lock"; then
        echo "error: no model '$model' in assets.lock" >&2
        exit 1
    fi
done

checked=0
fetched=0
while read -r hash size path || [ -n "${hash:-}" ]; do
    case "$hash" in '' | '#'*) continue ;; esac
    path="${path%$'\r'}" # tolerate a CRLF checkout of the lock file
    model="${path%%/*}"
    if [ $# -gt 0 ]; then
        case " $* " in *" $model "*) ;; *) continue ;; esac
    fi
    case "$path" in /* | *..*)
        echo "error: bad path in assets.lock: $path" >&2
        exit 1
        ;;
    esac

    file="$dest_root/$path"
    checked=$((checked + 1))
    if [ -f "$file" ] && [ "$(hash_file "$file")" = "$hash" ]; then
        echo "ok          $path"
        continue
    fi

    # Download beside the target and rename only once the hash matches, so an
    # interrupted or corrupt download never sits under the real name.
    mkdir -p "$(dirname "$file")"
    tmp="$file.part"
    if ! curl -fsSL --retry 3 -o "$tmp" "$base/$path"; then
        rm -f "$tmp"
        echo "error: download failed: $path" >&2
        exit 1
    fi
    got="$(hash_file "$tmp")"
    if [ "$got" != "$hash" ]; then
        rm -f "$tmp"
        echo "error: hash mismatch for $path (expected $hash, got $got)" >&2
        exit 1
    fi
    mv -f "$tmp" "$file"
    fetched=$((fetched + 1))
    echo "downloaded  $path ($size bytes)"
done <"$lock"

echo "$checked files verified, $fetched downloaded, in $dest_root"
