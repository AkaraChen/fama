#!/usr/bin/env bash
# Rebuild the vendored medz/dartc native static libraries for all supported
# Unix targets:
#   - native/libdartfmt-linux_x64.a.zst
#   - native/libdartfmt-linux_arm64.a.zst
#   - native/libdartfmt-macos_arm64.a.zst
#
# dartc's built-in cross-compiler produces all three targets from a single host
# without needing cross C toolchains or linkers.
#
# Requirements:
#   - Dart SDK >= 3.14
#   - zstd
#
# Usage: ./build-native.sh [target...]
#   Examples:
#     ./build-native.sh                         # build all 3 targets
#     ./build-native.sh linux-x64               # build a single target
set -euo pipefail

DART_BIN="${DART_BIN:-dart}"
SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
SRC_DIR="$SCRIPT_DIR/native-src"
OUT_DIR="$SCRIPT_DIR/native"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

mkdir -p "$OUT_DIR"

if [ "$#" -gt 0 ]; then
	TARGETS=("$@")
else
	TARGETS=("linux-x64" "linux-arm64" "macos-arm64")
fi

cd "$SRC_DIR"
"$DART_BIN" pub get

for target in "${TARGETS[@]}"; do
	label="${target//-/_}"
	raw_archive="$TMP_DIR/libdartfmt-${label}.a"
	out_zst="$OUT_DIR/libdartfmt-${label}.a.zst"

	echo "==> Compiling native static library for ${target}..."
	"$DART_BIN" run dartc lib/dartfmt.dart \
		--kind static \
		--target "$target" \
		-o "$raw_archive" \
		--header "$TMP_DIR/dartfmt-${label}.h"

	echo "==> Compressing ${raw_archive} -> ${out_zst}..."
	zstd -19 -f "$raw_archive" -o "$out_zst"
	echo "    Raw: $(du -h "$raw_archive" | cut -f1), Compressed: $(du -h "$out_zst" | cut -f1)"
done

echo "Done! Generated C header sample:"
head -n 40 "$TMP_DIR"/dartfmt-*.h | head -n 40
