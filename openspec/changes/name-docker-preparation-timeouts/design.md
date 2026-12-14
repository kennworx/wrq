## Decision

Killing a stalled Docker client does not undo the daemon-side operation. Retry only inspection or creation of a named volume, at the individual call boundary with the same arguments and bound. A timeout diagnostic uses the operation and safe resource identifiers rather than the full command line. A Docker refusal does not trigger a timeout retry.

Initial and follow-up pool image checks keep the readiness allowance and add the runner's Docker time for claiming the Compose project name. A Ready check performs that claim before replying, so its transport deadline must allow both volume-create calls and their label checks without changing any Docker bound.

A pool start can lose its exec reply while preparation is still in progress. A terminal preparation timeout before any launch is stored on the runner as a refusal for that attempt. Recovery or polling reads it; neither a lost reply nor a duplicate start request reruns the start.
