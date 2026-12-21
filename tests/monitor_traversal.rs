//! Nested monitor traversal, PSS 3.1 §16.3.9.
use satya::{compile_pss, engine};

const SOURCE: &str = r#"
component unrelated {
  action Wrong {};
  monitor rw { activity { do Wrong; } }
};
component c {
  action Idle { rand int value; constraint value == 2; };
  action Read { rand int value; constraint value == 7; };
  action Write {};
  monitor rw {
    Read r;
    Write w;
    activity { sequence { do r; do w; } }
    constraint { r.value == 7; }
  }
  monitor rejected {
    Read r;
    activity { do r; }
    constraint { r.value == 99; }
  }
  monitor by_type {
    Idle r;
    activity { do r; do rw; }
    constraint { r.value == 2; }
  }
  monitor by_handle {
    Idle r;
    rw m;
    activity { do r; m; }
    constraint { r.value == 2; m.r.value == 7; }
  }
  monitor failed_constraint { activity { do rejected; } }
  monitor wrong_scope { activity { do missing::rw; } }
  monitor recursive { activity { do recursive; } }
  action test {
    activity {
      do Idle; do Read; do Write;
      cover by_type; cover by_handle;
      cover failed_constraint; cover wrong_scope; cover recursive;
    }
  };
  action incomplete {
    activity { do Idle; do Read; cover by_type; cover by_handle; }
  };
};
"#;

#[test]
fn monitor_types_and_handles_match_nested_scenarios_without_leaking_handles() {
    let mut model = compile_pss(SOURCE).unwrap();
    model.top = Some("c".to_string());
    let scenario = engine::run_scenario(&model, "test", 7);
    for name in ["by_type", "by_handle"] {
        assert!(scenario.monitor_hits.iter().any(|(n, hits)| n == name && *hits == 1), "{scenario:?}");
    }
    assert_eq!(scenario.monitor_hits.len(), 2, "{scenario:?}");
}

#[test]
fn incomplete_nested_scenarios_do_not_count() {
    let mut model = compile_pss(SOURCE).unwrap();
    model.top = Some("c".to_string());
    let scenario = engine::run_scenario(&model, "incomplete", 7);
    assert!(scenario.monitor_hits.is_empty(), "{scenario:?}");
}
