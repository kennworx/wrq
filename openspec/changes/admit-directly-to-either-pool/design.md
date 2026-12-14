## Design

The ledger tests each allowed shared pool against its own capacity, load, brake and start receipts. Both use the same running forecast, including live use, ramp and burst. An uncertain reclaim still reserves tests CPU headroom. The coordinator saves the lent launch IDs and uses the admitted cpuset for Compose and the CI socket. Existing reclaim, growth and create-settlement protections still apply.
