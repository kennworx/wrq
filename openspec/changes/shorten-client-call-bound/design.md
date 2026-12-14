## Default and exceptions

Keep `WRQ_CALL_SECS` as the override. Use 10 seconds for ordinary calls, including each HTTP replay poll, each foreground lease renewal and each typed list page. None waits for a job to finish. Retain 30-second defaults for checksum-bearing runner version queries, detailed status, unpaged exec lists, history queries, exec wait (which may fetch logs from another host), resume checkpoint validation, reload validation, bulk cancellation, runner update actions and image operations that can wait on the engine.

Keep the existing submission intake allowance and independent client download and image cleanup limits. Do not recompute the advertised foreground lease grace using the shorter default; the 600-second reconnect default and coordinator lease grace are unchanged.
