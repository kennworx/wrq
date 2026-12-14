# Design

Share the common job record and step/resource detail between kinds. Container resources come
from its declaration; TLA resources come from the selected size in host config. Expose the TLA
spec and content id without serializing private submission fields. Apply project, worktree, kind
and outcome filters to rendered records so both jobs and history use each record's actual kind.
Test mixed container/TLA fixture stores through HTTP, including ended TLA history.

Persist the resolved size separately from the submitted override: history-based selection can
choose medium while `Job.tla.size` remains absent. Older records default the resolved field to
none and fall back to submitted/configuration/job declarations and then small.
