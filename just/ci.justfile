set working-directory := ".."

# Run the same root recipe on the configured Docker host; output stays in tmp/ci-<recipe>.log.
[no-exit-message]
gate:
    @bash just/scripts/ci-quiet.sh gate bash just/scripts/ci-via.sh gate

[no-exit-message]
test filter="all()":
    @bash just/scripts/ci-quiet.sh test bash just/scripts/ci-via.sh test {{ quote(filter) }}

[no-exit-message]
clippy:
    @bash just/scripts/ci-quiet.sh clippy bash just/scripts/ci-via.sh clippy

[no-exit-message]
[positional-arguments]
image *args:
    @bash just/scripts/ci-quiet.sh image bash just/scripts/ci-run.sh image "$@"

[no-exit-message]
pins:
    @bash just/scripts/ci-quiet.sh pins bash just/scripts/ci-run.sh pins
