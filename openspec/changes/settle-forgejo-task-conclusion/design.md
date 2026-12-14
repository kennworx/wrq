## Decisions

Match the task ID in the one-job log to the repository's tasks response. Read off the coordinator loop after cleanup releases the reservation. Extract task identity from complete early records before stream truncation. Keep it as an attempt fact, independent of log retention and available on recovery. The task conclusion wins even if the process exit differs. Keep both facts, bound the reads, fail closed, and reuse the existing credential.
