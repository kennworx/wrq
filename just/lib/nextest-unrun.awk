# One parser and diagnostic for the gate's completeness check and the compact CI report.
function nextest_unrun(lines, from, to,   i, line, counts, unrun, total) {
    for (i = from; i <= to; i++) {
        line = lines[i]
        if (line ~ /^ *Summary \[/) {
            unrun = 0
            if (line ~ /\] 0 tests? run:/) return "error: nextest ran zero tests"
            if (match(line, /[0-9]+\/[0-9]+ tests? run:/)) {
                split(substr(line, RSTART, RLENGTH), counts, /[\/ ]/)
                unrun = counts[2] - counts[1]; total = counts[2]
            }
        }
        if (line ~ /^warning: [0-9]+\/[0-9]+ tests were not run/) {
            match(line, /[0-9]+\/[0-9]+ tests were not run/)
            split(substr(line, RSTART, RLENGTH), counts, /[\/ ]/)
            unrun = counts[1]; total = counts[2]
        }
    }
    return unrun > 0 ? "error: nextest left " unrun "/" total " tests unrun" : ""
}

check_complete { nextest_lines[++nextest_count] = $0 }
END {
    if (check_complete) {
        nextest_error = nextest_unrun(nextest_lines, 1, nextest_count)
        if (nextest_error != "") { print nextest_error; exit 1 }
    }
}
