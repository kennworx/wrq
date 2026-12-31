# Run by `just/scripts/ci-report.sh` as `awk -v label= -v logname= -v status= -v depth= -f nextest-unrun.awk -f ci-report.awk`: a log's steps and their errors.
# Lines never printed unless a failure leaves nothing else to show: tool progress, markers, tracing, warnings, passing tests.
BEGIN {
    NOISE = "^(\\[step |\\[half )"
    NOISE = NOISE "|^ *(Compiling|Checking|Finished|Downloaded|Downloading|Locking|Updating|Adding|Removing|Fresh|Running|Blocking|Building|Installing|Packaging|Unpacking) "
    NOISE = NOISE "|^ *(PASS|SKIP|SLOW|START|LEAK|RETRY|Starting|TERMINATING) "
    NOISE = NOISE "|^#[0-9]+ |^ ?(Container|Network|Volume|Image) |^Sending build context|^Step [0-9]+/|^ ---> |^Successfully (built|tagged)"
    NOISE = NOISE "|^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z +(TRACE|DEBUG|INFO|WARN)"
    NOISE = NOISE "|^warning(\\[|:)|^waiting for [0-9]+ CI slot|^bun (install|audit|update|outdated|test|run) v|^Checked [0-9]+ install|^Saved lockfile"
    NOISE = NOISE "|^STEP [0-9]+/|^--> |^COMMIT |^[0-9a-f][0-9a-f]*$|^using the server|^(─)+$|^ *Nextest run ID|^ *Summary \\[|^Slowest [0-9]+ tests|^[0-9.]+ +\\( *[0-9]+/[0-9]+\\) "
    NOISE = NOISE "|^==> /sys/fs/cgroup|^(low|high|max|oom|oom_kill|oom_group_kill|sock_throttled) [0-9]+$|^--- the build failed"
    NOISE = NOISE "|^error: [Rr]ecipe |^ *$"
    HEADER = "^error(\\[[A-Za-z0-9_-]+\\])?: "
    SKIPPED = "^error: ([Rr]ecipe .|command `|could not compile|aborting due to|test run failed|process didn't exit successfully)"
    STATUS = "^ *(PASS|FAIL|TIMEOUT|SIG[A-Z]+|ABORT|SKIP|LEAK|SLOW|FLAKY|TRY [0-9]+ [A-Z]+) +\\[ *[0-9.]+s\\] "
    BAD = "^ *(FAIL|TIMEOUT|SIG[A-Z]+|ABORT) +\\[ *[0-9.]+s\\] "
    DOCKER = "^(Error response from daemon|Cannot connect to the Docker daemon|error during connect|failed to (connect|solve|resolve|compute)|docker: |unable to (find|resolve|upgrade)|Error: .*(container|image|podman|docker|OCI|crun|runtime)|no CI image for a docker|localhost/[a-z0-9]+([._-][a-z0-9]+)*-ci:[A-Za-z0-9_][A-Za-z0-9_.-]* is not on )"
    nlines = 0
    nerr = 0
}
{ L[++nlines] = $0 }
function trim(s) { sub(/^ +/, "", s); sub(/ +$/, "", s); return s }
function duration(sec,   m) { if (sec < 60) return sec "s"; m = int(sec / 60); return sprintf("%dm%02ds", m, sec - m * 60) }
function noise(s) { return (s ~ NOISE) }
function add(s) {
    if (s in seen) return
    seen[s] = 1
    E[++nerr] = s
}
function reset_errors() { delete seen; nerr = 0 }

# The first line of [from, to] that matches re, or 0.
function find(re, from, to,   i) {
    for (i = from; i <= to; i++) if (L[i] ~ re) return i
    return 0
}

# A compiler, clippy or other tool error: `error[code]: message`, its ` --> file:line:col`, the lint its note names.
function tool_errors(from, to,   i, j, hdr, msg, code, loc, lint, link, text, k) {
    for (i = from; i <= to; i++) {
        if (L[i] !~ HEADER || L[i] ~ SKIPPED) continue
        hdr = L[i]
        code = ""
        if (match(hdr, /^error\[[A-Za-z0-9_-]+\]/)) code = substr(hdr, 7, RLENGTH - 7)
        msg = hdr
        sub(/^error(\[[A-Za-z0-9_-]+\])?: /, "", msg)
        loc = ""
        lint = ""
        link = ""
        for (j = i + 1; j <= to && j <= i + 30 && L[j] != "" ; j++) {
            if (loc == "" && match(L[j], /^ *--> .*/)) { loc = L[j]; sub(/^ *--> /, "", loc) }
            if (lint == "" && match(L[j], /`-D [a-z_:-]+` implied by/)) {
                lint = substr(L[j], RSTART + 4, RLENGTH - 4)
                sub(/`.*/, "", lint)
            }
            if (link == "" && match(L[j], /rust-clippy\/[^\/]+\/index.html#[a-z0-9_]+/)) {
                link = substr(L[j], RSTART, RLENGTH)
                sub(/.*#/, "", link)
                gsub(/_/, "-", link)
                link = "clippy::" link
            }
            if (lint == "" && match(L[j], /`#\[deny\([a-z_:]+\)\]` on by default/)) {
                lint = substr(L[j], RSTART + 8, RLENGTH - 8)
                sub(/\).*/, "", lint)
            }
        }
        # rustc prints the `-D` note on the first hit of a lint only; every clippy hit carries the link to the lint's page.
        if (lint == "") lint = link
        text = ""
        if (loc != "") text = loc " "
        if (code != "") text = text code ": "
        else if (lint != "") text = text lint ": "
        else if (loc != "") text = loc ": "
        add(text msg)
    }
    # tsc: `src/main.tsx(10,5): error TS2322: message`
    for (i = from; i <= to; i++) if (L[i] ~ /^[^ ]+\([0-9]+,[0-9]+\): error TS[0-9]+: /) add(L[i])
    # playwright: `  1) [chromium] › spec.ts:10:5 › title`
    for (i = from; i <= to; i++) if (L[i] ~ /^ +[0-9]+\) \[/) add(trim(L[i]))
    # Vitest's failure details: ` FAIL  tests/logViewer.test.tsx > title`.
    for (i = from; i <= to; i++) if (L[i] ~ /^ *FAIL +[^ ]+\.test\.[^ ]+/) add(trim(L[i]))
}

# A job killed for memory: the job's `oom_kill` count (cargo reports the killed compiler as an exit status or `signal: 9`).
function memory_errors(from, to,   i, n, proc, f) {
    n = 0
    proc = ""
    for (i = from; i <= to; i++) {
        if (L[i] ~ /^oom_kill [0-9]+$/) { split(L[i], f, " "); if (f[2] + 0 > n) n = f[2] + 0 }
        if (proc == "" && L[i] ~ /process didn't exit successfully: `/) {
            if (match(L[i], /--crate-name [A-Za-z0-9_]+/)) proc = "rustc " substr(L[i], RSTART + 13, RLENGTH - 13)
            else if (match(L[i], /`[^ `]+/)) { proc = substr(L[i], RSTART + 1, RLENGTH - 1); sub(/.*\//, "", proc) }
        }
    }
    if (proc == "") proc = "a process"
    if (n > 0) add("oom_kill " n ": " proc " killed (signal 9, exit code 137)")
}

# The docker or compose error of a preparation or a container that did not start.
function docker_errors(from, to,   i) {
    for (i = from; i <= to; i++) if (L[i] ~ DOCKER) add(L[i])
}

# A check's own findings: a function CRAP or the coverage floor names, a large file, a loom mutant that lives, a Quint model that fails or a witness that holds.
function check_errors(from, to,   i, j, on, start) {
    on = 0
    start = from - 1
    for (i = from; i <= to; i++) {
        if (L[i] ~ /^\[step [0-9]+ .*: (passed|failed)/) {
            # A `just ci` run nested in the step failed: the lines it printed before its own marker are its findings.
            marker_depth = L[i]
            sub(/^\[step /, "", marker_depth)
            sub(/ .*/, "", marker_depth)
            if (marker_depth + 0 > depth + 0 && L[i] ~ /: failed/) for (j = start + 1; j < i; j++) if (!noise(L[j])) add(trim(L[j]))
            start = i
            continue
        }
        if (L[i] ~ /^(CRAP gate|Coverage floor) FAILED: /) { add(L[i]); on = 1; continue }
        if (on && L[i] ~ /^  [0-9a-z]/) { add(trim(L[i])); continue }
        on = 0
        if (L[i] ~ /^ +[0-9]+ lines +[0-9.]+ KB /) add(trim(L[i]))
        if (L[i] ~ /^[^ ]+ turns test-hooks on through a dependency/) add(L[i])
        if (L[i] ~ /^(FAIL .+: |ci-output-test: [0-9]+ of [0-9]+ checks failed)/) add(L[i])
        if (L[i] ~ /build compiles test-hooks of:$/) { add(L[i]); for (j = i + 1; j <= to && L[j] ~ /^[a-z]+\+[^ ]+$/; j++) add(L[j]) }
        if (L[i] ~ /^mutant .* (SURVIVED|failed without)/) add(L[i])
        if (L[i] ~ /loom models passed, [0-9]+ expected/) add(L[i])
        if (L[i] ~ /^witness .* was not violated: /) add(L[i])
        if (L[i] ~ /^model [^ ]+: /) add(L[i])
        if (L[i] ~ /^(\[violation\]|\[QNT[0-9]+\]| ?Error \[QNT[0-9]+\])/) add(trim(L[i]))
    }
}

# A bun project's failed check: the lines between its `-- <project>: <check>` line and its `FAILED` line, one finding each.
function bun_errors(from, to,   i, start, project, check, j) {
    start = 0
    for (i = from; i <= to; i++) {
        if (L[i] ~ /^-- .*: .* FAILED$/) {
            project = L[i]; sub(/^-- /, "", project); sub(/: .*/, "", project)
            check = L[i]; sub(/^-- [^:]*: /, "", check); sub(/ FAILED$/, "", check); sub(/:.*/, "", check)
            for (j = start + 1; j < i; j++) if (!noise(L[j]) && L[j] !~ /^-- /) add(project " " check ": " trim(L[j]))
            start = i
        } else if (L[i] ~ /^-- /) start = i
        else if (L[i] ~ /^[^ ]+: bun install --frozen-lockfile failed/) add(L[i])
        else if (L[i] ~ /^[^ ]+ has no bun.lock/ || L[i] ~ /^[^ ]+\/deps.json is not JSON/) add(L[i])
    }
}

# The failed and killed tests of a nextest run in [from, to]: one line each, the panic's place and its first 8 lines.
function test_errors(from, to,   i, j, k, kind, name, t, fields, n, place, msg, taken, line, key) {
    ntests = 0
    for (i = from; i <= to; i++) {
        if (L[i] !~ BAD) continue
        t = L[i]
        gsub(/\[ +/, "[", t)
        sub(/\( *[0-9]+\/[0-9]+\) /, "", t)
        n = split(t, fields, " ")
        kind = fields[1]
        name = fields[4]
        for (k = 5; k <= n; k++) name = name " " fields[k]
        key = fields[3] " " name
        if (key in tseen) continue
        tseen[key] = 1
        if (kind == "TIMEOUT") {
            T[++ntests] = "TIMEOUT " name " after " substr(fields[2], 2, length(fields[2]) - 2)
            continue
        }
        place = ""
        msg = ""
        taken = 0
        for (j = i + 1; j <= to; j++) {
            line = trim(L[j])
            if (L[j] ~ STATUS || line ~ /^Summary \[/ || line ~ /^Cancel/ || line ~ /^-+$/ || line ~ /^(─)+$/) break
            if (place == "") {
                if (match(line, /panicked at [^ ]+:[0-9]+:[0-9]+:?/)) {
                    place = substr(line, RSTART + 12, RLENGTH - 12)
                    sub(/:$/, "", place)
                    sub(/:[0-9]+$/, "", place)
                }
                continue
            }
            if (line ~ /^note: run with/ || line ~ /^stack backtrace:/) break
            if (line == "") continue
            msg = (taken == 0 ? "" : msg " | ") line
            if (++taken == 8) break
        }
        if (place == "") T[++ntests] = kind " " name
        else T[++ntests] = kind " " name ": " place ": " msg
    }
    for (i = 1; i <= ntests; i++) if (length(T[i]) > 300) T[i] = cut(T[i], 297) "..."
}

# The first n bytes of s, ended before a multibyte character that the cut would split (awk counts bytes here, under LC_ALL=C).
function cut(s, n,   t, k) {
    if (!byte_table_ready) { for (k = 128; k < 256; k++) BYTE_AT[sprintf("%c", k)] = k; byte_table_ready = 1 }
    t = substr(s, 1, n)
    k = BYTE_AT[substr(s, n + 1, 1)]
    if (k < 128 || k > 191) return t
    while (t != "" && BYTE_AT[substr(t, length(t), 1)] >= 128 && BYTE_AT[substr(t, length(t), 1)] <= 191) t = substr(t, 1, length(t) - 1)
    return substr(t, 1, length(t) - 1)
}

# The tests the replay step ran: one nextest run per model, each with its own Summary.
function replay_summary(from, to,   i, ran, total) {
    total = 0
    for (i = from; i <= to; i++) {
        if (L[i] ~ /^ *Summary \[/ && match(L[i], /[0-9]+ tests? run/)) {
            ran = substr(L[i], RSTART, RLENGTH)
            sub(/ .*/, "", ran)
            total += ran
        }
    }
    return total " tests run"
}

# The counts of nextest's Summary and the slowest test of the list `slowest_tests` writes after it, `<name> <seconds>s`.
function test_summary(from, to,   i, n, rest, secs, s, summary_line, slowest, over, counts) {
    s = ""
    summary_line = ""
    slowest = ""
    over = ""
    for (i = from; i <= to; i++) {
        # `slow-tests.sh`'s heading: how many ran over the soft limit of 5 s and over the hard limit of 10 s.
        if (L[i] ~ /^Slow tests \(.*\): [0-9]+ over 5 s, [0-9]+ over 10 s$/ && over == "") {
            over = L[i]
            sub(/^[^:]*\): /, "", over)
            split(over, counts, / over 5 s, | over 10 s/)
            over = counts[1] " over 5 s (" counts[2] " over 10 s), listed at the end of the step"
        }
        if (L[i] ~ /^ *Summary \[/ && summary_line == "") summary_line = trim(L[i])
        if (L[i] ~ /^Slowest [0-9]+ tests/ && slowest == "" && i < to && L[i + 1] ~ /^[0-9.]+ /) {
            rest = L[i + 1]
            secs = rest
            sub(/ .*/, "", secs)
            sub(/^[0-9.]+ +/, "", rest)
            sub(/^\( *[0-9]+\/[0-9]+\) +[^ ]+ +/, "", rest)
            slowest = trim(rest) " " secs "s"
        }
    }
    if (match(summary_line, /[0-9]+ tests? run/)) s = substr(summary_line, RSTART, RLENGTH)
    if (match(summary_line, /[0-9]+ skipped/) && substr(summary_line, RSTART, 2) != "0 ") s = s ", " substr(summary_line, RSTART, RLENGTH)
    sub(/ tests? run/, " tests run", s)
    if (slowest != "") s = s ", slowest " slowest
    if (over != "") s = s ", " over
    return s
}

# The last 20 lines of [from, to] that are none of the lines a run never prints.
function fallback(from, to,   i, n, picked) {
    n = 0
    for (i = to; i >= from && n < 20; i--) if (!noise(L[i])) { picked[++n] = L[i] }
    for (i = n; i >= 1; i--) add(picked[i])
}

# The last line of [from, to] that is none of the lines a run never prints.
function last_line(from, to,   i) {
    for (i = to; i >= from; i--) if (!noise(L[i])) return trim(L[i])
    return ""
}

# The summary a step's result line carries, from the lines of the step.
function step_summary(name, from, to,   i, n, removed, kept, s, f) {
    if (name == "tests") return test_summary(from, to)
    if (name == "checks" || name == "openspec" || name == "no-docker") return last_line(from, to)
    if (name == "lock") return "Cargo.lock up to date"
    if (name == "clippy") return "workspace, all targets"
    if (name == "doc") return "workspace docs, warnings denied"
    if (name == "build") return "CI image built"
    if (name == "crap" || name == "coverage") {
        for (i = to; i >= from; i--) if (L[i] ~ /^(CRAP gate|Coverage floor) PASSED: /) { s = L[i]; sub(/^[^:]*: /, "", s); return s }
        return ""
    }
    if (name == "union") {
        for (i = from; i <= to; i++) if (L[i] ~ /^the lab hits [0-9]+ lines the gate does not/) return L[i]
        return ""
    }
    if (name == "model") { n = 0; for (i = from; i <= to; i++) if (L[i] ~ /^witness .* violated$/) n++; return n " witnesses violated" }
    if (name == "replay") return replay_summary(from, to)
    if (name == "models") {
        n = 0
        for (i = from; i <= to; i++) if (L[i] ~ /^Model passed: /) n++
        return n (n == 1 ? " model" : " models")
    }
    if (name == "mutants") { n = 0; for (i = from; i <= to; i++) if (L[i] ~ /^mutant .* killed by /) n++; return n " killed" }
    if (name == "unit tests") { for (i = from; i <= to; i++) if (match(L[i], /^Ran [0-9]+ tests/)) return substr(L[i], 5, RLENGTH - 4); return "" }
    if (name == "browser tests") { for (i = from; i <= to; i++) if (match(L[i], /^ *[0-9]+ passed/)) return trim(substr(L[i], RSTART, RLENGTH)); return "" }
    if (name == "volumes") {
        removed = 0; kept = 0
        for (i = from; i <= to; i++) { if (L[i] ~ /^removed /) removed++; if (L[i] ~ /^kept /) kept++ }
        return removed " removed, " kept " kept"
    }
    if (name == "tag" || name == "dispatch" || name == "image" || name == "debian" || name == "db-image" || name == "connections") return last_line(from, to)
    return ""
}

# The errors of a failed step in [from, to] of kind `compile` (a build or any other step) or `tests`, capped.
function step_errors(kind, from, to,   i, shown, unrun) {
    reset_errors()
    if (kind == "tests") {
        test_errors(from, to)
        shown = 0
        for (i = 1; i <= ntests; i++) {
            if (shown == TESTCAP) break
            print T[i]
            shown++
        }
        if (ntests > shown) print "… " (ntests - shown) " more failed tests in " logname
        unrun = nextest_unrun(L, from, to)
        if (unrun != "") print unrun
        if (shown > 0 || unrun != "") for (i = from; i <= to; i++) if (L[i] ~ /^ *Cancel(l)?ing /) print trim(L[i])
        if (shown > 0) for (i = from; i <= to; i++) if (L[i] ~ /^model [^ ]+: /) print trim(L[i])
        memory_errors(from, to)
        if (shown == 0 && unrun == "" && nerr == 0) fallback(from, to)
        for (i = 1; i <= nerr; i++) print E[i]
        # One nextest run per model in a `replay` step: the Summary of the run that failed, else the last.
        for (i = from; i <= to; i++) if (L[i] ~ /^ *Summary \[/ && L[i] ~ /[0-9]+ failed/) { print trim(L[i]); return }
        for (i = to; i >= from; i--) if (L[i] ~ /^ *Summary \[/) { print trim(L[i]); break }
        return
    }
    tool_errors(from, to)
    memory_errors(from, to)
    docker_errors(from, to)
    check_errors(from, to)
    bun_errors(from, to)
    if (nerr == 0) fallback(from, to)
    for (i = 1; i <= nerr; i++) {
        if (i > STEPCAP) break
        print E[i]
    }
    if (nerr > STEPCAP) print "… " (nerr - STEPCAP) " more errors in " logname
}

function result(name, ok, code, secs, summary) {
    if (ok) {
        printf "%s %s: passed in %s", label, name, duration(secs)
        if (summary != "") printf ", %s", summary
        printf "\n"
    } else printf "%s %s: FAILED (exit %s) in %s\n", label, name, code, duration(secs)
}

function step(name, ok, code, secs, from, to,   start, ts, i) {
    if (name == "compile-and-test") {
        start = find("^ *Starting [0-9]+ tests? across", from, to)
        if (start == 0) {
            result("compilation", ok, code, secs, "")
            if (!ok) step_errors("compile", from, to)
            return
        }
        ts = 0
        for (i = start; i <= to; i++) if (match(L[i], /^ *Summary \[ *[0-9.]+s\]/)) { ts = substr(L[i], RSTART, RLENGTH); gsub(/[^0-9.]/, "", ts); ts = int(ts + 0.5) }
        if (ts > secs) ts = secs
        result("compilation", 1, 0, secs - ts, "workspace test binaries")
        result("tests", ok, code, ts, ok ? test_summary(start, to) : "")
        if (!ok) step_errors("tests", start, to)
        return
    }
    result(name, ok, code, secs, ok ? step_summary(name, from, to) : "")
    if (!ok) step_errors(name == "tests" || name == "replay" ? "tests" : "compile", from, to)
}

END {
    TESTCAP = 80
    STEPCAP = 80
    seg = 1
    anyfail = 0
    for (i = 1; i <= nlines; i++) {
        if (match(L[i], "^\\[step " depth " .*: (passed|failed \\(exit [0-9]+\\)) in [0-9]+s\\]$")) {
            name = L[i]
            sub("^\\[step " depth " ", "", name)
            ok = (name ~ /: passed in/)
            code = 0
            if (!ok) { code = name; sub(/^.*failed \(exit /, "", code); sub(/\).*/, "", code) }
            secs = name; sub(/^.* in /, "", secs); sub(/s\]$/, "", secs)
            sub(/: (passed|failed).*$/, "", name)
            step(name, ok, code, secs + 0, seg, i - 1)
            if (!ok) anyfail = 1
            seg = i + 1
        }
    }
    # After the last marker: a failure outside any step, or what a step left.
    if (status != 0 && seg <= nlines) {
        reset_errors()
        tool_errors(seg, nlines)
        memory_errors(seg, nlines)
        docker_errors(seg, nlines)
        check_errors(seg, nlines)
        # A run ended by TERM, INT or HUP leaves the killed tool's lines, which are no finding.
        if (nerr == 0 && !anyfail && status != 143 && status != 130 && status != 129) fallback(seg, nlines)
        for (i = 1; i <= nerr; i++) print E[i]
    }
    exit anyfail
}
