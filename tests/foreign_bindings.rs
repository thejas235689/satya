//! Missing external implementations must never look like concrete stimulus.
use std::path::Path;
use std::process::Command;

use satya::{compile_pss, engine};

const PROTOTYPE: &str = "tests/feature_proof/slice-4/86-imported-prototype.pss";
const CLASS: &str = "tests/foreign_bindings/class.pss";
const TEMPLATE: &str = "tests/foreign_bindings/template.pss";

#[test]
fn foreign_calls_are_unresolved_in_the_engine_and_cli() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for (fixture, reason) in [
        (PROTOTYPE, "cannot execute `fp::twice`: no foreign binding"),
        (CLASS, "cannot execute `fp::foreign_c::get`: no foreign binding"),
        (TEMPLATE, "cannot execute `tp::compute`: a target-template implementation"),
    ] {
        let path = root.join(fixture);
        let model = compile_pss(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let s = engine::run_scenario(&model, "a", 1);
        assert_eq!(s.steps.len(), 1, "{fixture}");
        assert_eq!(s.concrete_steps(), 0, "{fixture}");
        assert!(s.steps[0].unresolved && s.steps[0].fields.is_empty(), "{fixture}");
        assert_eq!(s.warnings.iter().filter(|w| w.contains(reason)).count(), 1,
            "{fixture}: {:?}", s.warnings);

        for arguments in [&["solve"][..], &["gen", "--backend", "json"][..]] {
            let output = Command::new(env!("CARGO_BIN_EXE_satya"))
                .args(arguments).arg(&path).args(["--action", "a"])
                .output().unwrap();
            assert!(output.status.success(), "{fixture}: {:?}", output);
            let out = String::from_utf8(output.stdout).unwrap();
            assert!(out.contains(reason), "{fixture}: {out}");
            assert!(!out.contains("r=0") && !out.contains("\"r\": 0"), "{fixture}: {out}");
            assert!(out.contains("[UNRESOLVED]") || out.contains("\"unresolved\": true"),
                "{fixture}: {out}");
        }
        // A missing action result must not be replayed by the generated UVM.
        let uvm = satya::backend::get("uvm").unwrap()
            .emit(&model, &s, &satya::backend::BackendOptions::default()).unwrap();
        assert!(!uvm.contains(".start(m_sequencer)"), "{fixture}: {uvm}");
    }
}

#[test]
fn portable_function_bodies_and_empty_tasks_remain_executable() {
    let src = r#"
        package fp {
          function int twice(int x);
          function int twice(int x) { return x * 2; }
          task no_op() {}
        }
        package other { function int twice(int x) { return 999; } }
        component c {
          import solve function fp::twice;
          action a { int r; exec post_solve { fp::no_op(); r = twice(21); } };
        };
    "#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert_eq!(s.concrete_steps(), 1);
    assert!(s.steps[0].fields.contains(&("r".into(), 42)));
    assert!(s.warnings.is_empty(), "{:?}", s.warnings);
}
