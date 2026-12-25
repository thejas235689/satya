use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "satya-native-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, contents).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cli(verb: &str, models: &[&Path], action: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_satya"))
        .arg(verb)
        .args(models)
        .args(["--action", action, "--seed", "7"])
        .output()
        .unwrap()
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

#[test]
fn native_body_performs_typed_local_arithmetic_and_is_opt_in() {
    let tmp = Fixture::new();
    let model = tmp.write(
        "model.pss",
        r#"
import std_pkg::*;
component pss_top {
  action test {
    int result;
    exec body {
      int sum = 0;
      repeat (3) { sum = sum + 2; }
      bool good = sum == 6;
      if (good) { result = sum; } else { fatal("bad sum: %d", sum); }
      bit[8] marker = 0xab;
      string tag = "local";
      message(NONE, "@@PSS-TRACE result=%d valid=%n tag=%s hex=%x unsigned=%u progress=100%%",
          result, good, tag, marker, marker);
    }
  };
}
"#,
    );
    let solved = cli("solve", &[&model], "test");
    assert!(solved.status.success(), "{}", stderr(&solved));
    assert!(stdout(&solved).contains("result=0"));
    assert!(!stdout(&solved).contains("@@PSS-TRACE"));
    let run = cli("run", &[&model], "test");
    assert!(run.status.success(), "{}", stderr(&run));
    let expected = "@@PSS-TRACE result=6 valid=true tag=local hex=ab unsigned=171 progress=100%";
    assert_eq!(
        stdout(&run).matches(expected).count(),
        1,
        "{}",
        stdout(&run)
    );
}

#[test]
fn native_body_traverses_multiple_source_files_in_schedule_order() {
    let tmp = Fixture::new();
    let defs = tmp.write(
        "defs.pss",
        r#"
component leaf_c {
  action one { string marker; exec body { marker = "one"; message("@@PSS-TRACE %s", marker); } };
  action two { string marker; exec body {
    if (marker != "") { fatal("unexpected preceding action state"); }
    message("@@PSS-TRACE two");
  } };

}
"#,
    );
    let model = tmp.write(
        "model.pss",
        r#"
component pss_top {
  leaf_c leaf;
  action test { activity { do leaf_c::one; do leaf_c::two; } };
}
"#,
    );
    let run = cli("run", &[&defs, &model], "pss_top::test");
    assert!(run.status.success(), "{}", stderr(&run));
    let output = stdout(&run);
    let markers: Vec<_> = output
        .lines()
        .filter_map(|line| line.split_once("@@PSS-TRACE "))
        .map(|(_, value)| value)
        .collect();
    assert_eq!(markers, ["one", "two"]);
}

#[test]
fn target_language_code_is_not_executed() {
    let tmp = Fixture::new();
    let model = tmp.write(
        "model.pss",
        r#"
component pss_top {
  action test { exec body C = """puts("unexpected");"""; };
}
"#,
    );
    let run = cli("run", &[&model], "test");
    assert!(!run.status.success());
    assert!(stderr(&run).contains("runtime unsupported: target-language exec body"));
    assert!(!stdout(&run).contains("unexpected"));
}

#[test]
fn unsupported_calls_and_skipped_statements_are_not_silent() {
    let tmp = Fixture::new();
    for (stmt, marker) in [
        (
            "external_call();",
            "runtime unsupported: native call external_call",
        ),
        (
            "repeat (1) @;",
            "runtime unsupported: skipped procedural syntax",
        ),
        (
            "int a = 1, b = 2;",
            "runtime unsupported: native local declaration",
        ),
    ] {
        let model = tmp.write(
            "bad.pss",
            &format!(
                r#"
component pss_top {{
  action test {{ exec body {{ {} message("unexpected"); }} }};
}}
"#,
                stmt
            ),
        );
        let run = cli("run", &[&model], "test");
        assert!(!run.status.success());
        assert!(stderr(&run).contains(marker), "{stmt}: {}", stderr(&run));
        assert!(!stdout(&run).contains("unexpected"));
    }
}

#[test]
fn native_failure_reports_model_fatal_and_stops() {
    let tmp = Fixture::new();
    let model = tmp.write(
        "model.pss",
        r#"
component pss_top {
  action test { exec body {
    message("@@PSS-TRACE started");
    fatal("bad case %d", 7);
    message("@@PSS-TRACE unexpected");
  } };
}
"#,
    );
    let run = cli("run", &[&model], "test");
    assert!(!run.status.success());
    assert!(stderr(&run).contains("runtime error: model fatal: bad case 7"));
    assert_eq!(stdout(&run).matches("@@PSS-TRACE started").count(), 1);
    assert!(!stdout(&run).contains("unexpected"));
}

#[test]
fn unsatisfied_solve_does_not_realize_body() {
    let tmp = Fixture::new();
    let model = tmp.write(
        "model.pss",
        r#"
component pss_top {
  action test {
    rand int x;
    constraint x == 1;
    constraint x == 2;
    exec body { message("unexpected"); }
  };
}
"#,
    );
    let run = cli("run", &[&model], "test");
    assert!(!run.status.success());
    assert!(
        stderr(&run).contains("runtime solve_fail: "),
        "{}",
        stderr(&run)
    );
    assert!(!stdout(&run).contains("unexpected"));
}
