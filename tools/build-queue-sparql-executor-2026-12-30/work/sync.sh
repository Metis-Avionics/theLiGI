#!/usr/bin/env bash
# Re-sync the standalone harness sources from the in-tree crate and
# verify byte-identity (Cargo.toml differs by design: workspace
# inheritance spelled out — see the harness manifest header).
set -euo pipefail
SRC="$HOME/workspace/metis/finish/theLiGI/crates/sparql/src"
DST="$(dirname "$0")/sparql-standalone/src"
rm -rf "$DST"
cp -r "$SRC" "$DST"
diff -r "$SRC" "$DST" && echo "src trees byte-identical"
