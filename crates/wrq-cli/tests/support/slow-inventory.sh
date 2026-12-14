# Model a large inventory without running 3,000 fixture setup processes.
fake=$1
shift
[ -z "${WRQ_ROLLBACK_TO:-}" ] || exec "$fake" "$@"
case "$*" in
    'image ls --quiet --no-trunc'|'image ls --quiet --all --no-trunc')
        awk 'BEGIN { for (i=1; i<=3000; i++) printf "sha256:%064d\n", i }'
        ;;
    'image inspect sha256:'*)
        shift 2
        touch "$WRQ_ROOT/inventory-entered"
        parent=$PPID
        while [ ! -f "$WRQ_ROOT/inventory-release" ]; do
            kill -0 "$parent" 2>/dev/null && [ -d "$WRQ_ROOT" ] || exit 1
            sleep 0.01
        done
        sleep 0.05
        printf '%s\n' "$#" >> "$WRQ_ROOT/inventory-calls"
        case "${WRQ_TEST_INVENTORY_FAIL:-}:$1" in
            yes:sha256:*00000101) printf 'failed to inspect: %s\n' "$*" >&2; exit 1 ;;
        esac
        printf '['
        separator=
        for id do
            tags='null'
            case "$id" in
                *00001000) tags='["wrq-tla:1"]';;
                *00002000) tags='["wrq-quint:1"]';;
                *00003000) tags='["wrq-job:current"]';;
            esac
            printf '%s{"Id":"%s","RepoTags":%s,"Config":{}}' "$separator" "$id" "$tags"
            separator=,
        done
        printf ']\n'
        ;;
    *) exec "$fake" "$@" ;;
esac
