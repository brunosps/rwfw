#!/usr/bin/env bash
# Refresh crates/rwfw-cli/template-assets/ from the files it copies.
#
# `rwfw new app` embeds the layouts, components, auth templates and vendored JS of
# the dogfood app. The published rwfw-cli crate cannot read files outside its own
# folder, so it keeps a copy: template-assets/<path> mirrors crates/<path>.
# Run this after editing any of those files; the rwfw-cli test
# `template_assets_match_their_sources` fails until you do.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
assets="$root/crates/rwfw-cli/template-assets"

cd "$assets"
find . -type f -print0 | while IFS= read -r -d '' file; do
  rel="${file#./}"
  source="$root/crates/$rel"
  if [[ ! -f "$source" ]]; then
    echo "missing source for template-assets/$rel: crates/$rel" >&2
    exit 1
  fi
  if ! cmp -s "$source" "$rel"; then
    cp "$source" "$rel"
    echo "updated template-assets/$rel"
  fi
done
