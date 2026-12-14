## Decisions

Sample `/proc/self/task` about every five seconds outside the coordinator loop. Read user and system CPU and the kernel thread name (the `comm` field) from each task's `stat`, so the name and CPU belong to the same reading. Use task ID and start time to distinguish reused IDs. Keep observed CPU after threads exit. CPU between a thread's last sample and its exit is not attributed.

Use `/proc/self/stat` for a separate process-only total, which includes threads that exited without being sampled. Use the newest baseline at least 60 seconds old for the minute figures. Keep the existing runner-use average, which includes waited-for child processes, unchanged. Version replies read a cached report without scanning tasks, and skip the optional field when it is unavailable.
