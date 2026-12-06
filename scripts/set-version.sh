#!/usr/bin/env bash
# Set the RWFW version: the workspace version, the exact pins (`=X`) that the
# published crates keep on each other, and the release named in the install
# commands of README.md, docs/DISTRIBUTION.md and docs/CLI_CONTRACT.md. Every
# framework crate ships with the same version.
#
# Usage: scripts/set-version.sh 0.1.0-alpha.9
set -euo pipefail

if [[ $# -ne 1 || ! "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
  echo "usage: $0 <version>   (for example 0.1.0-alpha.9)" >&2
  exit 2
fi
new="$1"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

old="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"/\1/p}' Cargo.toml)"
if [[ -z "$old" ]]; then
  echo "could not read [workspace.package] version from Cargo.toml" >&2
  exit 1
fi
if [[ "$old" == "$new" ]]; then
  echo "already at $new"
  exit 0
fi

sed -i "/^\[workspace.package\]/,/^\[/s/^version = \"$old\"/version = \"$new\"/" Cargo.toml
manifests=$(git ls-files 'crates/*Cargo.toml' 'crates/**/Cargo.toml')
# shellcheck disable=SC2086
sed -i "s/version = \"=$old\"/version = \"=$new\"/g" $manifests

# Install commands, Git tags (`vX.Y.Z`) and dependency examples in the docs name
# the current release. Text about older releases in these files must not spell
# the full version (write "alpha.8 and older"), or it moves too.
docs="README.md docs/DISTRIBUTION.md docs/CLI_CONTRACT.md"
old_re="${old//./\\.}"
# shellcheck disable=SC2086
sed -E -i "s/\b(v?)$old_re\b/\1$new/g" $docs

# shellcheck disable=SC2086
if grep -n "version = \"=" $manifests | grep -v "=$new\""; then
  echo "some internal pins are not at =$new (listed above)" >&2
  exit 1
fi
echo "$old -> $new"
