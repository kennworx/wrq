## Decisions

Format at the point of display. Rust and the page recognize a crate version and full Git SHA, with or without a build timestamp. Scripts consuming identities explicitly request long output. In Updates history, distinct names with the same short label use the last four build timestamp digits when available, adding earlier digits if needed and falling back to full names for any remaining collision. Keep the full name on each tooltip. Deploy formats its version fields but preserves paths and identities in diagnostic text.
