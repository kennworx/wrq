# Run ad-hoc TLA+ audit/hunting specs through wrq (`<dir> [cfg...]` or `<Spec.tla> <Check.cfg> [--size ...] [--engine ...]`).
tla-audit *args:
    @bash just/tla/audit.sh {{ args }}

# Inspect a TLC or tlx log (`<log> [--summary [--json] | --state <idx|first|last> [--var <v>] | --diff <i1> <i2> | --track <v>]`).
tla-trace *args:
    @node just/tla/trace.mjs {{ args }}

# Convert an NDJSON execution trace into a TLA+ TraceData module for wrq trace validation (`<trace.ndjson> [out.tla]`).
tla-trace-data *args:
    @node just/tla/trace-data.mjs {{ args }}

# Self-test the TLA+ workflow helper scripts.
tla-tools-test:
    @node just/tla/trace-test.mjs
    @node just/tla/trace-data-test.mjs
