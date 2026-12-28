INSERT INTO runner_usage_rollups
SELECT ts_ms / 3600000 * 3600000, build, sum(process_cpu_ms), max(rss_mib), max(threads),
       max(open_connections), max(queue_waiting), max(queue_running), count(*)
FROM runner_usage WHERE ts_ms <= (SELECT watermark_ms FROM runner_usage_retention) GROUP BY 1, build
ON CONFLICT(hour_ms, build) DO UPDATE SET
    process_cpu_ms = process_cpu_ms + excluded.process_cpu_ms,
    rss_mib_max = coalesce(max(rss_mib_max, excluded.rss_mib_max), rss_mib_max, excluded.rss_mib_max),
    threads_max = max(threads_max, excluded.threads_max),
    open_connections_max = coalesce(max(open_connections_max, excluded.open_connections_max), open_connections_max, excluded.open_connections_max),
    queue_waiting_max = coalesce(max(queue_waiting_max, excluded.queue_waiting_max), queue_waiting_max, excluded.queue_waiting_max),
    queue_running_max = coalesce(max(queue_running_max, excluded.queue_running_max), queue_running_max, excluded.queue_running_max),
    minutes = minutes + excluded.minutes;

INSERT INTO runner_thread_usage_rollups
SELECT t.ts_ms / 3600000 * 3600000, p.build, t.thread, sum(t.cpu_ms), max(t.threads)
FROM runner_thread_usage t JOIN runner_usage p ON t.ts_ms = p.ts_ms
WHERE t.ts_ms <= (SELECT watermark_ms FROM runner_usage_retention) GROUP BY 1, p.build, t.thread
ON CONFLICT(hour_ms, build, thread) DO UPDATE SET
    cpu_ms = cpu_ms + excluded.cpu_ms, threads_max = max(threads_max, excluded.threads_max);

INSERT INTO runner_path_usage_rollups
SELECT ts_ms / 3600000 * 3600000, path, status, sum(requests), sum(cpu_us), sum(bytes), max(p50_us), max(p99_us)
FROM runner_path_usage WHERE ts_ms <= (SELECT watermark_ms FROM runner_usage_retention) GROUP BY 1, path, status
ON CONFLICT(hour_ms, path, status) DO UPDATE SET
    requests = requests + excluded.requests, cpu_us = cpu_us + excluded.cpu_us, bytes = bytes + excluded.bytes,
    p50_us_max = max(p50_us_max, excluded.p50_us_max), p99_us_max = max(p99_us_max, excluded.p99_us_max);

DELETE FROM runner_path_usage WHERE ts_ms <= (SELECT watermark_ms FROM runner_usage_retention);
DELETE FROM runner_thread_usage WHERE ts_ms <= (SELECT watermark_ms FROM runner_usage_retention);
DELETE FROM runner_usage WHERE ts_ms <= (SELECT watermark_ms FROM runner_usage_retention);
