use satya::smt::{solve, Outcome, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fs, process::Command};

fn z3() -> Option<PathBuf> {
    let path = PathBuf::from("z3");
    if Command::new(&path)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        Some(path)
    } else if std::env::var_os("SATYA_REQUIRE_Z3").is_some() {
        panic!("required real Z3 unavailable")
    } else {
        eprintln!("optional real Z3 unavailable; exact backend test skipped");
        None
    }
}
fn program(body: &str) -> String {
    format!("component pss_top {{ action test {{ {body} }} }}")
}

struct Temp(PathBuf);
static NEXT: AtomicU64 = AtomicU64::new(0);
impl Temp {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "satya-smt-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn file(&self, n: &str, s: &str) -> PathBuf {
        let p = self.0.join(n);
        fs::write(&p, s).unwrap();
        p
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn real_sat_checks_arithmetic_bool_and_domains() {
    let Some(z3) = z3() else {
        return;
    };
    let s = include_str!("../examples/smt/bounded_packet.pss");
    let Outcome::Sat(v) = solve(s, Some("packet"), &z3, 5000).unwrap() else {
        panic!("expected SAT")
    };
    let Value::Int(beats) = v["beats"] else {
        panic!()
    };
    let Value::Int(offset) = v["offset"] else {
        panic!()
    };
    let Value::Int(size) = v["size"] else {
        panic!()
    };
    let Value::Bool(burst) = v["burst"] else {
        panic!()
    };
    assert!((1..=8).contains(&beats));
    assert!((-8..=8).contains(&offset));
    assert!((0..=64).contains(&size));
    assert_eq!(size, beats * beats);
    assert_eq!(offset, beats - 5);
    assert_eq!(burst, size >= 25);
    assert!(burst || offset < 0);
}
#[test]
fn real_unsat_integer_parity_and_bool_contradiction() {
    let Some(z3) = z3() else {
        return;
    };
    assert_eq!(
        solve(
            include_str!("../examples/smt/contradiction.pss"),
            Some("impossible"),
            &z3,
            5000
        )
        .unwrap(),
        Outcome::Unsat
    );
    assert_eq!(
        solve(
            &program("rand bool x; constraint x; constraint !x;"),
            None,
            &z3,
            5000
        )
        .unwrap(),
        Outcome::Unsat
    );
}
#[test]
fn real_solver_matches_independent_exhaustive_oracle() {
    let Some(z3) = z3() else {
        return;
    };
    // Include both SAT and UNSAT, negative values and a nonlinear expression.
    let mut counts = [0, 0];
    for wanted in -7..=7 {
        let s=program(&format!("rand int in [-3..3] x; rand int in [-3..3] y; rand bool b; constraint x*y == {wanted}; constraint b == (x < y); constraint b;"));
        let expected = (-3..=3).any(|x| (-3..=3).any(|y| x * y == wanted && x < y));
        match solve(&s, None, &z3, 5000).unwrap() {
            Outcome::Sat(v) => {
                assert!(expected);
                let (Value::Int(x), Value::Int(y), Value::Bool(b)) = (v["x"], v["y"], v["b"])
                else {
                    panic!()
                };
                assert!((-3..=3).contains(&x) && (-3..=3).contains(&y));
                assert!(x < y && x * y == wanted && b);
                counts[0] += 1;
            }
            Outcome::Unsat => {
                assert!(!expected);
                counts[1] += 1
            }
            Outcome::Unknown => panic!("unexpected UNKNOWN"),
        }
    }
    assert!(counts[0] > 0 && counts[1] > 0);
}
#[test]
fn real_signed_boundaries_and_unconstrained_bool() {
    let Some(z3) = z3() else {
        return;
    };
    let s = program(
        "rand int in [-2147483648..2147483647] x; rand bool b; constraint x == -2147483648;",
    );
    let Outcome::Sat(v) = solve(&s, None, &z3, 5000).unwrap() else {
        panic!()
    };
    assert_eq!(v["x"], Value::Int(i64::from(i32::MIN)));
    assert!(matches!(v["b"], Value::Bool(_)));
}
#[test]
fn rejects_unsupported_before_solver_launch() {
    let absent = Path::new("/no/such/satya-test-z3");
    for s in [
        "rand int x;",
        "rand bit[8] x;",
        "rand bool x[4];",
        "rand int in [0..9] x=2;",
        "rand bool x; constraint soft x;",
        "rand bool x; dynamic constraint x;",
        "rand bool x; constraint default x;",
        "rand bool x; exec body { x = 1; }",
        "rand bool x; activity { do x; }",
        "rand bool x; plain unsupported;",
        "rand int in [0..9] x; constraint x / 2 == 1;",
        "rand int in [0..9] x; constraint x == 0x10;",
        "rand int in [0..9] x; constraint x == 01;",
        "rand int in [0..9] x; constraint x == 1.2;",
        "rand int in [0..9] x; constraint unknown == 1;",
        "rand int in [0..9] x; constraint x;",
        "rand bool x; constraint x == 1;",
        "rand int in [-2147483648..2147483647] x; constraint x + 1 == 3;",
        "rand int in [0..2147483647] x; constraint x*x == 3;",
        "rand int in [4..1] x;",
        "rand bool x; rand bool x;",
        "rand bool x; constraint x; action Other {}",
        "rand bool x; constraint { } garbage();",
        "rand bool x; constraint x && ((declare-const));",
    ] {
        let e = solve(&program(s), None, absent, 100).unwrap_err().message;
        assert!(e.starts_with("SMT unsupported:"), "{s}: {e}");
    }
    assert!(solve(
        "component pss_top { rand bool g; action test {rand bool x;} }",
        None,
        absent,
        100
    )
    .unwrap_err()
    .message
    .starts_with("SMT unsupported:"));
    assert!(solve(&program("rand bool x;"), Some("other"), absent, 100)
        .unwrap_err()
        .message
        .starts_with("SMT unsupported:"));
}
#[test]
fn missing_solver_is_backend_error_not_unsat() {
    assert!(solve(
        &program("rand bool x;"),
        None,
        Path::new("/no/such/satya-test-z3"),
        100
    )
    .unwrap_err()
    .message
    .starts_with("SMT backend error:"));
}
#[cfg(unix)]
fn fake(t: &Temp, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = t.file("fake-z3", &format!("#!/bin/sh\n{body}\n"));
    fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
    p
}
#[test]
#[cfg(unix)]
fn independently_rejects_corrupt_witnesses() {
    let t = Temp::new();
    let s = program("rand int in [0..10] x; rand bool b; constraint x == 3; constraint b;");
    // Symbols are b -> v0, x -> v1, based on sorted field names.
    for model in [
        "((v0 true) (v1 4))", // wrong but in-range
        "((v0 false) (v1 3))",
        "((v0 true) (v1 11))",       // out-of-range
        "((v0 1) (v1 3))",           // wrong sort
        "((v0 true) (v0 true))",     // duplicate + omitted x
        "((v0 true))",               // missing
        "((v0 true) (v2 3))",        // unknown
        "((v0 true) (v1 3) (v2 9))", // extra
        "((v0 true) (v1 3)) garbage",
    ] {
        let p=fake(&t,&format!("s=$(cat); case \"$s\" in *get-value*) printf 'sat\\n{model}\\n';; *) printf 'sat\\n';; esac"));
        let err = solve(&s, None, &p, 500).unwrap_err();
        assert!(
            err.message.starts_with("SMT backend error:"),
            "{model}: {err}"
        );
    }
    let p=fake(&t,"s=$(cat); case \"$s\" in *get-value*) printf 'sat\\n((v0 true) (v1 3))\\n';; *) printf 'sat\\n';; esac");
    assert!(matches!(solve(&s, None, &p, 500).unwrap(), Outcome::Sat(_)));
}
#[test]
#[cfg(unix)]
fn unknown_exit_errors_timeout_and_output_limit_are_distinct() {
    let t = Temp::new();
    let s = program("rand bool x;");
    let p = fake(&t, "printf 'unknown\\n'");
    assert_eq!(solve(&s, None, &p, 20).unwrap(), Outcome::Unknown);
    for b in [
        "printf 'unsat\\n'; exit 7",
        "printf 'unsat\\n'; echo diagnostic >&2",
        "printf 'unsat\\n junk\\n'",
        "printf 'garbage\\n'",
        "exec sleep 5",
        "head -c 1048577 /dev/zero",
    ] {
        let p = fake(&t, b);
        assert!(solve(&s, None, &p, 20)
            .unwrap_err()
            .message
            .starts_with("SMT backend error:"));
    }
}
#[test]
fn cli_real_exit_codes_and_examples() {
    let Some(z3) = z3() else {
        return;
    };
    let bin = env!("CARGO_BIN_EXE_satya");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let r = Command::new(bin)
        .args(["solve-smt", "--action", "packet"])
        .arg(root.join("examples/smt/bounded_packet.pss"))
        .arg("--z3")
        .arg(&z3)
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&r.stdout).starts_with("SAT\n"));
    let r = Command::new(bin)
        .arg("solve-smt")
        .arg(root.join("examples/smt/contradiction.pss"))
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(2));
    assert_eq!(r.stdout, b"UNSAT\n");
}
#[test]
#[cfg(unix)]
fn cli_unknown_and_backend_error_exit_codes() {
    let t = Temp::new();
    let model = t.file("simple.pss", &program("rand bool x;"));
    let bin = env!("CARGO_BIN_EXE_satya");
    let p = fake(&t, "printf 'unknown\\n'");
    let r = Command::new(bin)
        .arg("solve-smt")
        .arg(&model)
        .arg("--z3")
        .arg(&p)
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(3));
    assert_eq!(r.stdout, b"UNKNOWN\n");
    let r = Command::new(bin)
        .arg("solve-smt")
        .arg(&model)
        .args(["--z3", "/no/such/satya-test-z3"])
        .output()
        .unwrap();
    assert_eq!(r.status.code(), Some(1));
    assert!(r.stdout.is_empty());
}
