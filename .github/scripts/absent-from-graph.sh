#!/usr/bin/env bash
# usage: absent-from-graph.sh <crate> <cargo package-selection flags...>
set -euo pipefail
crate="$1"
shift
# Build-only cells narrow this to normal,build: they never
# compile dev-dependencies, so counting those edges would
# redden a configuration that is in fact clean.
edges="${RENEW_GRAPH_EDGES:-normal,build,dev}"
# --target all rather than the runner's triple: an exclude
# list has to be upward-closed on every platform the engine
# targets, and a cfg-gated edge would otherwise stay hidden
# until someone ran this matrix somewhere other than Linux.
# Plain assignments, not a pipe, so a cargo failure aborts
# here instead of reading as "the crate is absent".
full=$(cargo tree --edges "$edges" --target all --prefix none --format '{p}' --workspace)
cell=$(cargo tree --edges "$edges" --target all --prefix none --format '{p}' "$@")
if ! grep -q "^${crate} " <<<"$full"; then
  echo "::error::the guard was asked about '${crate}', which appears in no workspace graph at all — a stale or misspelled name proves nothing"
  exit 1
fi
if grep -q "^${crate} " <<<"$cell"; then
  echo "::error::'${crate}' is STILL in the build graph of [$*] — the exclude list is no longer upward-closed, so this cell would pass vacuously"
  exit 1
fi
echo "absent from the graph, as claimed: ${crate}  <-  $*"
