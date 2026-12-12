#!/bin/sh
# usage: mkpkg.sh <version> <rvp-pack> <out.rvp> <carplay-hud> <libcarplayhud.so>
set -eu
[ $# -eq 5 ] || { echo "usage: $0 <version> <rvp-pack> <out.rvp> <carplay-hud> <libcarplayhud.so>" >&2; exit 2; }
ver=$1
case $ver in ''|*[!0-9A-Za-z.+~-]*) echo "bad version: $ver" >&2; exit 2;; esac
abs() { case $1 in /*) echo "$1";; *) echo "$PWD/$1";; esac; }
pack=$(abs "$2"); out=$(abs "$3"); bin=$(abs "$4"); lib=$(abs "$5")
cd "$(dirname "$0")/.."
cmp pkg/payload/sm.json pkg/payload/sm_WCP.json
rm -rf build-pkg
cp -r pkg build-pkg
mkdir -p build-pkg/payload/bin build-pkg/payload/lib
cp "$bin" build-pkg/payload/bin/carplay-hud
cp "$lib" build-pkg/payload/lib/libcarplayhud.so
sed "s/\"version\": \"0.0.0\"/\"version\": \"$ver\"/" pkg/manifest.json > build-pkg/manifest.json
grep -qF "\"version\": \"$ver\"" build-pkg/manifest.json || { echo "version rewrite failed" >&2; exit 1; }
"$pack" build-pkg "$out"
