# shellcheck shell=bash
# Sourced by the recipes of a `just ci` run (`just/README.md`): `step <name> <command…>` writes a start marker,
# runs the command and writes its result marker, which `just/scripts/ci-report.sh` turns into the step's result line. The depth
# is `WRQ_CI_DEPTH`: the report reads depth 1, so the steps of a `just ci` run nested in a step stay inside it.
# Its locals are prefixed: the command is a function of the caller's shell and sees them.
step() {
    local step_name="$1" step_began="$SECONDS" step_status=0 step_spent
    shift
    echo "[step ${WRQ_CI_DEPTH:-0} $step_name: started]" >&2
    "$@" || step_status=$?
    step_spent="$((SECONDS - step_began))s"
    if [ "$step_status" -eq 0 ]; then
        echo "[step ${WRQ_CI_DEPTH:-0} $step_name: passed in $step_spent]" >&2
    else
        echo "[step ${WRQ_CI_DEPTH:-0} $step_name: failed (exit $step_status) in $step_spent]" >&2
    fi
    return "$step_status"
}
