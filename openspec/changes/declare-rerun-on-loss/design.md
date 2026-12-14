## Decision

The selected job's opt-in travels as an optional exec field or HTTP header. Remove the top-level job option from every declaration in the transmitted TOML because older parsers reject unknown job keys and validate all entries. The coordinator records the selected opt-in alongside the compatible TOML in the saved declaration. Runners do not act on the opt-in.
