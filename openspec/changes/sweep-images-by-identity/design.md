## Decisions

- Keep the managed-image boundary, age floors and runner ownership of shared build tags. A component label does not pin a dangling derivative, and inherited labels do not prove production. Use the exact ID from the local ended attempt; leave the unverified backlog in place. Resolve attempt records with inventory, before starting the timed removal phase.
- Reuse the live queued build-key and durable ID reservation boundary. Unknown keys defer shared tagged build removal. The claim reservation remains across an unknown delete outcome; a definite engine refusal releases it.
- Reserve and re-inspect a candidate before non-forced removal by ID without parent pruning. The engine remains the last check for container use and dependent child images.
- Limit scheduled removal work to 128 attempts and stop starting attempts after ten seconds in the removal phase. Resume after the last attempted ID and wrap so definite refusals cannot starve the tail. Carry the count of remaining untagged IDs separately and warn after three completed over-limit passes with no removals.
