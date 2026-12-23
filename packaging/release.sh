#!/bin/bash
# Publish a version: packaging/release.sh 0.2.0
# Sets the version, commits, tags and pushes. The pipeline builds and publishes it.
set -euo pipefail
cd "$(dirname "$0")/.."
v=${1:?give a version, such as 0.2.0}
[[ $v =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "\"$v\" is not a version such as 0.2.0" >&2; exit 1; }
[ "$(git branch --show-current)" = main ] || { echo "release from main" >&2; exit 1; }
[ -z "$(git status --porcelain)" ] || { echo "commit your changes first" >&2; exit 1; }
packaging/notes.sh "$v" >/dev/null
sed -i "s/^version = \".*\"/version = \"$v\"/" Cargo.toml
cargo update --workspace --quiet
git diff --quiet || git commit -qam "Version $v"
git tag -a "v$v" -m "Version $v"
git push --atomic origin main "v$v"
