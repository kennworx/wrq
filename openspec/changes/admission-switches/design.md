## Decision

Keep the switches in the parsed host config and default missing snapshot fields to off. The original requirement to declare a limit-mode pool is superseded by #1548: the hard-quota pool is always on, and only lent-pool reclaim requires nonempty general CPUs.
