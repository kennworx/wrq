## Design

Use the existing profile builder and eligible-attempt index. Resolve attempt starts and CPU declarations from coordinator job records, and read raw samples by container within each attempt's bounds. The requested attempt is excluded from its own history. Missing job records or starts count as missing coverage, not zero CPU. Read failures leave job detail available with a metric-store-unavailable notice. Running elapsed time is computed at response time. An ended attempt gets its own single-attempt series independently of the history minimum.
