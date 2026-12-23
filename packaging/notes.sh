#!/bin/sh
# Print what CHANGELOG.md says about a version: packaging/notes.sh 0.2.0
set -eu
cd "$(dirname "$0")/.."
notes=$(awk -v v="## $1" '$0 == v { on = 1; next } /^## / { on = 0 } on' CHANGELOG.md)
[ -n "$(printf %s "$notes" | tr -d '[:space:]')" ] || { echo "CHANGELOG.md says nothing about $1" >&2; exit 1; }
printf '%s\n' "$notes"
