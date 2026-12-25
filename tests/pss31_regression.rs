//! Variants of the CLI suite that exercise interaction between features.
use satya::{compile_pss, engine::{run_scenario, Step}};

fn number(step: &Step, key: &str) -> i64 {
    step.fields.iter().find(|(k, _)| k == key).unwrap().1
}

fn text<'a>(step: &'a Step, key: &str) -> &'a str {
    &step.strings.iter().find(|(k, _)| k == key).unwrap().1
}

#[test]
fn sparse_values_survive_exclusions_and_extension() {
    let model = compile_pss(r#"
        enum route_e : bit[6] {};
        extend enum route_e { SKIP = 7, LEFT = 36, RIGHT = 4 };
        component pss_top { action test {
            route_e in [RIGHT, LEFT] preferred;
            rand route_e selected;
            constraint selected != SKIP;
        } }
    "#).unwrap();
    for seed in 1..=128 {
        let scenario = run_scenario(&model, "test", seed);
        let step = &scenario.steps[0];
        assert_eq!(number(step, "preferred"), 36);
        assert!(matches!(number(step, "selected"), 4 | 36));
        assert_eq!(step.satisfied, step.total);
    }
    assert!(compile_pss("enum a : bit[3] { X=7 }; extend enum a { Y };").is_err());
}

#[test]
fn open_ranges_and_signed_assignments_respect_width() {
    let model = compile_pss(r#"
        component pss_top { action test {
            int[4] in [..-2] min_val;
            rand int[6] in [-7..-3] sample;
            bit[3] in [6,2,5] fallback;
            int[5] delta;
            exec pre_solve { delta = -3; }
        } }
    "#).unwrap();
    for seed in 1..=20 {
        let scenario = run_scenario(&model, "test", seed);
        let step = &scenario.steps[0];
        assert_eq!(number(step, "min_val"), -8);
        assert_eq!(number(step, "fallback"), 2);
        assert_eq!(number(step, "delta"), -3);
        assert!((-7..=-3).contains(&number(step, "sample")));
        assert_eq!(step.satisfied, step.total);
    }
}

#[test]
fn constrained_text_is_decoded_and_scoped_to_each_traversal() {
    let m = compile_pss(r#"
        struct status_s {
            rand bit enabled;
            rand string state_str;
            constraint { if (enabled) { state_str == "awake"; } else { state_str == "asleep"; } }
        }
        component pss_top {
            action sample { rand status_s status; string msg;
                exec post_solve { msg = status.state_str.upper(); }
            }
            action idle { string msg; }
            action test { activity { do sample; do idle; } }
        }
    "#).unwrap();
    let mut observed = [false; 2];
    for seed in 1..=32 {
        let s = run_scenario(&m, "test", seed);
        let first = &s.steps[0];
        let i = number(first, "status.enabled") as usize;
        observed[i] = true;
        assert_eq!(text(first, "msg"), ["ASLEEP", "AWAKE"][i]);
        assert!(!first.fields.iter().any(|(k, _)| k == "status.state_str"));
        assert_eq!(text(&s.steps[1], "msg"), "");
    }
    assert_eq!(observed, [true, true]);
}

#[test]
fn search_includes_overlaps_and_only_templates_expand() {
    let m = compile_pss(r#"
        component pss_top { action test {
            string src; list<int> places; int n; int idx;
            string plain; string formatted;
            exec pre_solve {
                src = "aaaa"; places = src.find_all("aa");
                n = places.size(); idx = places[2];
                plain = "{% repeat (3) %}abc{%%}";
                formatted = """{% repeat (k : 2) %}v{{k+2}}{%%}""";
            }
        } }
    "#).unwrap();
    let s = run_scenario(&m, "test", 3);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    let st = &s.steps[0];
    assert_eq!(number(st, "n"), 3);
    assert_eq!(number(st, "idx"), 2);
    assert_eq!(text(st, "plain"), "{% repeat (3) %}abc{%%}");
    assert_eq!(text(st, "formatted"), "v2v3");
}

#[test]
fn ambiguous_writers_do_not_create_fabricated_data() {
    let m = compile_pss(r#"
        buffer data_b { rand int tag; }
        component pss_top {
            pool data_b mem; bind mem *;
            action p { output data_b tx; }
            action q { output data_b tx; }
            action r { input data_b rx; }
            action test { activity { do r; } }
        }
    "#).unwrap();
    let s = run_scenario(&m, "test", 5);
    assert_eq!(s.steps.len(), 1);
    assert!(s.steps[0].flow[0].obj_id.is_none());
    assert!(!s.warnings.is_empty());
}

#[test]
fn initial_slot_is_reused_until_and_after_a_transition() {
    let m = compile_pss(r#"
        state power_s { rand bit[3] level; constraint initial -> level == 3; }
        component pss_top {
            pool [1] power_s rail; bind rail *;
            action read { input power_s p; }
            action write { output power_s p; constraint p.level == 5; }
            action test { activity { do read; do read; do write; do read; } }
        }
    "#).unwrap();
    let s = run_scenario(&m, "test", 1);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    assert_eq!(s.steps.len(), 4);
    for (i, st) in s.steps.iter().enumerate() {
        assert_eq!(st.flow[0].obj_id, Some(0));
        assert_eq!(number(st, "p.initial"), i64::from(i < 2));
        assert_eq!(number(st, "p.level"), if i < 2 { 3 } else { 5 });
    }
}

#[test]
fn port_lists_override_a_wildcard_on_another_pool() {
    let m = compile_pss(r#"
        buffer data_b { rand int tag; }
        component pss_top {
            pool data_b other; pool data_b channel;
            bind channel {p.tx, r.rx}; bind other *;
            action p { output data_b tx; constraint tx.tag == 93; }
            action q { output data_b tx; constraint tx.tag == 17; }
            action r { input data_b rx; }
            action test { activity { do q; do r; } }
        }
    "#).unwrap();
    let s = run_scenario(&m, "test", 1);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    assert_eq!(s.steps.len(), 3);
    assert_eq!(s.steps[0].flow[0].pool.as_deref(), Some("other"));
    assert_eq!(s.steps[1].flow[0].pool.as_deref(), Some("channel"));
    assert_eq!(s.steps[2].flow[0].pool.as_deref(), Some("channel"));
    assert_eq!(number(&s.steps[2], "rx.tag"), 93);
}

#[test]
fn inline_and_named_monitors_observe_the_same_trace() {
    let m = compile_pss(r#"
        component pss_top {
            action write {}
            action read { rand int core; constraint core == 4; }
            monitor ordered { activity { do write; do read; } }
            c1: cover ordered;
            c2: cover { read r; activity { do write; r with core == 4; } }
            c3: cover { read r; activity { do write; r; } constraint r.core == 4; }
            action test { activity { do write; do read; } }
        }
    "#).unwrap();
    let s = run_scenario(&m, "test", 1);
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
    for name in ["ordered", "c2", "c3"] {
        assert!(s.monitor_hits.contains(&(name.to_string(), 1)), "{:?}", s.monitor_hits);
    }
}
