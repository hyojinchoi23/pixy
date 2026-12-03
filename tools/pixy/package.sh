#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 ]]; then
	echo "usage: bash tools/pixy/package.sh <pixy binary> <output directory>" >&2
	exit 2
fi

source_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../packages/coding-agent" && pwd -P)"
binary="$1"
output="$2"
name=pixy
case "$OSTYPE:$binary" in
	msys*:*|cygwin*:*|win32*:*|*:*.exe) name=pixy.exe ;;
esac

mkdir -p -- "$output/theme" "$output/assets" "$output/export-html/vendor"
cp -p -- "$binary" "$output/$name"
cp -R -- "$source_dir/package.json" "$source_dir/README.md" "$source_dir/CHANGELOG.md" "$source_dir/docs" "$source_dir/examples" "$output/"
cp -- "$source_dir"/src/modes/interactive/theme/*.json "$output/theme/"
cp -- "$source_dir"/src/modes/interactive/assets/*.png "$output/assets/"
cp -- "$source_dir/src/core/export-html/template.html" "$output/export-html/"
cp -- "$source_dir"/src/core/export-html/vendor/*.js "$output/export-html/vendor/"
