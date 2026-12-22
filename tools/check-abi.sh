#!/bin/sh
# check-abi.sh <carplay-hud> <libcarplayhud.so>: both artifacts match the CMU150 userland.
# Daemon: static soft-float EABI5 ARM executable (no interpreter, no glibc kernel note).
# Bridge: soft-float EABI5 ARM shared object for the stock glibc 2.11 processes: only glibc
# symbol versions up to 2.11, only the C library as dependencies, exactly the three device
# manager calls it wraps as exports.
set -eu
bin=${1:?usage: check-abi.sh <carplay-hud> <libcarplayhud.so>}
lib=${2:?usage: check-abi.sh <carplay-hud> <libcarplayhud.so>}
fail() { echo "::error::ABI check: $1"; exit 1; }
arm() {
  h=$(readelf -h "$1")
  printf '%s\n' "$h" | grep -q 'Class:.*ELF32' || fail "$1: not ELF32"
  printf '%s\n' "$h" | grep -q 'Machine:.*ARM' || fail "$1: not ARM"
  printf '%s\n' "$h" | grep -q 'Version5 EABI' || fail "$1: not EABI5"
  printf '%s\n' "$h" | grep -q 'hard-float' && fail "$1: hard-float"
  printf '%s\n' "$h" | grep -Eq "Type:[[:space:]]+$2" || fail "$1: type is not $2"
}
arm "$bin" EXEC
readelf -lW "$bin" | grep -q INTERP && fail "$bin: dynamically linked"
readelf -SW "$bin" | grep -q '\.note\.ABI-tag' && fail "$bin: glibc min-kernel note"
arm "$lib" DYN
readelf -d "$lib" | grep NEEDED | grep -Ev '\[(libc\.so\.6|libdl\.so\.2|libpthread\.so\.0)\]' && fail "$lib: unexpected dependency"
readelf -VW "$lib" | grep -Eo 'GLIBC_[0-9.]+' | sort -u | while read -r v; do
  minor=${v#GLIBC_2.}; minor=${minor%%.*}
  [ "${v#GLIBC_2.}" != "$v" ] && [ "$minor" -le 11 ] || fail "$lib: needs $v (unit has glibc 2.11)"
done
# see shim/reloc.ld
readelf -SW "$lib" | sed 's/^ *\[ *[0-9]*\] *//' | awk '$1 == ".rel.dyn" { a = $3; n = $5 } $1 == ".rel.plt" { b = $3 } END { print a, n, b }' | {
  read -r a n b
  [ -n "$b" ] && [ $((0x$a + 0x$n)) -eq $((0x$b)) ] || fail "$lib: .rel.plt does not follow .rel.dyn"
}
exports=$(readelf --dyn-syms -W "$lib" | awk '$5 == "GLOBAL" && $7 != "UND" { print $8 }' | sort | tr '
' ' ')
want='eDevMgrCloseDevice eDevMgrOpenDevice eDevMgrRegisterMirroringCallback '
[ "$exports" = "$want" ] || fail "$lib: exports '$exports', expected only $want"
echo "ABI check: OK"
