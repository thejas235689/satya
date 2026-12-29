//! Ensure reusable declarations survive lowering and affect execution.
use satya::{compile_pss, engine, solver};

#[test]
fn annotation_metadata_does_not_consume_the_decorated_element() {
    let m = compile_pss(
        r#"
        package tags {
            annotation note { string text; }
            annotation owner : note { int id; }
            @note {.text = "data"}
            buffer packet { @note {.text = "size"} rand int n; }
            component pss_top {
                compile if (false) { @note action disabled {} }
                @owner {.text = "send", .id = 6}
                action send { @note rand bit flag; }
                action test { activity { @note {.text = "step"}; do send; } }
            }
        }
    "#,
    )
    .unwrap();
    assert_eq!(
        m.annotation_types["tags::owner"]
            .base
            .as_ref()
            .unwrap()
            .name(),
        "note"
    );
    assert_eq!(m.annotations.len(), 5);
    assert_eq!(m.annotations[2].args[1].0, "id");
    assert!(m.annotations[2].target.is_some());
    assert!(m.annotations[4].target.is_none());
    assert!(!m.actions.contains_key("disabled"));
    assert_eq!(m.actions["send"].fields[0].name, "flag");
    let scenario = engine::run_scenario(&m, "test", 1);
    assert_eq!(scenario.steps[0].action, "send");
    assert!(compile_pss("@note {.n=1,.n=2} struct s {}").is_err());
    assert!(compile_pss("component c { @note }").is_err());
}

#[test]
fn local_and_extended_enum_domains_remain_distinct() {
    let m = compile_pss(
        r#"
        component local_c {
            enum tag_e { A = 11, B };
            action local_a { rand tag_e t; constraint t == B; }
        }
        package defs { enum tag_e {}; }
        package more { import defs::*; extend enum tag_e { A, B }; }
        component pss_top {
            import defs::*;
            import more::*;
            action other_a { rand tag_e t; constraint t == B; }
        }
    "#,
    )
    .unwrap();
    for (action, expected) in [("local_a", 12), ("other_a", 1)] {
        for seed in 0..12 {
            let r = solver::solve(&m, &m.actions[action], seed);
            assert_eq!(r.assignment.get("t"), Some(expected), "{action}: {r:?}");
            assert_eq!((r.satisfied, r.total), (1, 1), "{r:?}");
        }
    }
    assert!(compile_pss("enum tag_e { A }; extend enum tag_e { A };").is_err());
    assert!(compile_pss("enum tag_e { A }; extend enum tag_e { B = 0 };").is_err());
}

#[test]
fn package_coverage_ports_and_imported_monitor_are_sampled() {
    let m = compile_pss(
        r#"
        package shared {
            covergroup size_c(int len) {
                bytes: coverpoint len { bins tiny = [1..2]; bins max = [8]; }
            }
            monitor first_m { activity { do ship; } }
        }
        component pss_top {
            import shared::*;
            action ship {
                rand int x, y;
                size_c a(x);
                size_c b(.len(y));
            }
            action test { activity {
                do ship with { x == 1; y == 8; };
                do ship with { x == 8; y == 8; };
                cover first_m;
            } }
        }
    "#,
    )
    .unwrap();
    let sc = engine::run_scenario(&m, "test", 7);
    let bins = |name| sc.coverage.iter().find(|cp| cp.name == name).unwrap().bins;
    assert_eq!(bins("a.bytes"), Some((2, 2)));
    assert_eq!(bins("b.bytes"), Some((1, 2)));
    assert!(sc
        .monitor_hits
        .iter()
        .any(|(n, h)| n == "first_m" && *h > 0));
}

#[test]
fn solve_function_and_packed_sizes_have_concrete_values() {
    let m = compile_pss(
        r#"
        package util {
            solve function int next(int base) { return base + 16; }
            struct payload { int i; bit f; byte b; }
        }
        component pss_top {
            import util::*;
            action test {
                int addr;
                rand int n, bytes, bits;
                constraint {
                    n == sizeof_s<array<int, 10>>::nbits;
                    bytes == sizeof_s<array<bit[3], 5>>::nbytes;
                    bits == sizeof_s<payload>::nbits;
                }
                exec post_solve { addr = next(n); }
            }
        }
    "#,
    )
    .unwrap();
    let sc = engine::run_scenario(&m, "test", 7);
    let fields = &sc.steps[0].fields;
    for (name, expected) in [("n", 320), ("bytes", 2), ("bits", 41), ("addr", 336)] {
        assert!(fields.contains(&(name.into(), expected)), "{name}: {sc:?}");
    }
}
