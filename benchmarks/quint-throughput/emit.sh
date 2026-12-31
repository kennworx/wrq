#!/bin/bash
# emit.sh <dir> <file.qnt> <module> <invariants...>: emit with the pinned patched Quint as wrq's preparation does.
set -eu
dir=$1 file=$2 module=$3; shift 3
cd "$dir"; rm -rf emit
/opt/wrq/quint verify "$file" --emit-dir "$dir/emit" --main "$module" --init init --step step --invariants "$@" ${CONSTRAINT:+--constraint $CONSTRAINT} > emit.log 2>&1 || { tail -20 emit.log; exit 1; }
{ echo "INIT q_init"; echo "NEXT q_step"; for i in "$@"; do echo "INVARIANT q_inv_$i"; done; echo "CHECK_DEADLOCK FALSE"; } > emit/run.cfg
grep -E "^CONSTRAINT" emit/*_Quint.cfg >> emit/run.cfg || true
rm -rf "$dir/emit-$module"; mv emit "$dir/emit-$module"
ls "$dir/emit-$module"; cat "$dir/emit-$module/run.cfg"
