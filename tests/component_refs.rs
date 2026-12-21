use satya::{compile_pss, engine};

#[test]
fn explicitly_bound_component_references_keep_distinct_instance_identity() {
    let model = compile_pss(include_str!("repro/component_ref_identity.pss")).unwrap();
    let scenario = engine::run_scenario(&model, "a", 1);
    assert!(scenario.warnings.is_empty(), "{:?}", scenario.warnings);
    let fields = &scenario.steps[0].fields;
    let get = |field: &str| fields.iter().find(|(name, _)| name == field).map(|(_, v)| *v);
    assert_eq!(get("after"), Some(99));
    assert_eq!(get("control"), Some(7));
    assert_eq!(get("target.v"), None, "the parameter is not itself an instance");
}

#[test]
fn a_null_component_ref_does_not_mutate_an_instance() {
    let model = compile_pss(r#"
        component child { int v; };
        component pss_top {
            child instance;
            function void bad(ref child target) { target.v = 99; }
            exec init_up {
                ref child unbound;
                bad(unbound);
            }
            action a {};
        };
    "#).unwrap();
    let scenario = engine::run_scenario(&model, "a", 1);
    assert!(scenario.warnings.iter().any(|w| w.contains("cannot dereference null ref target")));
    assert!(!scenario.steps[0].fields.iter().any(|(name, _)| {
        name == "comp.instance.v" || name == "target.v"
    }));
}

#[test]
fn component_ref_rebinds_the_handle_without_copying_or_mutating_outside_init() {
    let model = compile_pss(r#"
        component child { int v; };
        component pss_top {
            child left;
            child right;
            function void set_value(ref child target, int n) { target.v = n; }
            exec init_up {
                ref child handle = left;
                set_value(handle, 5);
                handle = right;
                set_value(handle, 12);
            }
            action a {
                int result_left;
                int result_right;
                exec pre_solve {
                    ref child wrong_phase = comp.left;
                    set_value(wrong_phase, 99);
                    result_left = wrong_phase.v;
                    result_right = comp.right.v;
                }
            };
        };
    "#).unwrap();
    let scenario = engine::run_scenario(&model, "a", 1);
    let fields = &scenario.steps[0].fields;
    assert!(fields.contains(&("result_left".into(), 5)));
    assert!(fields.contains(&("result_right".into(), 12)));
    assert!(scenario.warnings.iter().any(|w| w.contains("only supported during component initialization")));
}
