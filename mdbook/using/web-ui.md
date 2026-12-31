# Embedded Web UI

The manager embeds and serves the React dashboard alongside `/api/v1/`:
- **Queue & Peer Views:** running jobs with live CPU sparklines, waiting jobs with exact blockers, fresh/stale peer queues, and active steal placeholders.
- **Job Detail & Windowed Log Viewer:** handles logs of hundreds of thousands of lines smoothly via server-side log windows and search, live tailing, step jump links, service filters for sidecars, and a TLA/Quint progress panel with level curves and size-aware resume forms.
- **Hosts & Stats:** per-host CPU set allocation (reserve / TLA / general), 10 s & 60 s pool loads, memory, disk floor, NVMe write rate, image sweep breakdown, and historical run figures.
- **Controls:** cancel jobs or reprioritize them while queued. TLA+ and Quint also support pause, resume, freeze, unfreeze, and hold. Destructive actions ask for confirmation.
- **History and host settings:** filter history and stats, or view the read-only host configuration.

The log viewer holds only the visible lines in the browser, offers a raw download, and stops following the tail when you scroll up. It interleaves stdout and stderr and labels each line by service. Stderr alone does not mark a line as an error. For jobs with sidecars, the viewer opens on the main service by default.

Hover over a job icon or focus it with the keyboard to read its label. Select the copy icon to copy the full job ID. A check mark confirms the copy.
