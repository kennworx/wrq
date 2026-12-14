# Sourced by the scripts that reach a Docker host: `wrq_context [client]` prints the Docker context wrq uses, from the one source the
# client reads: WRQ_CONTEXT, else WRQ_CI_DOCKER_CONTEXT (deprecated alias), else what `wrq config show --json` says (the client
# is the argument, WRQ_BIN,./tmp/wrq or `wrq` on PATH: the config file, else the default), else `pve` when there is no client.
wrq_context() {
    local bin="${1:-${WRQ_BIN:-}}" json name
    if [ -n "${WRQ_CONTEXT:-}" ]; then printf '%s' "$WRQ_CONTEXT"; return; fi
    if [ -n "${WRQ_CI_DOCKER_CONTEXT:-}" ]; then printf '%s' "$WRQ_CI_DOCKER_CONTEXT"; return; fi
    if [ -z "$bin" ]; then
        if [ -x tmp/wrq ]; then bin=tmp/wrq; else bin="$(command -v wrq || true)"; fi
    fi
    if [ -n "$bin" ] && json="$("$bin" config show --json 2>/dev/null)"; then
        name="$(printf '%s' "$json" | sed -n 's/^{"context":{"value":"\([^"]*\)".*/\1/p')"
        if [ -n "$name" ]; then printf '%s' "$name"; return; fi
    fi
    printf 'pve'
}
