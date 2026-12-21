use std::collections::BTreeSet;
use satya::{compile_pss, engine};

#[test]
fn mixed_open_range_does_not_discard_disjoint_alternatives() {
    let model = compile_pss(r#"
component pss_top {
  action test {
    rand int z;
    constraint z in [1, 4, 9..12, 20..];
  };
};
"#).unwrap();
    let mut values = BTreeSet::new();
    for seed in 1..=200 {
        let run = engine::run_scenario(&model, "test", seed);
        let step = &run.steps[0];
        let z = step.fields.iter().find(|(name, _)| name == "z").unwrap().1;
        assert!(matches!(z, 1 | 4 | 9..=12 | 20..), "seed {seed}: {z}");
        assert_eq!(step.satisfied, step.total, "seed {seed}");
        values.insert(z);
    }
    assert!([1, 4, 9, 10, 11, 12].iter().all(|x| values.contains(x)), "{values:?}");
    assert!(values.iter().any(|x| *x >= 20));
}

#[test]
fn open_range_intersects_later_bounds_other_unions_and_equal_aliases() {
    let model = compile_pss(r#"
component pss_top {
  action test {
    rand int z; rand int alias_value;
    constraint z in [1, 4, 9..12, 20..];
    constraint alias_value in [2, 10..11, 30..];
    constraint alias_value == z;
    constraint z < 20;
  };
};
"#).unwrap();
    for seed in 1..=40 {
        let run = engine::run_scenario(&model, "test", seed);
        let step = &run.steps[0];
        let field = |name| step.fields.iter().find(|(key, _)| key == name).unwrap().1;
        assert!(matches!(field("z"), 10 | 11), "seed {seed}: {:?}", step.fields);
        assert_eq!(field("z"), field("alias_value"), "seed {seed}");
        assert_eq!(step.satisfied, step.total, "seed {seed}");
    }
}
