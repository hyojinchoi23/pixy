#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
	echo "usage: bash tools/pixy/package.sh <pixy binary> <output directory>" >&2
	exit 2
fi

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
source_dir="$script_dir/../../packages/coding-agent"
theme_dir="$script_dir/../../crates/core/src/modes/interactive/theme_assets"
binary="$1"
output="$2"
suffix=
case "$OSTYPE:$binary" in
	msys*:*|cygwin*:*|win32*:*|*:*.exe) suffix=.exe ;;
esac

mkdir -p -- "$output/theme" "$output/assets" "$output/export-html/vendor"
name="$(node "$script_dir/package-manifest.mjs" "$source_dir/package.json" "$output/package.json" "$suffix")"
cp -p -- "$binary" "$output/$name"
cp -R -- "$source_dir/README.md" "$source_dir/CHANGELOG.md" "$source_dir/docs" "$source_dir/examples" "$output/"
cp -- "$theme_dir"/*.json "$output/theme/"
cp -- "$source_dir"/src/modes/interactive/assets/*.png "$output/assets/"
cp -- "$source_dir/src/core/export-html/template.html" "$output/export-html/"
cp -- "$source_dir"/src/core/export-html/vendor/*.js "$output/export-html/vendor/"
