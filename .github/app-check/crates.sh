#!/usr/bin/env bash
# Downloads every file each submitted app installs, unpacks it without running
# anything, and lists the crate source paths the programs in it were built
# from (`/serde-1.0.219/src/`). `rustyard-app-check` compares them with the
# Cargo.lock files at the release tag.
#
# usage: crates.sh <review.json> <out-dir>
# Writes <out-dir>/<app>/<n>.txt: the file's name, then one path per line, or
# "unread" on the second line when nothing in the file could be unpacked.
set -euo pipefail

review=$1
out=$2
work=$(mktemp -d)
path='(/cargo/registry/[0-9a-f]+)?[/\\][A-Za-z0-9_][A-Za-z0-9_-]*-[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?(\+[0-9A-Za-z.]+)?[/\\]src[/\\]'

unpack() {
  local name=$1 file=$2 to=$3
  case "$name" in
    *.tar.gz | *.tgz | *.tar.xz | *.txz | *.tar.bz2 | *.tbz2 | *.tar.zst | *.tar) tar -xf "$file" -C "$to" --no-same-owner ;;
    *.zip) unzip -q "$file" -d "$to" ;;
    *.deb) dpkg-deb -x "$file" "$to" ;;
    *.rpm) (cd "$to" && rpm2cpio "$file" | cpio -idm --quiet --no-absolute-filenames) ;;
    *.gz) gunzip -c "$file" >"$to/program" ;;
    *.xz) xz -dc "$file" >"$to/program" ;;
    *.dmg | *.msi | *.AppImage | *.appimage | *setup*.exe | *installer*.exe) 7z x -y -bd -o"$to" "$file" >/dev/null ;;
    *) cp "$file" "$to/program" ;;
  esac
}

mkdir -p "$out"
jq -c '.[] | {id, files: (.target.files // [])}' "$review" | while read -r app; do
  id=$(jq -r .id <<<"$app")
  [[ $id =~ ^[a-z0-9][a-z0-9-]*$ ]] || continue
  mkdir -p "$out/$id"
  n=0
  while read -r file; do
    n=$((n + 1))
    name=$(jq -r .name <<<"$file")
    url=$(jq -r .url <<<"$file")
    sha=$(jq -r '.sha256 // ""' <<<"$file")
    dir="$work/$id/$n"
    report="$out/$id/$n.txt"
    mkdir -p "$dir/unpacked"
    printf '%s\n' "${name//$'\n'/ }" >"$report"
    if ! curl -fsSL --proto '=https' --max-filesize 1000000000 -o "$dir/download" "$url" ||
      { [ -n "$sha" ] && ! echo "$sha  $dir/download" | sha256sum -c --quiet; }; then
      echo unread >>"$report"
      continue
    fi
    unpack "$name" "$dir/download" "$dir/unpacked" 2>/dev/null || true
    if [ -z "$(find "$dir/unpacked" -type f -print -quit)" ]; then
      echo unread >>"$report"
      continue
    fi
    grep -raohE "$path" "$dir/unpacked" | sort -u >>"$report" || true
    rm -rf "$dir"
  done < <(jq -c '.files[]' <<<"$app")
done
