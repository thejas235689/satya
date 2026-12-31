//! Boundary relations use mathematical adjacency, not overflowing i64 arithmetic.
use satya::{compile_pss, engine::{run_scenario, Step}};
use std::process::Command;

fn model(body: &str) -> satya::ir::Model {
    compile_pss(&format!("component pss_top {{ action test {{ {body} }} }}")).unwrap()
}

fn field(step: &Step, name: &str) -> i64 {
    step.fields.iter().find(|(key, _)| key == name).unwrap().1
}

fn satisfied(step: &Step, seed: u64) {
    assert!(step.total > 0);
    assert_eq!(step.satisfied, step.total, "seed {seed}, {:?}", step.unsatisfied);
    assert!(step.unsatisfied.is_empty(), "seed {seed}, {:?}", step.unsatisfied);
    assert!(step.unevaluated.is_empty(), "seed {seed}, {:?}", step.unevaluated);
}

#[test]
fn signed_strict_constant_and_variable_endpoints() {
    let cases = [
        ("rand longint x; constraint x > 9223372036854775806;", i64::MAX),
        ("rand int[64] x; constraint x < -9223372036854775807;", i64::MIN),
        ("rand int[64] x; rand int[64] y; constraint y == 9223372036854775806; constraint x > y;", i64::MAX),
        ("rand int[64] x; rand int[64] y; constraint y == -9223372036854775807; constraint x < y;", i64::MIN),
    ];
    for (body, expected) in cases {
        let m = model(body);
        for seed in 1..=32 {
            let scenario = run_scenario(&m, "test", seed);
            let step = &scenario.steps[0];
            satisfied(step, seed);
            assert_eq!(field(step, "x"), expected, "seed {seed}, {body}");
        }
    }
}

#[test]
fn direct_signed_impossible_edges_are_diagnostic_not_panic() {
    let bodies = [
        "rand longint x; constraint x > 9223372036854775807;",
        "rand longint x; constraint x < (-9223372036854775807 - 1);",
        "rand int[64] x; constraint x > 9223372036854775807;",
        "rand int[64] x; constraint x < (-9223372036854775807 - 1);",
        "rand longint x; rand longint y; constraint y == 9223372036854775807; constraint x > y;",
        "rand int[64] x; rand int[64] y; constraint y == (-9223372036854775807 - 1); constraint x < y;",
        "rand int[64] x; rand int[64] y; constraint x == y; constraint y > 9223372036854775807;",
    ];
    for body in bodies {
        let m = model(body);
        for seed in 1..=16 {
            let s = run_scenario(&m, "test", seed);
            let step = &s.steps[0];
            assert!(step.satisfied < step.total, "{body}, seed {seed}, {:?}", step.fields);
            assert!(!step.unsatisfied.is_empty(), "{body}, seed {seed}");
        }
    }
}

#[test]
fn active_implication_repairs_exact_limits_and_rejects_impossible_targets() {
    let cases = [
        ("x > 9223372036854775806", i64::MAX),
        ("x < -9223372036854775807", i64::MIN),
    ];
    for (expr, expected) in cases {
        let m = model(&format!("rand bit[1] en; rand int[64] x; constraint en == 1; constraint en == 1 -> ({expr});"));
        for seed in 1..=32 {
            let s = run_scenario(&m, "test", seed);
            let step = &s.steps[0];
            satisfied(step, seed);
            assert_eq!(field(step, "x"), expected);
        }
    }
    for expr in ["x > 9223372036854775807", "x < (-9223372036854775807 - 1)"] {
        let m = model(&format!("rand bit[1] en; rand int[64] x; constraint en == 1; constraint en == 1 -> ({expr});"));
        for seed in 1..=16 {
            let s = run_scenario(&m, "test", seed);
            let step = &s.steps[0];
            assert_eq!(field(step, "en"), 1);
            assert!(step.satisfied < step.total);
            assert!(!step.unsatisfied.is_empty());
        }
    }
    let m = model("rand bit[1] en; rand int[64] x; constraint en == 0; constraint en == 1 -> x > 9223372036854775807;");
    let s = run_scenario(&m, "test", 1);
    satisfied(&s.steps[0], 1);
}

#[test]
fn unsigned_sign_bit_is_ordinary_adjacency_not_overflow() {
    let m = model("rand bit[64] x; constraint x > 0x7fffffffffffffff;");
    let mut values = std::collections::BTreeSet::new();
    for seed in 1..=128 {
        let s = run_scenario(&m, "test", seed);
        let step = &s.steps[0];
        satisfied(step, seed);
        let actual = field(step, "x") as u64;
        // Independent u64 comparison, not the implementation's i64 helper.
        assert!(actual >= (1u64 << 63));
        values.insert(actual);
    }
    assert!(values.len() > 1);
    let cases = [
        ("rand bit[64] x; constraint x > 0x7ffffffffffffffe; constraint x < 0x8000000000000000;", (1u64 << 63)-1),
        ("rand bit[64] x; constraint x > 0x7fffffffffffffff; constraint x < 0x8000000000000001;", 1u64 << 63),
        ("rand bit[64] x; constraint x > 0xfffffffffffffffe;", u64::MAX),
        ("rand bit[64] x; constraint x < 1;", 0),
        ("rand bit[64] x; rand bit[64] y; constraint y == 0x7fffffffffffffff; constraint x > y; constraint x < 0x8000000000000001;", 1u64 << 63),
        ("rand bit[64] x; rand bit[64] y; constraint x == y; constraint y > 0x7fffffffffffffff; constraint y < 0x8000000000000001;", 1u64 << 63),
    ];
    for (body, expected) in cases {
        let m = model(body);
        for seed in 1..=32 {
            let s = run_scenario(&m, "test", seed);
            let step = &s.steps[0];
            satisfied(step, seed);
            assert_eq!(field(step, "x") as u64, expected, "{body} seed {seed}");
        }
    }
}

#[test]
fn unsigned_true_endpoints_are_not_wrapped_to_false_constraints() {
    for body in [
        "rand bit[64] x; constraint x < 0;",
        "rand bit[64] x; constraint x > 0xffffffffffffffff;",
        "rand bit[64] x; rand bit[64] y; constraint y == 0xffffffffffffffff; constraint x > y;",
        "rand bit[64] x; rand bit[64] y; constraint y == 0; constraint x < y;",
    ] {
        let m = model(body);
        for seed in 1..=16 {
            let s = run_scenario(&m, "test", seed);
            let step = &s.steps[0];
            assert!(step.satisfied < step.total, "seed {seed}: {body}, {:?}", step.fields);
            assert!(!step.unsatisfied.is_empty());
        }
    }
}

#[test]
fn campaign_rejects_impossible_extreme_and_keeps_valid_case() {
    let dir = std::env::temp_dir().join(format!("satya-strict-edges-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }
    let _cleanup = Cleanup(dir.clone());
    let file = dir.join("boundary.pss");
    std::fs::write(&file, "component pss_top { action test { rand longint x; constraint x > 9223372036854775807; } }").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_satya"))
        .args(["campaign", file.to_str().unwrap(), "-o", dir.join("failed").to_str().unwrap()])
        .output().unwrap();
    assert!(!result.status.success());
    assert_ne!(result.status.code(), Some(101));
    assert!(!dir.join("failed/campaign.c").exists());
    let output = String::from_utf8_lossy(&result.stderr);
    assert!(!output.contains("panicked"), "{output}");
    std::fs::write(&file, "component pss_top { action test { rand longint x; constraint x > 9223372036854775806; } }").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_satya"))
        .args(["campaign", file.to_str().unwrap(), "-o", dir.join("passed").to_str().unwrap()])
        .output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let manifest = std::fs::read_to_string(dir.join("passed/manifest.json")).unwrap();
    assert!(manifest.contains("9223372036854775807"), "{manifest}");
    assert!(manifest.contains("\"planned\":1"), "{manifest}");
}

#[test]
fn strict_aggregate_target_cannot_overflow_at_signed_extremes() {
    for relation in ["> 9223372036854775807", "< (-9223372036854775807 - 1)"] {
        let m = model(&format!("rand bit[8] v[4]; constraint v.sum() {relation};"));
        for seed in 1..=16 {
            let s = run_scenario(&m, "test", seed);
            let step = &s.steps[0];
            let sum: i64 = (0..4).map(|i| field(step, &format!("v[{i}]"))).sum();
            assert!((0..=1020).contains(&sum));
            assert!(step.satisfied < step.total, "{relation}, seed {seed}");
        }
    }
}
