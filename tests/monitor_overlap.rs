//! Explicit parallel evidence for Portable Test and Stimulus 3.1 §16.3.5.
use satya::{compile_pss, engine};

const SOURCE: &str = r#"
component c {
  action A {};
  action B {};
  monitor m {
    A a;
    B b;
    activity { overlap { do a; do b; } }
  }
  monitor s {
    A a;
    B b;
    activity { schedule { do a; do b; } }
  }
  action sequential { activity { do A; do B; cover m; cover s; } };
  action simultaneous { activity { parallel { do A; do B; } cover m; } };
  action distinct_groups { activity {
    parallel { do A; do A; }
    parallel { do B; do B; }
    cover m;
  } };
  action scheduled { activity { schedule { do A; do B; } cover m; } };
};
"#;

#[test]
fn overlap_does_not_match_sequential_or_unrelated_parallel_steps() {
    let model = compile_pss(SOURCE).unwrap();
    for action in ["sequential", "distinct_groups", "scheduled"] {
        let scenario = engine::run_scenario(&model, action, 7);
        assert_eq!(scenario.monitor_hits.iter().find(|(name, _)| name == "m").map(|(_, hits)| *hits), None, "{action}: {scenario:?}");
        assert!(scenario.steps.iter().any(|st| st.action == "A"));
        assert!(scenario.steps.iter().any(|st| st.action == "B"));
        if action == "sequential" {
            assert_eq!(scenario.monitor_hits.iter().find(|(name, _)| name == "s").map(|(_, hits)| *hits), Some(1));
        }
    }
}

#[test]
fn overlap_matches_concrete_leaves_from_distinct_parallel_branches() {
    let model = compile_pss(SOURCE).unwrap();
    let scenario = engine::run_scenario(&model, "simultaneous", 7);
    assert_eq!(scenario.monitor_hits.iter().find(|(name, _)| name == "m").map(|(_, hits)| *hits), Some(1), "{scenario:?}");
}
