//! wrq's rule over the pinned patched Quint's emitted `.cfg`: name the violated invariant.

/// The checker lists the combined `INVARIANT q_inv` before the named `INVARIANT q_inv_<Name>`
/// lines and reports only the first invariant it finds violated, so it would never name the
/// violated one. When at least one named line exists, drop the combined line (the wrapper module
/// still defines `q_inv`); otherwise return the text unchanged. No other line changes.
pub(crate) fn named_invariants_only(cfg: &str) -> String {
    let named = cfg
        .lines()
        .any(|line| line.trim_start().starts_with("INVARIANT q_inv_"));
    if !named {
        return cfg.to_owned();
    }
    cfg.split_inclusive('\n')
        .filter(|line| line.trim() != "INVARIANT q_inv")
        .collect()
}
