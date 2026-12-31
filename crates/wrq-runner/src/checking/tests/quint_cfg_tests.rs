use crate::quint_cfg::named_invariants_only;

// r[verify jobs.quint-invariants]
#[test]
fn the_combined_invariant_is_dropped_when_named_ones_exist() {
    let cfg = "INIT q_init\nNEXT q_step\nINVARIANT q_inv\nINVARIANT q_inv_A\nINVARIANT q_inv_B\nCONSTRAINT q_constraint\n";
    assert_eq!(
        named_invariants_only(cfg),
        "INIT q_init\nNEXT q_step\nINVARIANT q_inv_A\nINVARIANT q_inv_B\nCONSTRAINT q_constraint\n"
    );
    let one = "INIT q_init\nINVARIANT q_inv\nINVARIANT q_inv_Only\n";
    assert_eq!(
        named_invariants_only(one),
        "INIT q_init\nINVARIANT q_inv_Only\n"
    );
}

// r[verify jobs.quint-invariants]
#[test]
fn a_cfg_without_named_invariants_is_unchanged() {
    for cfg in [
        "INIT q_init\nNEXT q_step\nINVARIANT q_inv\nCONSTRAINT q_constraint\n",
        "INIT q_init\nNEXT q_step\n",
        "",
    ] {
        assert_eq!(named_invariants_only(cfg), cfg);
    }
}

#[test]
fn nothing_but_the_combined_line_changes() {
    let cfg = "\\* q_inv comment\r\nINIT q_init\r\n  INVARIANT q_inv  \r\nINVARIANT q_inv_A\r\nINVARIANT Other\r\nCONSTRAINT q_constraint\r\nSPECIFICATION q_inv_x";
    let expected = "\\* q_inv comment\r\nINIT q_init\r\nINVARIANT q_inv_A\r\nINVARIANT Other\r\nCONSTRAINT q_constraint\r\nSPECIFICATION q_inv_x";
    assert_eq!(named_invariants_only(cfg), expected);
    assert_eq!(named_invariants_only(expected), expected);
}
