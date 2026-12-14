# Design
Save whether a validated job requires privileged services as pool job data.
Use the selected host's ledger config for eligibility and keep per-service
consent validation at submission. Default the saved requirement to false for
older pool records. Refuse a job when no host enables `allow_privileged`.
