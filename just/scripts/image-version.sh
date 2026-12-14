#!/usr/bin/env bash
# Shared image metadata; callers pass the version and original content tag explicitly.
versioned_tag() { printf '%s:%s\n' "$1" "$2"; }
image_labels() {
    image_label_args=(--label wrq.managed=true --label "wrq.version=$1" --label "wrq.image.content=$2")
}
# Repair an interrupted tag only for the exact image this recipe would have built.
recover_image_tag() {
    local image=$1 target=$2 version=$3 content=$4 commit=${5:-} labels source_id target_id
    local expected="true $version $content"
    local format='{{index .Config.Labels "wrq.managed"}} {{index .Config.Labels "wrq.version"}} {{index .Config.Labels "wrq.image.content"}}'
    source_id=$("${docker[@]}" image inspect --format '{{.Id}}' "$image") || return 1
    if [ -n "$commit" ]; then
        # Check and retag the same immutable image, not a mutable source tag.
        image=$source_id
        expected+=" $commit $commit"
        format+=' {{index .Config.Labels "org.opencontainers.image.revision"}} {{index .Config.Labels "wrq.runner.executable.commit"}}'
    fi
    labels=$("${docker[@]}" image inspect --format "$format" "$image") || return 1
    [ "$labels" = "$expected" ] || return 1
    target_id=$("${docker[@]}" image inspect --format '{{.Id}}' "$target" 2>/dev/null) || target_id=
    if [ -n "$target_id" ]; then [ "$target_id" = "$source_id" ]; return; fi
    "${docker[@]}" tag "$image" "$target"
}
image_version() {
    if [ -n "${WRQ_IMAGE_VERSION:-}" ]; then printf '%s\n' "$WRQ_IMAGE_VERSION"; return; fi
    local client=${WRQ_BIN:-wrq} reply version first runner config_dir status=0
    runner=$("$client" config show --json | jq -er '.runner.value | select(type == "string" and length > 0)') || {
        printf 'error: cannot read the runner container from wrq client config\n' >&2; return 1;
    }
    mkdir -p tmp
    config_dir=$(mktemp -d "$PWD/tmp/image-version-XXXXXX")
    reply=$(XDG_CONFIG_HOME="$config_dir" WRQ_URL= WRQ_RUNNER_CONTAINER="$runner" "$client" --context "$1" version --runner --long 2>"$config_dir/error") || status=$?
    # Clients without --long already print the full identity.
    if [ "$status" -eq 2 ] && grep -q 'unexpected argument.*--long' "$config_dir/error"; then
        status=0
        reply=$(XDG_CONFIG_HOME="$config_dir" WRQ_URL= WRQ_RUNNER_CONTAINER="$runner" "$client" --context "$1" version --runner) || status=$?
    else
        cat "$config_dir/error" >&2
    fi
    rm -rf "$config_dir"
    version=
    if [ "$status" -eq 0 ]; then
        version=$(printf '%s\n' "$reply" | awk '$1 == "runner" && NF >= 2 {print $2; exit}')
    fi
    if [ -z "$version" ]; then
        first=${reply%%$'\n'*}
        printf "error: cannot read the wrq version from 'wrq version' output: %s\n" "$first" >&2
        return 1
    fi
    printf '%s\n' "$version"
}
