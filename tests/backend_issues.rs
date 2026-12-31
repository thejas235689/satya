use satya::{compile_pss, backend::{get, BackendOptions}, engine::run_scenario};
use satya::ir::FieldKind;

#[test]
fn multi_level_action_inheritance_and_named_directions_are_deterministic() {
    let source = include_str!("backend_issues/dma.pss");
    for _ in 0..32 {
        let model = compile_pss(source).unwrap();
        let fields = &model.actions["mem_write_a"].fields;
        let got = fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>();
        assert_eq!(got, ["chan", "cfg", "is_secure", "burst", "rw_cfg", "read_buf", "out_stream"]);
        assert_eq!(model.actions["mem_write_a"].constraints.len(), 2);
        assert_eq!(fields[4].kind, FieldKind::InOut);
        assert_eq!(fields[5].kind, FieldKind::Input);
        assert_eq!(fields[6].kind, FieldKind::Output);
        let scenario = run_scenario(&model, "transfer_test_a", 7);
        let sv = get("uvm").unwrap().emit(&model, &scenario, &BackendOptions::default()).unwrap();
        assert!(sv.find("package common_pkg;").unwrap() < sv.find("package dma_pkg;").unwrap());
        assert!(sv.contains("common_pkg::common_s nested;"));
        assert_eq!(sv.matches("rand int is_secure;").count(), 1);
        assert!(sv.contains("rand dma_pkg::dma_config_s rw_cfg;"));
        assert!(sv.contains("rand dma_pkg::mem_buf_b read_buf;"));
        assert!(sv.contains("rand dma_pkg::packet_stream_s out_stream;"));
        assert!(!sv.contains("  inout "));
    }
}

#[test]
fn explicit_inout_state_is_not_a_fabricated_bidirectional_transfer() {
    let bad = "state st { rand int v; }; component C { action a { inout st s; }; };";
    let err = compile_pss(bad).err().expect("unsupported inout state must be rejected");
    assert!(err.to_string().contains("unsupported inout state"), "{err}");
}

#[test]
fn unknown_c_action_template_is_rejected_instead_of_emitting_invalid_c() {
    let model = compile_pss(r#"component c { action a { string msg = "ok"; exec body C = """ puts({{missing}}); """; }; };"#).unwrap();
    let scenario = run_scenario(&model, "a", 1);
    let result = get("c").unwrap().emit(&model, &scenario, &BackendOptions::default());
    assert!(result.unwrap_err().to_string().contains("unsupported C action-template expression"));
}

#[test]
fn c_interpolation_in_quoted_code_or_identifier_is_not_silently_mistranslated() {
    for body in [r#"puts("{{msg}}");"#, "func_{{msg}}();"] {
        let src = format!(r#"component c {{ action a {{ string msg = "ok"; exec body C = """ {} """; }}; }};"#, body);
        let model = compile_pss(&src).unwrap();
        let scenario = run_scenario(&model, "a", 1);
        let error = get("c").unwrap().emit(&model, &scenario, &BackendOptions::default()).unwrap_err();
        assert!(error.to_string().contains("standalone scalar expression"));
    }
}
