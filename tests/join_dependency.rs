use satya::{compile_pss, engine::{run_scenario, StepMode}};

fn model(join: &str) -> satya::ir::Model {
    compile_pss(&format!(r#"
        component pss_top {{
            action A {{ }}
            action B {{ }}
            action C {{ }}
            action D {{ }}
            action test {{
                activity {{
                    region: parallel {} {{
                        first: do A;
                        second: do B;
                    }};
                    continuation: do C;
                    do D;
                }};
            }};
        }};
    "#, join)).unwrap()
}

#[test]
fn labelled_join_keeps_wait_relationship_separate_from_parallel_membership() {
    let scenario = run_scenario(&model("join_branch(first)"), "test", 7);
    let join = &scenario.joins[0];
    assert_eq!(join.policy, "branch");
    assert_eq!(join.selected_branches, vec![0]);
    assert_eq!(join.branch_steps, vec![0..1, 2..3]);
    assert_eq!(join.continuation_steps, 1..2);
    let [a, c, b, d] = &scenario.steps[..] else { panic!("four steps expected") };
    assert_eq!((&a.action[..], &c.action[..], &b.action[..], &d.action[..]), ("A", "C", "B", "D"));
    assert_eq!((a.mode, a.group, b.mode, b.group), (StepMode::Parallel, join.group, StepMode::Parallel, join.group));
    assert_eq!((c.mode, c.group, d.mode, d.group), (StepMode::Sequential, 0, StepMode::Sequential, 0));
}

#[test]
fn runtime_first_is_not_reported_as_no_dependency_or_a_static_choice() {
    let none = run_scenario(&model("join_none"), "test", 7);
    let first = run_scenario(&model("join_first(1)"), "test", 7);
    assert_eq!(none.joins[0].policy, "none");
    assert_eq!(first.joins[0].policy, "first");
    assert_eq!(first.joins[0].count, Some(1));
    assert!(first.joins[0].selected_branches.is_empty());
    assert_eq!(first.joins[0].continuation_steps, 0..1);
    assert_ne!(first.joins, none.joins);
}

#[test]
fn join_select_records_the_seeded_branch_without_grouping_the_continuation() {
    let scenario = run_scenario(&model("join_select(1)"), "test", 7);
    let join = &scenario.joins[0];
    assert_eq!(join.policy, "select");
    assert_eq!(join.count, Some(1));
    let branch = join.selected_branches[0];
    assert_eq!(join.selected_branches.len(), 1);
    assert_eq!(join.branch_steps[branch], 0..1);
    assert_eq!(join.continuation_steps, 1..2);
    assert_eq!(scenario.steps[1].group, 0);
    assert_eq!(scenario.steps[1].action, "C");
}
