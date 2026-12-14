## Decisions

The resolution stays on every record in milliseconds. `coarse` is derived from it when the
record is written (more than ten seconds), so a page can say "about a minute" for TLC without
knowing the engines. It defaults to false, so records spooled before this change still read.

Sequence numbers are scoped to an attempt (see "Report sequenced level facts"): a resumed
attempt numbers its own facts from 1 and the coordinator appends them to the run's series after
the earlier attempts' rows. The series of the run therefore continues without a repeated row,
and a replayed observation of either attempt changes nothing.

tlx's end is still decided from the filesystem snapshot, never from a log line.

## Verification

Unit tests cover the tlx command, the resolution constants and TLC minute lines. The Docker
check runs the fake engine through a pause at a cap and a resume with the real coordinator and
runner, and was shown failing when the supervisor dropped the prior-series baseline or the
resume marker.
