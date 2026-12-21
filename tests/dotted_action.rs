use satya::{compile_pss, engine::run_scenario};

const MODEL: &str = r#"
    component leaf_c { action leaf { rand int v; } };
    component branch_c {
        leaf_c child;
        action nested { activity { do child.leaf with { v == 8; }; }; };
    };
    component pss_top {
        branch_c a;
        branch_c b;
        action test {
            activity {
                do b.child.leaf with { v == 7; };
                do a.nested;
            };
        };
        action wrong {
            activity {
                do ghost.child.leaf;
                do a.leaf;
            };
        };
    };
"#;

#[test]
fn dotted_actions_walk_actual_relative_instance_paths() {
    let model = compile_pss(MODEL).unwrap();
    let scenario = run_scenario(&model, "test", 23);
    assert_eq!(scenario.steps.len(), 2);
    for (step, path, value) in [
        (&scenario.steps[0], "pss_top.b.child", 7),
        (&scenario.steps[1], "pss_top.a.child", 8),
    ] {
        assert!(!step.unresolved, "{:?}", scenario.warnings);
        assert_eq!(step.component, path);
        assert_eq!(step.action, "leaf");
        assert_eq!(step.fields.iter().find(|(name, _)| name == "v").unwrap().1, value);
    }
}

#[test]
fn invalid_dotted_references_do_not_fall_back_to_global_actions() {
    let model = compile_pss(MODEL).unwrap();
    let scenario = run_scenario(&model, "wrong", 23);
    assert_eq!(scenario.steps.len(), 2);
    assert!(scenario.steps.iter().all(|step| step.unresolved));
}
