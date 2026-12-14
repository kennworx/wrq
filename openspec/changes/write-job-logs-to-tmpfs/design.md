## Decision

Bind the dedicated host tmpfs directory into the runner so it and the engine see the same files. Use runner and job subdirectories to separate instances and unambiguously identify abandoned logs. Log paths stay host-side; nothing is mounted into the job services.

Charge the per-service cap to the host reserve, not to job cgroups, and keep the charge until cleanup. Record the engine files' size before the engine or runner removes them; it is not a count of output across rotations.

Bind the saved stdout and stderr counts to the device and inode of each service's log file. Check that identity around both engine API reads and retry on a replacement; the reported replay sequence of retained output never resets.

Keep `!override` on logging to discard options from the submitted Compose file. Retry only on a logging rejection from the engine, before starting any services and inside the same create fence. Remove any partially created containers before retrying. Keep the refusal in memory until restart. Never include raw Compose output in runner diagnostics.
