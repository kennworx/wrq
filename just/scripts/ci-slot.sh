#!/usr/bin/env bash

proc_start() {
    ps -o lstart= -p "$1" 2>/dev/null | tr -s ' ' | sed 's/^ //; s/ $//'
}

slot_acquire() {
    local dir="$1" slots="$2" ticket position waiting owner started current n candidate tmp announced=
    local term_trap int_trap hup_trap pending acquired
    mkdir -p "$dir/queue"
    ticket="$dir/queue/$(perl -MTime::HiRes -e 'printf "%.0f", Time::HiRes::time() * 1000000')-$$-$RANDOM"
    tmp="$dir/queue/.${ticket##*/}"
    (set -o noclobber; printf '%s %s\n' "$$" "$(proc_start $$)" >"$tmp")
    mv "$tmp" "$ticket"
    while :; do
        for waiting in "$dir"/queue/*; do
            [ -f "$waiting" ] || continue
            [ "$waiting" = "$ticket" ] && continue
            read -r owner started <"$waiting" || owner=
            current="$(proc_start "${owner:-0}" || true)"
            if [ -n "$owner" ] && [ -n "$started" ]; then
                [ "$current" = "$started" ] || rm -f "$waiting"
            elif perl -e 'exit(time - (stat($ARGV[0]))[9] < 2 ? 1 : 0)' "$waiting"; then
                rm -f "$waiting"
            fi
        done
        position=0
        for waiting in "$dir"/queue/*; do [ ! -f "$waiting" ] || { position=$((position + 1)); [ "$waiting" != "$ticket" ] || break; }; done
        if [ "$position" -eq 1 ]; then
            for ((n=1; n<=slots; n++)); do
                candidate="$dir/$n"
                if [ -f "$candidate/pid" ] && ! kill -0 "$(cat "$candidate/pid")" 2>/dev/null; then
                    previous="$(cat "$candidate/run" 2>/dev/null || true)"
                    if [ -z "$previous" ] || ! remote_resources "$previous"; then rm -rf "$candidate"; fi
                fi
                if [ -d "$candidate" ] && [ ! -f "$candidate/pid" ] && [ -n "$(find "$candidate" -maxdepth 0 -mmin +1)" ]; then
                    rm -rf "$candidate"
                fi
                # Defer signals until the new directory has an owner for EXIT cleanup.
                term_trap="$(trap -p TERM)"; int_trap="$(trap -p INT)"; hup_trap="$(trap -p HUP)"
                pending= acquired=
                trap 'pending=${pending:-TERM}' TERM
                trap 'pending=${pending:-INT}' INT
                trap 'pending=${pending:-HUP}' HUP
                if mkdir "$candidate" 2>/dev/null; then
                    printf '%s\n' "$$" >"$candidate/pid"
                    printf '%s\n' "${WRQ_CI_RUN:-}" >"$candidate/run"
                    slot="$candidate"
                    rm -f "$ticket"
                    acquired=1
                fi
                if [ -n "$term_trap" ]; then eval "$term_trap"; else trap - TERM; fi
                if [ -n "$int_trap" ]; then eval "$int_trap"; else trap - INT; fi
                if [ -n "$hup_trap" ]; then eval "$hup_trap"; else trap - HUP; fi
                [ -z "$pending" ] || kill -s "$pending" "$$"
                [ -z "$acquired" ] || return 0
            done
        fi
        if [ -z "$announced" ]; then
            printf 'waiting for CI slot: position %s\n' "$position"
            announced=1
        fi
        sleep 1
    done
}

slot_release() {
    local dir="$1" ticket slot
    for ticket in "$dir"/queue/*; do
        [ ! -f "$ticket" ] || { read -r owner _ <"$ticket"; [ "$owner" != "$$" ] || rm -f "$ticket"; }
    done
    for slot in "$dir"/[0-9]*; do
        [ ! -f "$slot/pid" ] || { [ "$(cat "$slot/pid")" != "$$" ] || rm -rf "$slot"; }
    done
    return 0
}
