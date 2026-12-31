//! PSS 3.1 state-object tests: actual values and ordered flow evidence,
//! not a green flag inferred merely from a parse or an empty scenario.
use satya::{compile_pss, engine::{run_scenario, Step}};

fn field(step: &Step, name: &str) -> i64 {
    step.fields.iter().find(|(key, _)| key == name)
        .unwrap_or_else(|| panic!("{name} missing in {:?}", step.fields)).1
}

#[test]
fn infer_power_up_once_before_five_reads() {
    let m = compile_pss(r#"
        enum power_mode_e { OFF, SLEEP, ON };
        state power_state_s {
            rand power_mode_e mode;
            constraint initial -> mode == OFF;
        }
        component pss_top {
            pool power_state_s pwr_pool; bind pwr_pool *;
            action power_up {
                input power_state_s curr; output power_state_s next;
                constraint curr.mode != ON; constraint next.mode == ON;
            }
            action rd {
                input power_state_s pwr;
                rand bit[16] offset;
                constraint pwr.mode == ON; constraint offset == 12;
            }
            action test { activity { repeat (5) { do rd; } } }
        }
    "#).unwrap();
    for seed in 0..8 {
        let s = run_scenario(&m,"test",seed);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.steps.len(),6);
        assert_eq!(field(&s.steps[0],"curr.mode"), 0);
        assert_eq!(field(&s.steps[0],"curr.initial"),1);
        assert_eq!(field(&s.steps[0],"next.mode"),2);
        assert_eq!(field(&s.steps[0],"next.initial"),0);
        assert_eq!(field(&s.steps[0],"next.prev.mode"),0);
        for st in &s.steps[1..] {
            assert_eq!(field(st,"pwr.mode"),2);
            assert_eq!(field(st,"pwr.initial"),0);
            assert_eq!(field(st,"offset"),12);
        }
        for st in &s.steps {
            assert!(!st.unresolved);
            assert!(st.flow.iter().all(|f| f.pool.as_deref()==Some("pwr_pool") && f.obj_id==Some(0)));
        }
    }
}

#[test]
fn prev_is_a_snapshot_of_last_committed_version() {
    let m = compile_pss(r#"
        state power_s {
            rand bit[4] mode;
            constraint initial -> mode == 0;
            constraint mode == prev.mode + 1;
        }
        component pss_top {
            pool power_s rail; bind rail *;
            action inc { output power_s next; }
            action rd { input power_s cur; }
            action test { activity { do inc; do inc; do inc; do rd; } }
        }
    "#).unwrap();
    let s = run_scenario(&m,"test",4);
    assert!(s.warnings.is_empty(), "{:?}",s.warnings);
    assert_eq!(s.steps.len(),4);
    for (i, st) in s.steps[..3].iter().enumerate() {
        assert!(!st.unresolved);
        assert_eq!(field(st,"next.mode"),i as i64+1);
        assert_eq!(field(st,"next.prev.mode"),i as i64);
    }
    assert_eq!(field(&s.steps[3],"cur.mode"),3);
    assert_eq!(field(&s.steps[3],"cur.prev.mode"),2);
}

#[test]
fn impossible_transition_is_unresolved_and_never_committed() {
    let m = compile_pss(r#"
        state power_s { rand bit[4] mode; constraint initial -> mode == 0;
            constraint mode == prev.mode + 1; }
        component pss_top {
            pool power_s rail; bind rail *;
            action bad { output power_s next; constraint next.mode == 9; }
            action rd { input power_s cur; }
            action test { activity { do bad; do rd; } }
        }
    "#).unwrap();
    let s = run_scenario(&m,"test",4);
    assert!(!s.warnings.is_empty());
    let st = s.steps.last().expect("read after rejected transition");
    assert_eq!(field(st,"cur.initial"),1);
    assert_eq!(field(st,"cur.mode"),0);
}

#[test]
fn distinct_state_owners_are_not_mixed() {
    let m = compile_pss(r#"
        state power_s { rand bit[4] mode; constraint initial -> mode == 0; }
        component pss_top {
            pool power_s rail_a; pool power_s rail_b;
            bind rail_a { a_up.next, a_rd.cur };
            bind rail_b { b_rd.cur };
            action a_up { output power_s next; constraint next.mode == 7; }
            action a_rd { input power_s cur; constraint cur.mode == 7; }
            action b_rd { input power_s cur; }
            action test { activity { do a_rd; do b_rd; } }
        }
    "#).unwrap();
    let s = run_scenario(&m,"test",11);
    assert!(s.warnings.is_empty(), "{:?}",s.warnings);
    assert_eq!(s.steps.len(),3);
    assert_eq!(field(&s.steps[1],"cur.mode"),7);
    assert_eq!(field(&s.steps[2],"cur.mode"),0);
    assert_eq!(s.steps[1].flow[0].pool.as_deref(),Some("rail_a"));
    assert_eq!(s.steps[2].flow[0].pool.as_deref(),Some("rail_b"));
}

#[test]
fn illegal_state_reference_never_falls_back_to_unrelated_field() {
    let m = compile_pss(r#"
        state power_s { rand bit[4] mode; constraint initial -> mode == 0; }
        component pss_top {
            pool power_s rail; bind rail *;
            action rd { input power_s cur; rand int mode;
                constraint mode == 4; constraint cur.prev.mode == 4; }
            action test { activity { do rd; } }
        }
    "#).unwrap();
    let s=run_scenario(&m,"test",2);
    assert!(s.warnings.iter().any(|w|w.contains("prev can be used only")), "{:?}",s.warnings);
    assert!(s.steps.iter().all(|st|st.unresolved));
}

#[test]
fn legal_component_lifecycle_and_two_step_inference() {
    let m=compile_pss(r#"
        enum power_e { OFF, SLEEP, ON };
        state power_s { rand power_e level; constraint initial -> level == OFF; }
        component pss_top {
            int ready;
            exec init_down { ready = 1; }
            exec init_up { ready = ready + 6; }
            pool power_s rail; bind rail *;
            action sleep { input power_s cur; output power_s next;
                constraint cur.level == OFF; constraint next.level == SLEEP; }
            action wake { input power_s cur; output power_s next;
                constraint cur.level == SLEEP; constraint next.level == ON; }
            action rd { input power_s cur; rand int observed;
                constraint cur.level == ON; constraint observed == ready; }
            action test { activity { do rd; } }
        }
    "#).unwrap();
    let s=run_scenario(&m,"test",2);
    assert!(s.warnings.is_empty(), "{:?}",s.warnings);
    assert_eq!(s.steps.len(),3);
    assert_eq!(field(&s.steps[0],"next.level"),1);
    assert_eq!(field(&s.steps[1],"next.level"),2);
    assert_eq!(field(&s.steps[2],"cur.level"),2);
    assert_eq!(field(&s.steps[2],"observed"),7);
}

#[test]
fn search_bound_is_incomplete_not_a_fabricated_state() {
    let m=compile_pss(r#"
        state counter_s { rand bit[4] value; constraint initial -> value == 0;
            constraint value == prev.value + 1; }
        component pss_top {
            pool counter_s counter; bind counter *;
            action inc { output counter_s next; }
            action goal { input counter_s current; constraint current.value == 5; }
            action probe { input counter_s current; }
            action test { activity { do goal; do probe; } }
        }
    "#).unwrap();
    let s=run_scenario(&m,"test",1);
    assert!(s.warnings.iter().any(|w| w.contains("4 actions / 128 numeric solves")), "{:?}",s.warnings);
    assert_eq!(s.steps.len(),2);
    assert!(s.steps[0].unresolved);
    assert_eq!(field(&s.steps[1],"current.value"),0);
    assert_eq!(field(&s.steps[1],"current.initial"),1);
}

#[test]
fn mixed_flow_and_concurrency_fail_without_claiming_a_state_transition() {
    let m=compile_pss(r#"
        state power_s { rand bit[4] mode; }
        buffer data_b { rand int v; }
        component pss_top {
            pool power_s rail; bind rail *;
            pool data_b buf; bind buf *;
            action mixed { output power_s next; output data_b data; }
            action rd { input power_s cur; }
            action test { activity { do mixed; parallel { do rd; do rd; } } }
        }
    "#).unwrap();
    let s=run_scenario(&m,"test",1);
    assert!(s.warnings.iter().any(|w| w.contains("mixed state/non-state")), "{:?}",s.warnings);
    assert!(s.warnings.iter().any(|w| w.contains("concurrent state reads require")), "{:?}",s.warnings);
    assert!(s.steps.iter().all(|st|st.unresolved));
}

#[test]
fn parallel_readers_share_committed_version_but_cannot_insert_writes() {
    let m=compile_pss(r#"
        state power_s { rand bit[4] mode; constraint initial -> mode == 0; }
        component pss_top {
            pool power_s rail; bind rail *;
            action wake { output power_s next; constraint next.mode == 5; }
            action sleep_a { output power_s next; constraint next.mode == 1; }
            action rd { input power_s cur; constraint cur.mode == 5; }
            action bad { input power_s cur; constraint cur.mode == 1; }
            action test { activity { do wake; parallel { do rd; do rd; } parallel { do sleep_a; do bad; } do rd; } }
        }
    "#).unwrap();
    let s=run_scenario(&m,"test",1);
    assert_eq!(s.steps.len(),6);
    assert_eq!(field(&s.steps[1],"cur.mode"),5);
    assert_eq!(field(&s.steps[2],"cur.mode"),5);
    assert_eq!(s.steps[1].group,s.steps[2].group);
    assert_ne!(s.steps[1].group,0);
    assert!(!s.steps[1].unresolved && !s.steps[2].unresolved);
    assert!(s.steps[3].unresolved && s.steps[4].unresolved);
    assert_eq!(field(&s.steps[5],"cur.mode"),5);
}
