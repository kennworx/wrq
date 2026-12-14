# Shared by runner image builds, operator deploys and runner version build jobs.
write_manifest() {
    facts=$("$1" version --check) || return
    protocol=$(printf '%s' "$facts" | jq -er '.protocol | numbers') || return
    schema=$(printf '%s' "$facts" | jq -er '.ledger_schema | numbers') || return
    printf 'version = "%s"\nprotocol = %s\nledger_schema = %s\n' "$2" "$protocol" "$schema"
}
