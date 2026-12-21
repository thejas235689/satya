//! Sequence constraints on an otherwise unordered schedule (PSS 3.1 §13.2).
use satya::{compile_pss, engine::{self, StepMode}};

const MODEL: &str = r#"
component c {
  action A {};
  action B {};
  action C {};
  action ordered {
    A first; B last; C middle;
    activity {
      schedule { last; first; middle; }
      constraint sequence {middle, last};
      constraint sequence {first, middle};
    }
  };
  action cyclic {
    A first; B last;
    activity {
      schedule { last; first; }
      constraint sequence {first, last};
      constraint sequence {last, first};
    }
  };
  action already_ordered {
    A first; B last;
    activity {
      last; first;
      constraint sequence {first, last};
    }
  };
};
"#;

#[test]
fn direct_schedule_satisfies_transitive_sequence_and_serializes_execution() {
    let model = compile_pss(MODEL).unwrap();
    let report = engine::run_scenario(&model, "ordered", 7);
    let actions: Vec<_> = report.steps.iter().map(|step| step.action.as_str()).collect();
    assert_eq!(actions, ["A", "C", "B"], "{report:?}");
    assert!(report.steps.iter().all(|step| step.mode == StepMode::Sequential && step.group == 0));
}

#[test]
fn cyclic_constraints_do_not_emit_an_invalid_schedule() {
    let model = compile_pss(MODEL).unwrap();
    let report = engine::run_scenario(&model, "cyclic", 7);
    assert!(report.steps.is_empty(), "{report:?}");
    assert!(report.warnings.iter().any(|warning| warning.contains("cyclic sequence")));
}

#[test]
fn a_sequence_constraint_does_not_reorder_an_already_ordered_activity() {
    let model = compile_pss(MODEL).unwrap();
    let report = engine::run_scenario(&model, "already_ordered", 7);
    let actions: Vec<_> = report.steps.iter().map(|step| step.action.as_str()).collect();
    assert_eq!(actions, ["B", "A"], "{report:?}");
}
