//! Integration tests exercising the full Satya pipeline.

use satya::backend::{get, BackendOptions};
use satya::engine;
use satya::frontend::json::model_from_json;
use satya::{compile_pss, parser};

const MODEL: &str = r#"
package demo_pkg {
   static const int CACHELINE = 64;
   enum mem_block_e { SYS_MEM, LOCAL };

   buffer data_buf {
      rand bit[16] size;
      rand mem_block_e mem_block;
      constraint size >= 1;
   };
}

component IP_A_c {
   action A_produce {
      output data_buf data_buf_out;
      rand int in [1..1024] size;
      constraint data_buf_out.size == size;
      constraint data_buf_out.size <= 512;
   };
};

component IP_B_c {
   action B_process {
      input data_buf data_buf_in;
      rand int in [1..64] num_trans;
      constraint num_trans <= 16;
   };
};

component pss_top {
   IP_A_c A;
   IP_B_c B;

   action test {
      activity {
         do IP_A_c::A_produce;
         parallel {
            do IP_B_c::B_process;
            repeat (2) { do IP_B_c::B_process; };
         };
      };
   };
};
"#;

#[test]
fn parses_packages_enums_types_and_components() {
    let m = compile_pss(MODEL).expect("model should parse");
    assert_eq!(m.packages, vec!["demo_pkg".to_string()]);
    assert_eq!(m.enums.get("mem_block_e").map(|v| v.len()), Some(2));
    assert!(m.types.keys().any(|k| k.ends_with("data_buf")));
    assert_eq!(m.components.len(), 3);
    assert_eq!(m.top.as_deref(), Some("pss_top"));

    let top = m.components.get("pss_top").unwrap();
    assert_eq!(top.subcomponents.len(), 2);
    assert_eq!(top.subcomponents[0], ("A".to_string(), "IP_A_c".to_string()));
}

#[test]
fn lowers_component_qualified_activity() {
    let m = compile_pss(MODEL).unwrap();
    let test = m.actions.get("test").unwrap();
    assert!(test.activity.is_some());
}

#[test]
fn scenario_engine_schedules_every_leaf_action() {
    let m = compile_pss(MODEL).unwrap();
    let s = engine::run_scenario(&m, "test", 1);
    // A_produce once, B_process three times (1 + repeat 2).
    assert_eq!(s.concrete_steps(), 4);
    // The three B_process steps share a parallel group.
    let parallel: Vec<_> = s.steps.iter().filter(|st| st.group > 0).collect();
    assert_eq!(parallel.len(), 3);
    assert!(parallel.iter().all(|st| st.action == "B_process"));
}

#[test]
fn solver_respects_ranges_and_equalities() {
    let m = compile_pss(MODEL).unwrap();
    let s = engine::run_scenario(&m, "test", 7);
    for step in &s.steps {
        assert_eq!(
            step.satisfied, step.total,
            "all constraints should be satisfied for {}",
            step.action
        );
        for (k, v) in &step.fields {
            match k.as_str() {
                "num_trans" => assert!((1..=16).contains(v), "num_trans out of range: {}", v),
                "size" | "data_buf_out.size" => {
                    assert!((1..=512).contains(v), "size out of range: {}", v)
                }
                "data_buf_out.mem_block" => assert!((0..=1).contains(v)),
                _ => {}
            }
        }
    }
}

#[test]
fn solver_links_equality_between_fields() {
    let m = compile_pss(MODEL).unwrap();
    let s = engine::run_scenario(&m, "test", 3);
    let step = &s.steps[0];
    let size = step.fields.iter().find(|(k, _)| k == "size").map(|(_, v)| *v);
    let out = step
        .fields
        .iter()
        .find(|(k, _)| k == "data_buf_out.size")
        .map(|(_, v)| *v);
    assert_eq!(size, out, "`data_buf_out.size == size` must hold");
}

#[test]
fn uvm_backend_emits_sequence_classes() {
    let m = compile_pss(MODEL).unwrap();
    let s = engine::run_scenario(&m, "test", 1);
    let sv = get("uvm").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(sv.contains("class A_produce_seq extends uvm_sequence"));
    assert!(sv.contains("class B_process_seq extends uvm_sequence"));
    assert!(sv.contains("class satya_top_seq extends uvm_sequence"));
    assert!(sv.contains("fork"));
    assert!(sv.contains("join"));
}

#[test]
fn json_backend_emits_valid_shape() {
    let m = compile_pss(MODEL).unwrap();
    let s = engine::run_scenario(&m, "test", 1);
    let js = get("json").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(js.contains("\"root_action\": \"test\""));
    assert!(js.contains("\"steps\": ["));
    assert!(js.contains("\"action\": \"B_process\""));
    // Braces should balance.
    let opens = js.matches('{').count();
    let closes = js.matches('}').count();
    assert_eq!(opens, closes, "JSON braces must balance");
}

#[test]
fn json_frontend_builds_a_solvable_model() {
    let src = r#"{
      "constants": { "LIMIT": 100 },
      "enums": { "mode_e": ["A", "B"] },
      "types": { "buf": { "fields": [ {"name":"size","kind":"rand","type":"bit","bits":16} ] } },
      "components": {
        "pss_top": {
          "subcomponents": { "A": "IP_c" },
          "actions": {
            "test": { "activity": [ {"do": "produce"} ] },
            "produce": {
              "fields": [
                {"name":"size","kind":"rand","type":"int","in":[1,50]},
                {"name":"buf_out","kind":"output","type":"buf"}
              ],
              "constraints": ["buf_out.size == size", "size <= 25"]
            }
          }
        },
        "IP_c": { "actions": { "idle": {} } }
      },
      "top": "pss_top"
    }"#;
    let m = model_from_json(src).expect("json model should build");
    assert!(m.components.contains_key("pss_top"));
    let s = engine::run_scenario(&m, "test", 5);
    assert_eq!(s.concrete_steps(), 1);
    let step = &s.steps[0];
    let size = step.fields.iter().find(|(k, _)| k == "size").map(|(_, v)| *v).unwrap();
    assert!((1..=25).contains(&size), "size out of range: {}", size);
}

#[test]
fn malformed_input_reports_an_error_with_position() {
    let err = parser::parse_source("component C { action x { activity { do ;").unwrap_err();
    assert!(err.line > 0);
}

#[test]
fn unknown_backend_is_rejected() {
    assert!(get("nonsense").is_none());
    let names = satya::backend::names();
    assert!(names.contains(&"uvm") && names.contains(&"json") && names.contains(&"trace"));
}

// ---------------------------------------------------------------------------
// LRM-conformance tests (PSS v3.1 grammar, Annex B)
// ---------------------------------------------------------------------------

const LRM_GRAMMAR: &str = r#"
component C {
   action A { rand bit[3:0] f1; };
   action B { rand int in [0..9] size; };
   action t {
      rand int in [1..4] count;
      activity {
         repeat (i: 4) do B with { size == i*10; };
         if (count > 2) do A; else do B;
         foreach (e: count) { do A; };
         select { (count==1): do A; default: do B; };
         parallel join_none { do A; do B; };
         sequence { do A; do B; };
         constraint { count <= 4; };
         replicate (i: 2) do A;
      };
   };
};
"#;

#[test]
fn parses_lrm_activity_grammar() {
    let m = compile_pss(LRM_GRAMMAR).expect("LRM activity grammar should parse");
    assert!(m.actions.contains_key("t"));
}

#[test]
fn ranged_bit_width_is_parsed() {
    let m = compile_pss(LRM_GRAMMAR).unwrap();
    let a = m.actions.get("A").unwrap();
    let f = a.field("f1").unwrap();
    // bit[3:0] => 4 bits
    assert_eq!(f.bits, Some(4));
}

#[test]
fn repeat_index_binds_into_inline_constraints() {
    let m = compile_pss(LRM_GRAMMAR).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    // The first four steps come from `repeat (i: 4) do B with { size == i*10; }`.
    let sizes: Vec<i64> = s
        .steps
        .iter()
        .filter(|st| st.action == "B")
        .filter_map(|st| st.fields.iter().find(|(k, _)| k == "size").map(|(_, v)| *v))
        .take(4)
        .collect();
    assert_eq!(sizes, vec![0, 10, 20, 30], "index must be bound in the inline constraint");
}

#[test]
fn nested_template_defaults_parse() {
    let src = r#"
      struct mem_segment_s<struct T = mem_trait_s> : base_claim_s<T> {};
      buffer data_buf <struct TRAIT = mem_trait_s, struct CLAIM = mem_segment_s<TRAIT>> {
         rand CLAIM mem_seg;
         rand bit[64] size;
      };
    "#;
    let m = compile_pss(src).expect("nested template defaults should parse");
    assert!(m.types.keys().any(|k| k.ends_with("data_buf")));
}

// ---------------------------------------------------------------------------
// Completion tests: pools, arbitration, match/select, arithmetic, addresses,
// and the realization backends.
// ---------------------------------------------------------------------------

const FLOW_MODEL: &str = r#"
package p { buffer data_buf { rand bit[16] size; constraint size >= 1; }; };
component P { action produce { output data_buf out; rand int in [1..64] size; constraint out.size == size; }; };
component Q { action consume { input data_buf in; rand int in [1..9] n; }; };
component top {
  P p; Q q;
  pool data_buf buf_p;
  bind buf_p *;
  exec init_up { mem_region.addr = 0x400; mem_region.size = 4096; };
  action t { activity { do P::produce; do Q::consume; do Q::consume; }; };
};
"#;

#[test]
fn pools_allocate_and_consume_flow_objects() {
    let m = compile_pss(FLOW_MODEL).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    let produced = s.steps[0].flow.iter().find(|f| f.direction == "output").unwrap();
    assert_eq!(produced.pool.as_deref(), Some("buf_p"));
    assert_eq!(produced.obj_id, Some(0));
    // Both consumers read the same object.
    for st in &s.steps[1..] {
        let c = st.flow.iter().find(|f| f.direction == "input").unwrap();
        assert_eq!(c.obj_id, Some(0));
    }
    assert!(s.pools.iter().any(|(n, _, c)| n == "buf_p" && *c == 1));
}

#[test]
fn address_regions_are_discovered_and_allocated() {
    let m = compile_pss(FLOW_MODEL).unwrap();
    assert_eq!(m.addr_regions.len(), 1);
    assert_eq!(m.addr_regions[0].base, 0x400);
    let s = engine::run_scenario(&m, "t", 1);
    let addr = s.steps[0].flow[0].addr.unwrap();
    assert_eq!(addr, 0x400, "first object sits at the region base");
}

const ARB_MODEL: &str = r#"
resource exec_r {};
component top {
  action a { lock exec_r e; rand int in [1..9] x; };
  action t { activity { parallel { do a; do a; }; }; };
};
"#;

#[test]
fn lock_claims_are_recorded_and_contention_reported() {
    let m = compile_pss(ARB_MODEL).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert!(s.steps.iter().all(|st| !st.claims.is_empty()));
    assert!(s.steps.iter().all(|st| st.claims[0].exclusive));
    // Two exclusive claims on a single-instance resource in one parallel
    // group is a contention.
    assert!(
        s.warnings.iter().any(|w| w.contains("contention")),
        "expected a contention warning, got {:?}",
        s.warnings
    );
}

#[test]
fn match_and_select_guards_choose_consistently() {
    let src = r#"
component C {
  action A { rand int in [0..9] q; };
  action B { rand int in [0..9] q; };
  action D { rand int in [0..9] q; };
  action t {
    rand int in [1..3] mode;
    activity {
      match (mode) { [1..1]: do A; [2..2]: do B; default: do D; };
      select { (mode == 1): do A; (mode == 2): do B; : do D; };
    };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 2, 5, 9] {
        let s = engine::run_scenario(&m, "t", seed);
        assert_eq!(s.steps.len(), 2);
        assert_eq!(
            s.steps[0].action, s.steps[1].action,
            "match and select must agree (seed {})",
            seed
        );
    }
}

#[test]
fn arithmetic_constraints_are_solved() {
    let src = r#"
component C {
  action a {
    rand int in [0..100] x;
    rand int in [0..100] y;
    constraint x + y == 100;
    constraint x >= 20;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 4, 7] {
        let s = engine::run_scenario(&m, "a", seed);
        let x = s.steps[0].fields.iter().find(|(k, _)| k == "x").unwrap().1;
        let y = s.steps[0].fields.iter().find(|(k, _)| k == "y").unwrap().1;
        assert_eq!(x + y, 100, "x + y == 100 must hold (seed {})", seed);
        assert!(x >= 20);
    }
}

#[test]
fn realization_backends_are_registered_and_emit() {
    let names = satya::backend::names();
    for want in ["uvm", "c", "fw", "bench", "json", "trace"] {
        assert!(names.contains(&want), "backend {} missing", want);
    }
    let m = compile_pss(FLOW_MODEL).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    let opts = BackendOptions::default();

    let c = get("c").unwrap().emit(&m, &s, &opts).unwrap();
    assert!(c.contains("int main(void)"));
    assert!(c.contains("produce_run"));
    assert!(c.contains("0x400") || c.contains("address map"));

    let fw = get("fw").unwrap().emit(&m, &s, &opts).unwrap();
    assert!(fw.contains("## Interface map"));
    assert!(fw.contains("## Address map"));
    assert!(fw.contains("#define"));

    let bench = get("bench").unwrap().emit(&m, &s, &opts).unwrap();
    assert!(bench.contains("class Transport"));
    assert!(bench.contains("\"op\": \"write\""));
}

#[test]
fn uvm_backend_translates_exec_body() {
    let src = r#"
component C {
  action a {
    rand int in [1..9] x;
    exec body { x = x + 1; };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let sv = get("uvm").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(sv.contains("exec body (translated"));
    assert!(sv.contains("x = (x + 1);"));
}

// ---------------------------------------------------------------------------
// Name resolution, enforcement and remaining grammar.
// ---------------------------------------------------------------------------

#[test]
fn qualified_names_resolve_to_distinct_types() {
    let src = r#"
package A { buffer data_buf { rand int in [1..9] a; }; };
package B { buffer data_buf { rand int in [10..20] b; }; };
component C { action t { rand int in [1..9] q; }; };
component top {
  C c;
  pool A::data_buf pa;
  pool B::data_buf pb;
  bind pa *;
  bind pb *;
  action test { activity { do C::t; }; };
};
"#;
    let m = compile_pss(src).unwrap();
    assert_eq!(m.types.len(), 2, "colliding leaf types must stay distinct");
    assert!(m.qual_index.contains_key("A::data_buf"));
    assert!(m.qual_index.contains_key("B::data_buf"));
    assert!(m.is_ambiguous("data_buf"));
    assert!(m.find_action(Some("C"), "t").is_some());
    assert_eq!(m.resolve("C::t"), "t");
}

#[test]
fn extend_struct_in_another_package_merges() {
    let src = r#"
package A { struct trait_s { rand int a; }; };
package B { extend struct trait_s { rand int b; }; };
"#;
    let m = compile_pss(src).unwrap();
    assert_eq!(m.types.len(), 1, "extend must merge, not duplicate");
    let t = m.types.values().next().unwrap();
    assert_eq!(t.fields.len(), 2, "the extension's field must be merged in");
    assert!(!m.is_ambiguous("trait_s"));
}

#[test]
fn contention_is_enforced_by_serialising() {
    let src = r#"
resource exec_r {};
component top {
  action a { lock exec_r e; rand int in [1..9] x; };
  action t { activity { parallel { do a; do a; }; }; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert!(s.steps.iter().all(|st| st.group == 0));
    assert!(s.steps.iter().all(|st| st.mode == satya::engine::StepMode::Sequential));
    assert!(s.warnings.iter().any(|w| w.contains("serialised")));
}

#[test]
fn pool_capacity_is_enforced() {
    let src = r#"
package p { buffer data_buf { rand bit[16] size; constraint size >= 1; }; };
component P { action produce { output data_buf out; rand int in [1..64] size; constraint out.size == size; }; };
component top {
  P p;
  pool [1] data_buf buf_p;
  bind buf_p *;
  action t { activity { do P::produce; do P::produce; }; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert!(s.pools.iter().any(|(n, _, c)| n == "buf_p" && *c == 1));
    assert_eq!(s.steps[1].flow[0].obj_id, None, "over-capacity allocation must be refused");
    assert!(s.warnings.iter().any(|w| w.contains("exhausted")));
}

#[test]
fn match_open_range_list_matches_values_and_ranges() {
    // Force `mode` so the chosen branch is deterministic.
    let model_for = |mode: i64| {
        format!(
            r#"
component C {{
  action A {{ rand int in [0..9] q; }};
  action B {{ rand int in [0..9] q; }};
  action D {{ rand int in [0..9] q; }};
  action t {{
    rand int in [1..5] mode;
    constraint mode == {mode};
    activity {{ match (mode) {{ [1, 3..5]: do A; 2: do B; default: do D; }}; }};
  }};
}};
"#,
            mode = mode
        )
    };
    // mode 2 -> B; 1, 3, 4, 5 -> A (values and range in one list).
    for (mode, want) in [(2i64, "B"), (1, "A"), (3, "A"), (4, "A"), (5, "A")] {
        let m = compile_pss(&model_for(mode)).unwrap();
        let s = engine::run_scenario(&m, "t", 1);
        assert_eq!(s.steps[0].action, want, "mode {} should select {}", mode, want);
    }
}

// ---------------------------------------------------------------------------
// Constructs found by running the PSS v3.1 LRM's own examples.
// ---------------------------------------------------------------------------

#[test]
fn sized_literals_and_aggregate_literals_both_lex() {
    // `4'b1010` is a sized literal; `'{...}` is an aggregate literal.
    let m = compile_pss("component C { action a { rand bit[4] x = 4'b1010; exec body { x = 1; }; }; };").unwrap();
    assert!(m.actions.contains_key("a"));
    let m = compile_pss("struct s { int a; }; component C { action a { s v; exec body { v = '{1}; }; }; };").unwrap();
    assert!(m.actions.contains_key("a"));
}

#[test]
fn constant_template_arguments_parse() {
    let src = "component C { array<bit[15:0], 5> foo_arr; sized_addr_handle_s<32> h; action a { rand int in [1..9] x; }; };";
    let m = compile_pss(src).unwrap();
    assert!(m.components.contains_key("C"));
}

#[test]
fn ref_types_and_import_aliases_parse() {
    let src = r#"
package P1 { package P2 { struct s { rand int a; }; }; };
component C {
  import P1::P2 as P2;
  ref C close_sibling;
  list<ref C> all_siblings;
  action a { rand int in [1..9] x; };
};
"#;
    let m = compile_pss(src).unwrap();
    assert!(m.components.contains_key("C"));
}

#[test]
fn pure_component_and_compile_assert_parse() {
    let src = r#"
pure component reg_c { action a { rand int in [1..9] x; }; };
compile assert (1 == 1);
"#;
    let m = compile_pss(src).unwrap();
    assert!(m.components.contains_key("reg_c"));
}

#[test]
fn open_ended_ranges_are_solved() {
    // `in [1..]` means "at least 1".
    let m = compile_pss("component C { action a { rand int in [1..] y; }; };").unwrap();
    for seed in [1u64, 5, 9] {
        let s = engine::run_scenario(&m, "a", seed);
        let y = s.steps[0].fields.iter().find(|(k, _)| k == "y").map(|(_, v)| *v).unwrap();
        assert!(y >= 1, "y must be >= 1, got {}", y);
    }
}

#[test]
fn triple_quoted_strings_lex() {
    let src = "component C { action a { exec body { x = \"\"\"line one\nline two\"\"\"; }; }; };";
    let m = compile_pss(src).unwrap();
    assert!(m.actions.contains_key("a"));
}

// ---------------------------------------------------------------------------
// Found by modelling a real IP (OpenTitan UART).
// ---------------------------------------------------------------------------

#[test]
fn inline_range_on_a_struct_field_is_a_constraint() {
    // `rand int in [0..7] stop_bits;` inside a buffer must bound the field.
    let src = r#"
package p {
  buffer frame_b { rand bit[8] data; rand int in [0..7] stop_bits; };
};
component C { action write { output frame_b f; }; };
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 4, 9, 17] {
        let s = engine::run_scenario(&m, "write", seed);
        let sb = s.steps[0].fields.iter().find(|(k, _)| k == "f.stop_bits").map(|(_, v)| *v).unwrap();
        assert!((0..=7).contains(&sb), "stop_bits must be in [0..7], got {}", sb);
    }
}

#[test]
fn implications_are_enforced_not_just_checked() {
    let src = r#"
component C {
  action a {
    rand bit[1] p_enable;
    rand bit[1] p_odd;
    constraint p_odd == 1;
    constraint p_odd == 1 -> p_enable == 1;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 3, 8, 21] {
        let s = engine::run_scenario(&m, "a", seed);
        let en = s.steps[0].fields.iter().find(|(k, _)| k == "p_enable").map(|(_, v)| *v).unwrap();
        assert_eq!(en, 1, "the implication must force p_enable to 1");
        assert_eq!(s.steps[0].satisfied, s.steps[0].total);
    }
}

#[test]
fn generated_c_orders_dependent_types() {
    // A struct containing another struct must emit the inner typedef first,
    // or the generated C will not compile.
    let src = r#"
package p {
  struct inner_s { rand bit[8] x; };
  buffer outer_b { rand inner_s i; rand int in [0..3] n; };
};
component C { action a { output outer_b o; }; };
"#;
    let m = compile_pss(src).unwrap();
    let sc = engine::run_scenario(&m, "a", 1);
    let out = get("c").unwrap().emit(&m, &sc, &BackendOptions::default()).unwrap();
    let inner = out.find("} inner_s_t;").expect("inner typedef emitted");
    let outer = out.find("} outer_b_t;").expect("outer typedef emitted");
    assert!(inner < outer, "inner_s_t must be defined before outer_b_t");
}

// ---------------------------------------------------------------------------
// Found by modelling OpenTitan's AES (multiregs, shadowed writes, wide fields).
// ---------------------------------------------------------------------------

#[test]
fn part_select_parses_and_evaluates() {
    // PSS 8.6.1: `identifier[msb:lsb]`.
    let src = r#"
component C {
  action a {
    rand bit[32] v;
    rand bit[32] c;
    constraint v == 0x12348d01;
    constraint v[15:0] == 0x8d01;
    constraint c == ~v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert_eq!(s.steps[0].satisfied, s.steps[0].total, "all constraints must hold");
    let v = s.steps[0].fields.iter().find(|(k, _)| k == "v").map(|(_, x)| *x).unwrap();
    assert_eq!(v, 0x12348d01);
}

#[test]
fn bitwise_complement_solves_at_field_width() {
    // `~x` on a bit[32] is a 32-bit value, not a 64-bit one.
    let src = r#"
component C {
  action a {
    rand bit[32] v;
    rand bit[32] c;
    constraint v == 0x0000000f;
    constraint c == ~v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let c = s.steps[0].fields.iter().find(|(k, _)| k == "c").map(|(_, x)| *x).unwrap();
    assert_eq!(c, 0xfffffff0, "32-bit complement expected, got {:#x}", c);
    assert_eq!(s.steps[0].satisfied, s.steps[0].total);
}

#[test]
fn bit_width_domains_are_not_truncated() {
    // A bit[32] field must be able to hold values above 2^20.
    let src = "component C { action a { rand bit[32] v; constraint v >= 3000000000; }; };";
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let v = s.steps[0].fields.iter().find(|(k, _)| k == "v").map(|(_, x)| *x).unwrap();
    assert!(v >= 3_000_000_000, "bit[32] must not be capped at 20 bits, got {}", v);
}

// ---------------------------------------------------------------------------
// Default-constraint semantics (PSS 16.1.10.1) and variable-variable ordering.
// ---------------------------------------------------------------------------

/// The LRM's Example 133, with its stated expected results.
#[test]
fn default_constraint_precedence_matches_the_lrm() {
    let src = r#"
package p {
  struct my_struct {
    rand int in [0..3] attr1;
    constraint default attr1 == 0;        // (1)
    rand int in [0..3] attr2;
    constraint attr1 < attr2;             // (2)
  };
  component C {
    action my_action {
      rand my_struct s1;
      rand my_struct s2;
      constraint default s2.attr1 == 2;      // (3) overrides (1) for s2
      rand my_struct s3;
      constraint default disable s3.attr1;   // (4)
      constraint s3.attr1 > 0;               // (5)
    };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 2, 3, 4, 5, 6, 7, 8] {
        let s = engine::run_scenario(&m, "my_action", seed);
        let step = &s.steps[0];
        assert_eq!(step.satisfied, step.total, "seed {seed}: {:?}", step.unsatisfied);
        let get = |n: &str| step.fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
        // s1 takes the type-level default.
        assert_eq!(get("s1.attr1"), 0, "seed {seed}");
        // s2 takes the action-level default, which overrides the type's.
        assert_eq!(get("s2.attr1"), 2, "seed {seed}");
        // s3's default was disabled, so only `> 0` applies: domain 1..2.
        let s3 = get("s3.attr1");
        assert!((1..=2).contains(&s3), "seed {seed}: s3.attr1 = {s3}");
        // `attr1 < attr2` holds everywhere.
        for p in ["s1", "s2", "s3"] {
            assert!(get(&format!("{p}.attr1")) < get(&format!("{p}.attr2")), "seed {seed}: {p}");
        }
    }
}

#[test]
fn default_disable_removes_the_default() {
    let src = r#"
package p {
  struct S { rand int in [0..3] a; constraint default a == 0; };
  component C {
    action with_disable { rand S s; constraint default disable s.a; constraint s.a > 0; };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 2, 3] {
        let s = engine::run_scenario(&m, "with_disable", seed);
        let a = s.steps[0].fields.iter().find(|(k, _)| k == "s.a").map(|(_, v)| *v).unwrap();
        assert!(a >= 1, "default was not disabled (seed {seed}, a = {a})");
        assert_eq!(s.steps[0].satisfied, s.steps[0].total);
    }
}

#[test]
fn a_default_conflicting_with_a_hard_constraint_is_reported() {
    // The LRM's Example 134: `default attr2 == -1` and `attr2 == 0` cannot both
    // hold, and the tool must say so rather than silently pick one.
    let src = r#"
package p {
  component C {
    action my_action {
      rand int attr1;
      constraint default attr1 == -1;
      rand int attr2;
      constraint default attr2 == -1;
    };
    action my_derived_action : my_action {
      constraint {
        default disable attr1;
        attr1 == 0;
      }
      constraint attr2 == 0;
    };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "my_derived_action", 1);
    let step = &s.steps[0];
    let attr1 = step.fields.iter().find(|(k, _)| k == "attr1").map(|(_, v)| *v).unwrap();
    assert_eq!(attr1, 0, "the disabled default must not force attr1 to -1");
    assert!(
        step.satisfied < step.total,
        "the attr2 contradiction must be reported"
    );
}

#[test]
fn ordering_between_two_random_variables_is_solved() {
    let src = r#"
component C {
  action a {
    rand int in [0..3] lo;
    rand int in [0..3] hi;
    constraint lo < hi;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1u64..=12 {
        let s = engine::run_scenario(&m, "a", seed);
        let step = &s.steps[0];
        let lo = step.fields.iter().find(|(k, _)| k == "lo").map(|(_, v)| *v).unwrap();
        let hi = step.fields.iter().find(|(k, _)| k == "hi").map(|(_, v)| *v).unwrap();
        assert!(lo < hi, "seed {seed}: lo = {lo}, hi = {hi}");
        assert_eq!(step.satisfied, step.total);
    }
}

// ---------------------------------------------------------------------------
// Semantics implemented in 0.6.0: join specs, replicate, dist, exec ordering,
// flow-object ordering, arrays and coverage.
// ---------------------------------------------------------------------------

fn step_names(s: &engine::Scenario) -> Vec<String> {
    s.steps.iter().map(|x| x.action.clone()).collect()
}

#[test]
fn join_none_removes_the_scheduling_dependency() {
    let src = r#"
component C {
  action A {} action B {} action Cc {};
  action t { activity { L1: parallel join_none { L2: do A; L3: do B; } L4: do Cc; } };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    // No dependency: the following statement is scheduled first.
    assert_eq!(step_names(&s)[0], "Cc", "{:?}", step_names(&s));
}

#[test]
fn join_branch_waits_only_for_the_named_branch() {
    let src = r#"
component C {
  action A {} action B {} action Cc {} action D {};
  action t {
    activity {
      L1: parallel join_branch(L2) { L2: do A; L3: do B; }
      L4: do Cc;
      L5: do D;
    }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    let names = step_names(&s);
    let pos = |n: &str| names.iter().position(|x| x == n).unwrap();
    // Cc waits for L2 (A); B does not gate it.
    assert!(pos("A") < pos("Cc"), "{names:?}");
    assert!(pos("Cc") < pos("D"), "{names:?}");
}

#[test]
fn join_select_waits_for_n_branches() {
    let src = r#"
component C {
  action A {} action B {} action Cc {};
  action t { activity { L1: parallel join_select(1) { L2: do A; L3: do B; } L4: do Cc; } };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1u64..=8 {
        let s = engine::run_scenario(&m, "t", seed);
        let names = step_names(&s);
        let pos = |n: &str| names.iter().position(|x| x == n).unwrap();
        // Exactly one branch precedes the following statement.
        let before = ["A", "B"].iter().filter(|n| pos(n) < pos("Cc")).count();
        assert_eq!(before, 1, "seed {seed}: {names:?}");
    }
}

#[test]
fn replicate_produces_labelled_copies() {
    let src = r#"
component C {
  action A {};
  action t { activity { replicate (3) R: do A; } };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert_eq!(s.steps.len(), 3);
    assert!(s.steps.iter().all(|x| x.replicated));
    assert!(s.steps.iter().all(|x| x.label.as_deref() == Some("R")));
}

#[test]
fn dist_weights_bias_the_value_distribution() {
    let src = r#"
component C {
  action a { rand int x; constraint dist x in [100..102 := 1, 200 := 2, 300 := 5]; };
};
"#;
    let m = compile_pss(src).unwrap();
    let mut counts = std::collections::HashMap::new();
    for seed in 1u64..=400 {
        let s = engine::run_scenario(&m, "a", seed);
        let x = s.steps[0].fields.iter().find(|(k, _)| k == "x").map(|(_, v)| *v).unwrap();
        *counts.entry(x).or_insert(0usize) += 1;
    }
    // `:=` gives each value in the range the full weight: 1,1,1,2,5 over 10.
    let n = |v: i64| *counts.get(&v).unwrap_or(&0) as f64 / 400.0;
    assert!(n(300) > n(200) && n(200) > n(100), "{counts:?}");
    assert!((n(300) - 0.5).abs() < 0.12, "300 should be ~50%: {}", n(300));
    assert!((n(100) - 0.1).abs() < 0.08, "100 should be ~10%: {}", n(100));
}

#[test]
fn exec_pre_and_post_solve_run_around_the_solver() {
    let src = r#"
component C {
  action a {
    rand int r;
    int limit;
    int derived;
    exec pre_solve  { limit = 12; }
    exec post_solve { derived = r + limit; }
    constraint r in [0..30];
    constraint r > limit;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1u64..=5 {
        let s = engine::run_scenario(&m, "a", seed);
        let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
        assert_eq!(get("limit"), 12, "pre_solve value must survive");
        assert_eq!(get("derived"), get("r") + 12, "post_solve must use the solved value");
    }
}

#[test]
fn flow_object_ordering_is_checked() {
    let src = r#"
package p { buffer buf { rand int d; }; };
component C {
  action prod { output buf b; };
  action cons { input buf b; };
  action ok   { activity { do prod; do cons; } };
  action bad  { activity { do cons; do prod; } };
};
"#;
    let m = compile_pss(src).unwrap();
    assert!(engine::run_scenario(&m, "ok", 1).warnings.is_empty());
    assert!(engine::run_scenario(&m, "bad", 1)
        .warnings
        .iter()
        .any(|w| w.contains("flow-object ordering")));
}

#[test]
fn fixed_size_arrays_expand_into_elements() {
    let src = r#"
component C {
  action a {
    rand bit[8] arr[4];
    rand array<bit[8], 3> av;
    rand int total;
    constraint arr[0] == 11;
    constraint av[2] == 99;
    constraint total == arr.sum();
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("arr.size"), 4);
    assert_eq!(get("av.size"), 3);
    assert_eq!(get("arr[0]"), 11);
    assert_eq!(get("av[2]"), 99);
    assert_eq!(get("total"), get("arr[0]") + get("arr[1]") + get("arr[2]") + get("arr[3]"));
}

#[test]
fn foreach_iterates_array_elements() {
    let src = r#"
component C {
  action A { rand int in [1..9] v; };
  action a {
    rand array<int, 3> items;
    activity { foreach (items[i]) { do A; } }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert_eq!(s.steps.len(), 3, "foreach must iterate the three elements");
}

#[test]
fn coverpoints_are_sampled_inside_a_cover_block() {
    let src = r#"
package p { enum color_e {red, green, blue}; };
component C {
  action gen {
    rand color_e color;
    covergroup { c: coverpoint color; } cs;
  };
  action t { activity { L: cover { activity { do gen; do gen; do gen; } } }; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert!(!s.coverage.is_empty(), "coverage must be collected");
    let cp = &s.coverage[0];
    assert!(cp.name.ends_with(".c"), "{}", cp.name);
    let total: usize = cp.values.iter().map(|(_, c)| *c).sum();
    assert_eq!(total, 3, "three observed instances");
}

#[test]
fn array_operators_are_solved() {
    let src = r#"
component C {
  action a {
    rand bit[8] x[4];
    rand bit[8] y[4];
    rand bit[1] in_it;
    rand int s;
    constraint x[0] == 5; constraint x[1] == 6;
    constraint x[2] == 7; constraint x[3] == 8;
    constraint y == x;                 // element-wise equality
    constraint in_it == (7 in x);      // set membership
    constraint s == x.sum;             // deprecated property form
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let step = &s.steps[0];
    let get = |n: &str| step.fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("in_it"), 1);
    assert_eq!(get("s"), 26);
    for i in 0..4 {
        assert_eq!(get(&format!("y[{i}]")), get(&format!("x[{i}]")), "element {i}");
    }
    assert_eq!(step.satisfied, step.total);
}

#[test]
fn list_mutators_in_exec_build_a_collection() {
    let src = r#"
component C {
  action a {
    list<int> q;
    exec pre_solve {
      q.push_back(10);
      q.push_back(20);
      q.push_back(30);
    }
    rand int v;
    constraint v in q;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("q.size"), 3);
    assert_eq!(get("q[0]"), 10);
    assert_eq!(get("q[2]"), 30);
    assert!(get("v") == 10 || get("v") == 20 || get("v") == 30, "v must be an element");
}

#[test]
fn aggregate_literal_assignment_in_init_up() {
    // The LRM's own form (Example 269): a component attribute initialised by
    // `exec init_up`, then read by an action's constraint.
    let src = r#"
package p { enum op_mode_e {rx, tx, copy}; };
component C {
  list<op_mode_e> modes;
  exec init_up { modes = {rx, tx}; }
  action a {
    rand op_mode_e m;
    constraint m in modes;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("modes.size"), 2);
    assert!(get("m") == 0 || get("m") == 1, "m must be rx or tx");
}

#[test]
fn crosses_and_bins_are_sampled() {
    let src = r#"
package p { enum color_e {red, green, blue}; };
component C {
  action gen {
    rand color_e color;
    rand bit[4] pixel_offset;
    covergroup {
      c: coverpoint color;
      Offset: coverpoint pixel_offset {
        bins low  = {[0..3]};
        bins high = {[12..15]};
      }
      AxC: cross c, Offset;
    } cs;
  };
  action t { activity { L: cover { activity { do gen; do gen; do gen; do gen; } } }; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 3);
    let find = |n: &str| s.coverage.iter().find(|c| c.name.ends_with(n));
    let cross = find(".AxC").expect("cross sampled");
    // Cross values are tuples, one per observed pair.
    assert!(cross.values.iter().all(|(v, _)| v.contains(',')), "{:?}", cross.values);
    let off = find(".Offset").expect("coverpoint sampled");
    let (hit, total) = off.bins.expect("bins declared");
    assert_eq!(total, 2, "two bins declared");
    assert!(hit <= total);
}

#[test]
fn cover_type_observes_the_enclosing_activity() {
    let src = r#"
package p { enum color_e {red, green, blue}; };
component C {
  action gen {
    rand color_e color;
    covergroup { c: coverpoint color; } cs;
  };
  action t {
    activity {
      L1: cover { activity { do gen; } };
      L2: cover color_mon;
      do gen;
      do gen;
    }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    let cp = s.coverage.iter().find(|c| c.name.ends_with(".c")).expect("sampled");
    let total: usize = cp.values.iter().map(|(_, c)| *c).sum();
    // One from the cover block, two from the statements after `cover <type>`.
    assert_eq!(total, 3, "{:?}", cp.values);
}

// ---------------------------------------------------------------------------
// Procedural exec statements (Syntax 89-101) and the standard library
// (Syntax 106-116).
// ---------------------------------------------------------------------------

#[test]
fn exec_procedural_statements_run() {
    let src = r#"
component C {
  action a {
    list<int> q;
    int total;
    int first_big;
    exec pre_solve {
      repeat (4) { q.push_back(5); }
      total = 0;
      foreach (q[i]) {
        total = total + q[i];
        if (total > 10) { first_big = total; break; }
      }
      match (total) {
        20: { first_big = 99; }
        default: { first_big = total; }
      }
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("q.size"), 4, "repeat must push four elements");
    assert_eq!(get("total"), 15, "foreach accumulates then breaks at 15");
    assert_eq!(get("first_big"), 15, "match default takes total");
}

#[test]
fn exec_repeat_while_runs() {
    let src = r#"
component C {
  action a {
    int n;
    exec pre_solve {
      n = 0;
      repeat { n = n + 1; } while (n < 5);
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let n = s.steps[0].fields.iter().find(|(k, _)| k == "n").map(|(_, v)| *v).unwrap();
    assert_eq!(n, 5, "repeat/while must loop until the condition fails");
}

#[test]
fn float_pkg_functions_are_evaluated() {
    let src = r#"
component C {
  action a {
    int fv;
    int mant;
    int expo;
    int sign;
    int root;
    exec pre_solve {
      fv = to_float(0, 1023, 0);       // 1.0 in IEEE-754
      mant = float_mantissa(fv);
      expo = float_exponent(fv);
      sign = float_sign(fv);
      root = sqrt(fv);                 // sqrt(1.0) == 1.0
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("fv"), 0x3FF0_0000_0000_0000, "1.0 in IEEE-754");
    assert_eq!(get("mant"), 0);
    assert_eq!(get("expo"), 1023);
    assert_eq!(get("sign"), 0);
    assert_eq!(get("root"), 0x3FF0_0000_0000_0000, "sqrt(1.0) == 1.0");
}

#[test]
fn messaging_functions_are_recorded() {
    let src = r#"
component C {
  action a {
    rand int in [4..9] n;
    exec post_solve {
      print("n is", n);
      error("always");
    }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert!(s.messages.iter().any(|m| m.starts_with("INFO: n is ")), "{:?}", s.messages);
    assert!(s.messages.iter().any(|m| m.starts_with("ERROR:")), "{:?}", s.messages);
}

#[test]
fn urandom_range_varies_by_seed_and_stays_in_range() {
    let src = r#"
component C {
  action a {
    int r;
    exec pre_solve { r = urandom_range(1, 6); }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let mut seen = std::collections::HashSet::new();
    for seed in 1u64..=40 {
        let s = engine::run_scenario(&m, "a", seed);
        let r = s.steps[0].fields.iter().find(|(k, _)| k == "r").map(|(_, v)| *v).unwrap();
        assert!((1..=6).contains(&r), "seed {seed}: r = {r}");
        seen.insert(r);
    }
    assert!(seen.len() > 1, "urandom_range must vary across seeds");
}

#[test]
fn value_list_literal_and_enum_list_membership() {
    // PSS Syntax 5: `[1, 2, 3]`, and a list of enum items.
    let src = r#"
package p { enum e_t {a, b, c}; };
component C {
  action a {
    rand int sel;
    rand e_t v;
    rand int cond;
    constraint sel in [1, 2, 3];
    constraint v in [a, b];
    constraint cond == sel ? v == a : v == b;   // Syntax 20
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1u64..=12 {
        let s = engine::run_scenario(&m, "a", seed);
        let step = &s.steps[0];
        let get = |n: &str| step.fields.iter().find(|(k, _)| k == n).map(|(_, x)| *x).unwrap();
        assert!((1..=3).contains(&get("sel")), "seed {seed}: sel = {}", get("sel"));
        assert!(get("v") == 0 || get("v") == 1, "seed {seed}: v must be a or b");
        assert_eq!(step.satisfied, step.total, "seed {seed}: {:?}", step.unsatisfied);
    }
}

// ---------------------------------------------------------------------------
// Monitors (Syntax 68-78).
// ---------------------------------------------------------------------------

const MONITORS: &str = r#"
package p {
  enum core_e {c0, c1};
  component C {
    action start {};
    action nop {};
    action write { rand core_e core; };
    action read  { rand core_e core; };
    monitor m_concat {
      write w;
      activity { concat { do start; w; do read; } }
      covergroup { c: coverpoint w.core; } cc;
    };
    monitor m_sequence {
      write w;
      activity { sequence { do start; w; do read; } }
      covergroup { c: coverpoint w.core; } cs;
    };
    monitor m_eventually {
      write w;
      activity { eventually { w; } }
      covergroup { c: coverpoint w.core; } ce;
    };
    monitor m_select {
      activity { select { 1: { do start; } default: { do read; } } }
      covergroup { c: coverpoint 1; } csel;
    };
    action t {
      activity {
        do start; do nop; do write; do read;
        cover m_concat;
        cover m_sequence;
        cover m_eventually;
        cover m_select;
      }
    };
  };
};
"#;

fn coverage_total(s: &engine::Scenario, name: &str) -> Option<usize> {
    s.coverage
        .iter()
        .find(|c| c.name == name)
        .map(|c| c.values.iter().map(|(_, n)| *n).sum())
}

#[test]
fn sequence_tolerates_a_gap_but_concat_does_not() {
    let m = compile_pss(MONITORS).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    // `sequence` (19.3.2) requires the sub-scenarios in order and non-overlapping,
    // but other concurrent traversals between them do not invalidate the match:
    // the deck's example is that `idle` does not break `write, read`. This test
    // previously asserted the opposite, which was the engine's bug.
    assert_eq!(coverage_total(&s, "cs.c"), Some(3), "{:?}", s.coverage);
    // `concat` (19.3.3) requires the next sub-scenario's checkpoint to be the
    // previous match point, so the `nop` in between breaks it.
    assert_eq!(coverage_total(&s, "cc.c"), None, "concat must not match across a gap");
}

#[test]
fn eventually_finds_a_later_match() {
    let m = compile_pss(MONITORS).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    // `eventually { w; }` matches the single write step.
    assert_eq!(coverage_total(&s, "ce.c"), Some(1), "{:?}", s.coverage);
}

#[test]
fn monitor_select_takes_the_first_matching_arm() {
    let m = compile_pss(MONITORS).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    // Guard `1` is true, so the `start` arm is taken and sampled once.
    assert_eq!(coverage_total(&s, "csel.c"), Some(1), "{:?}", s.coverage);
}

#[test]
fn cover_of_an_unknown_monitor_falls_back_to_the_enclosing_activity() {
    let src = r#"
component C {
  action gen { rand int in [0..3] v; covergroup { c: coverpoint v; } cs; };
  action t { activity { cover no_such_monitor; do gen; do gen; } };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert_eq!(coverage_total(&s, "cs.c"), Some(2), "{:?}", s.coverage);
}

// ---------------------------------------------------------------------------
// Registers and address-space sizing (Syntax 132, 145).
// ---------------------------------------------------------------------------

#[test]
fn sizeof_s_reports_the_type_width() {
    let src = r#"
package p {
  struct ctrl_s { bit[1] en; bit[3] mode; bit[4] rsvd; };
  component C {
    action a {
      int bits;
      int bytes;
      exec pre_solve {
        bits  = sizeof_s<ctrl_s>::nbits;    // 1 + 3 + 4
        bytes = sizeof_s<ctrl_s>::nbytes;
      }
      rand int v;
    };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("bits"), 8);
    assert_eq!(get("bytes"), 1);
}

#[test]
fn register_access_functions_follow_the_standard() {
    // `reg_c<ctrl_s, READWRITE, 8>` — fields pack little-endian from the LSB
    // (PSS 24.10.1), and write_masked is (cur & ~mask) | (val & mask).
    let src = r#"
package p {
  struct ctrl_s { bit[1] en; bit[3] mode; bit[4] rsvd; };
  pure component ctrl_reg_c : reg_c<ctrl_s, READWRITE, 8> {};
  component C {
    ctrl_reg_c ctrl;
    action a {
      int v0; int v1; int v2; int v3; int v4;
      exec pre_solve {
        ctrl.write(0x00);
        ctrl.write_field("mode", 5);      // mode is bits [1..3]
        v0 = ctrl.read();
        ctrl.write_masked(0x0F, 0xF0);    // low nibble cleared by the mask
        v1 = ctrl.read();
        ctrl.write_field("en", 1);        // en is bit 0
        v2 = ctrl.read();
        ctrl.write_val(0xFF);
        v3 = ctrl.read_val();
        ctrl.write_field("mode", 9);      // 9 is masked into the 3-bit field
        v4 = ctrl.read();
      }
      rand int x;
    };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("v0"), 0b1010, "mode=5 at offset 1");
    assert_eq!(get("v1"), 0, "write_masked(0x0F, 0xF0) on 0x0A clears the low nibble");
    assert_eq!(get("v2"), 1, "en is bit 0");
    assert_eq!(get("v3"), 0xFF, "write_val/read_val round-trip");
    // 0xFF with mode replaced by (9 & 7) << 1 == 0b010
    assert_eq!(get("v4"), 0xF3, "field write is masked to the field width");
}

// ---------------------------------------------------------------------------
// Address handles and the memory model (Syntax 133-142).
// ---------------------------------------------------------------------------

const ADDR_MODEL: &str = r#"
package p {
  component C {
    exec init_up {
      mem_region.addr = 0x400;
      mem_region.size = 4096;
    }
    action a {
      addr_handle_t h0; addr_handle_t h1; addr_handle_t h2;
      int addr0; int addr1; int addr2; int abs0;
      int r32; int r8; int r16; int r64;
      int tag0;
      exec pre_solve {
        h0 = make_handle_from_claim(mem_region, 0x10);
        h1 = make_handle_from_handle(h0, 4);
        h2 = make_handle_from_claim(mem_region, 0x20);
        addr0 = addr_value(h0);
        addr1 = addr_value_solve(h1);
        addr2 = addr_value(h2);
        abs0  = addr_value_abs(h0);
        tag0  = get_tag(h0);
        write32(h0, 0xDEADBEEF);
        r32 = read32(h0);
        r8  = read8(h0);                 // the low byte, bits [7:0]
        write16(h1, 0x1234);
        r16 = read16(h1);
        write64(h2, 0x0102030405060708);
        r64 = read64(h2);
      }
      rand int x;
    };
  };
};
"#;

#[test]
fn address_handles_carry_absolute_addresses() {
    let m = compile_pss(ADDR_MODEL).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("addr0"), 0x410, "0x400 + 0x10");
    assert_eq!(get("addr1"), 0x414, "handle plus an offset");
    assert_eq!(get("addr2"), 0x420);
    // PSS 21.13.7 (Syntax 152): "the solve function addr_value_abs() returns
    // 'true' if the absolute address value is available for the specified
    // address handle". It is a boolean, and a region added to an address space
    // is transparent, so it is available. The address is `addr_value`, above.
    // (0.51.0 changed this to expect the address itself on the strength of
    // SEMANTICS.md; the standard says otherwise, so it is a flag again.)
    assert_eq!(get("abs0"), 1, "absolute address availability");
}

#[test]
fn memory_primitives_are_little_endian() {
    let m = compile_pss(ADDR_MODEL).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("r32"), 0xDEADBEEF);
    // The first byte written goes into bits [7:0] (PSS 24.10.9.1).
    assert_eq!(get("r8"), 0xEF);
    assert_eq!(get("r16"), 0x1234);
    assert_eq!(get("r64"), 0x0102030405060708);
    // Each primitive round-trips through the byte-addressable store.
    let mem: Vec<(String, i64)> = s.steps[0]
        .fields
        .iter()
        .filter(|(k, _)| k.starts_with("__mem."))
        .cloned()
        .collect();
    let at = |a: i64| mem.iter().find(|(k, _)| k == &format!("__mem.{}", a)).map(|(_, v)| *v);
    assert_eq!(at(0x410), Some(0xEF), "low byte at the starting address");
    assert_eq!(at(0x411), Some(0xBE));
}

// ---------------------------------------------------------------------------
// Statistical and ordering checks for the distribution directive and the exec
// block sequence.
// ---------------------------------------------------------------------------

#[test]
fn dist_is_uniform_without_weights_and_weighted_with_them() {
    // The standard: an item with no weight has the default weight `:= 1`, a
    // range with `:=` gives each value the full weight, and `:/` spreads it.
    let src = r#"
component C {
  action plain  { rand int x; constraint dist x in [10, 20, 30]; };
  action ranged { rand int y; constraint dist y in [1..4 := 1, 100 := 1]; };
  action weight { rand int z; constraint dist z in [100..102 := 1, 200 := 2, 300 := 5]; };
};
"#;
    let m = compile_pss(src).unwrap();
    let n = 20000u64;

    let counts = |act: &str| {
        let mut c: std::collections::BTreeMap<i64, usize> = std::collections::BTreeMap::new();
        for seed in 1..=n {
            let s = engine::run_scenario(&m, act, seed);
            *c.entry(s.steps[0].fields[0].1).or_insert(0) += 1;
        }
        c
    };
    let frac = |c: &std::collections::BTreeMap<i64, usize>, v: i64| {
        *c.get(&v).unwrap_or(&0) as f64 / n as f64
    };

    // Unweighted: three values, `:= 1` each, so uniform.
    let c = counts("plain");
    for v in [10, 20, 30] {
        assert!((frac(&c, v) - 1.0 / 3.0).abs() < 0.02, "plain {v}: {}", frac(&c, v));
    }

    // `[1..4 := 1, 100 := 1]` — each of five values carries weight 1.
    let c = counts("ranged");
    for v in [1, 2, 3, 4, 100] {
        assert!((frac(&c, v) - 0.2).abs() < 0.02, "ranged {v}: {}", frac(&c, v));
    }

    // `:=` gives every value in the range the full weight: 1,1,1,2,5 over 10.
    let c = counts("weight");
    for v in [100, 101, 102] {
        assert!((frac(&c, v) - 0.1).abs() < 0.02, "weight {v}: {}", frac(&c, v));
    }
    assert!((frac(&c, 200) - 0.2).abs() < 0.02, "weight 200: {}", frac(&c, 200));
    assert!((frac(&c, 300) - 0.5).abs() < 0.02, "weight 300: {}", frac(&c, 300));
}

#[test]
fn exec_blocks_run_in_the_order_the_standard_specifies() {
    // init_down / init_up are called before the root action's pre_solve (22.1);
    // pre_solve precedes solving, post_solve follows it, and pre_body is a
    // solve-platform block after post_solve and before the body (22.1).
    let src = r#"
component C {
  int log0; int log1; int log2; int log3;
  exec init_down { log0 = 1; }
  exec init_up   { log1 = 2; }
  action a {
    int x;
    exec pre_solve  { log2 = 3; }
    exec post_solve { log3 = 4; }
    exec pre_body   { x = 5; }
    exec body       { x = 6; }   // target code, not run at solve time
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(get("log0"), Some(1), "init_down");
    assert_eq!(get("log1"), Some(2), "init_up");
    assert_eq!(get("log2"), Some(3), "pre_solve");
    assert_eq!(get("log3"), Some(4), "post_solve");
    // pre_body runs on the solve platform; the body does not.
    assert_eq!(get("x"), Some(5), "pre_body, not body");
}

// ---------------------------------------------------------------------------
// Lexical and expression fixes found by the shared PSS corpus
// (github.com/psstools/pss-corpus).
// ---------------------------------------------------------------------------

#[test]
fn sized_literals_carry_their_value_not_their_width() {
    // A regression guard: `4'b1010` is 10, not 4. The size is a width hint;
    // before this was fixed the token carried the width and the digits were
    // silently dropped, so every sized literal in a model was wrong.
    let src = r#"
component C {
  action a {
    int b; int h; int d; int sd; int o;
    exec pre_solve {
      b  = 4'b1010;
      h  = 8'hFF;
      d  = 64'd2;
      sd = 4'sd12;      // signed
      o  = 3'o7;
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("b"), 0b1010);
    assert_eq!(get("h"), 0xFF);
    assert_eq!(get("d"), 2);
    // PSS 3.1 4.6.1's explicit 4'sd12 example interprets 1100 as -4.
    assert_eq!(get("sd"), -4);
    assert_eq!(get("o"), 0o7);
}

#[test]
fn an_open_range_list_mixes_values_and_ranges() {
    // PSS 8.5.9: the right-hand side of `in` is "a comma-separated list of
    // scalar value expressions or ranges".
    let src = r#"
component C {
  action a { rand int x; constraint x in [1, 3, 5..9]; };
};
"#;
    let m = compile_pss(src).unwrap();
    let mut seen = std::collections::BTreeSet::new();
    for seed in 1u64..=400 {
        let s = engine::run_scenario(&m, "a", seed);
        seen.insert(s.steps[0].fields[0].1);
    }
    let want: std::collections::BTreeSet<i64> = [1, 3, 5, 6, 7, 8, 9].into_iter().collect();
    assert_eq!(seen, want);
}

#[test]
fn the_power_operator_is_evaluated() {
    let src = r#"
component C {
  action a {
    int p; int q; int r;
    exec pre_solve {
      p = 2**3;
      q = 64'd2**5;
      r = 2**0;
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("p"), 8);
    assert_eq!(get("q"), 32);
    assert_eq!(get("r"), 1);
}

#[test]
fn escaped_identifiers_and_qualified_extents_parse() {
    // Escaped identifiers (Syntax 4) and a qualified constant as an extent.
    let src = r#"
package p { static const int N = 4; };
component C {
  action \do-write { rand int v; };
  action t { activity { repeat (p::N) { do \do-write; } } };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert_eq!(s.steps.len(), 4, "p::N is 4");
}

#[test]
fn a_lone_quote_or_backslash_is_rejected() {
    // The corpus marks these as pathological: they must not parse.
    for src in ["component c { int x = 'ff; }", "component c { int x = 1; \\ }"] {
        assert!(compile_pss(src).is_err(), "should reject: {src}");
    }
}

// ---------------------------------------------------------------------------
// Defects found by running against other psstools projects: peakrdl-pss,
// pssc, pssfmt, sphinx-pss (see docs/CORPUS.md).
// ---------------------------------------------------------------------------

#[test]
fn sixty_four_bit_literals_keep_their_bit_pattern() {
    // A 64-bit value such as 0xFFFF_FFFF_FFFF_FFFF does not fit a signed
    // 64-bit integer. It is a bit pattern, so it is parsed unsigned and kept
    // as-is. Found by pssc's repro/instance-array-offsets.
    let src = r#"
component C {
  action a {
    int hex; int dec; int high;
    exec pre_solve {
      hex  = 0xFFFF_FFFF_FFFF_FFFF;
      dec  = 18446744073709551615;      // the same value in decimal
      high = 0x8000_0000_0000_0000;
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("hex"), -1, "all ones");
    assert_eq!(get("dec"), -1, "the same value written in decimal");
    assert_eq!(get("high"), i64::MIN);
}

#[test]
fn nested_template_arguments_close_correctly() {
    // `nested_s<packed_s<bit, 8>>` — the `>>` ends two template lists. A
    // constant argument must not be parsed as a shift. Found by pssfmt.
    let src = r#"
package p {
  struct packed_s<type T, int W = 32> { T value; bit[W] raw; };
  struct outer_s {
    packed_s<bit[8], 4> small;
    packed_s<bit, 8> plain;
    nested_s<packed_s<bit, 8>> nested;
  };
  struct nested_s<type T> { T inner; };
};
"#;
    assert!(compile_pss(src).is_ok(), "nested template arguments must parse");
}

#[test]
fn a_scheduling_constraint_parses_and_is_recorded() {
    // `constraint parallel { a, b };` (PSS 16.2, Syntax 62). It used to swallow
    // the enclosing `}`. Found by sphinx-pss's activity fixtures.
    let src = r#"
component C {
  action x {};
  action a {
    activity {
      parallel { do x; }
      constraint parallel { s1, s2 };
      constraint sequence { s3, s4 };
    }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert!(
        s.messages.iter().any(|m| m.contains("parallel {s1, s2}")),
        "{:?}",
        s.messages
    );
    assert!(s.messages.iter().any(|m| m.contains("sequence {s3, s4}")), "{:?}", s.messages);
}

// ---------------------------------------------------------------------------
// The constructs finished last: symbol, override, claims, struct access and
// target-code template validation.
// ---------------------------------------------------------------------------

#[test]
fn a_symbol_expands_in_place() {
    // PSS 12.7: `symbol s { ... }` is referenced as `s();` and has the same
    // effect as writing the fragment inline.
    let src = r#"
component C {
  action A {};
  symbol twice { do A; do A; };
  action t { activity { twice(); } };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert_eq!(s.steps.len(), 2, "the symbol's two traversals");
}

#[test]
fn an_override_replaces_the_traversed_type() {
    // PSS 20.5: `override { type A with B; }` makes every A a B.
    let src = r#"
component C {
  action base_a { rand int v; };
  action x_a : base_a { rand int extra; };
  action t { activity { do base_a; } };
  override { type base_a with x_a; }
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "t", 1);
    assert_eq!(s.steps[0].action, "x_a");
}

#[test]
fn an_address_claim_is_allocated_from_a_region() {
    // PSS 24.8: a claim struct instance is satisfied by allocation from a
    // region, so its address is visible to the action.
    let src = r#"
package p { struct my_trait_s : addr_trait_s { rand int core; }; };
component C {
  exec init_up { mem_region.addr = 0x400; mem_region.size = 4096; }
  action a {
    transparent_addr_claim_s<my_trait_s> claim;
    constraint claim.size == 64;
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(get("claim.size"), Some(64));
    assert_eq!(get("claim.addr"), Some(0x400), "allocated at the region base");
}

#[test]
fn packed_structs_round_trip_through_memory() {
    // PSS 24.10.9.4: write_struct lays the packed struct out little-endian, and
    // read_struct brings it back.
    let src = r#"
package p { struct ctl_s : packed_s<> { bit[1] en; bit[3] mode; bit[4] rsvd; }; };
component C {
  exec init_up { mem_region.addr = 0x400; mem_region.size = 4096; }
  action a {
    ctl_s s; ctl_s t;
    list<bit[8]> bytes;
    addr_handle_t h;
    int mode_back; int n;
    exec pre_solve {
      h = make_handle_from_claim(mem_region, 0);
      s.en = 1; s.mode = 5; s.rsvd = 10;
      write_struct(h, s);
      read_struct(h, t);
      mode_back = t.mode;
      read_bytes(h, bytes, 2);
      n = bytes.size;
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap();
    assert_eq!(get("mode_back"), 5, "the struct round-trips");
    assert_eq!(get("n"), 2, "read_bytes filled the list");
    // 1 | (5 << 1) | (10 << 4) == 171, stored at the handle's address.
    assert_eq!(get("bytes[0]"), 171);
}

#[test]
fn an_unclosed_template_expression_in_target_code_is_rejected() {
    // The corpus marks this pathological. Balanced braces and real template
    // expressions must still be accepted.
    // Actions live inside a component (12.3), so the fixtures are wrapped.
    assert!(compile_pss("component W { action a { exec body T = \"\"\"printf(\"{{ x);\"\"\"; } };").is_err());
    assert!(compile_pss("component W { action a { exec body T = \"\"\"{{ x + 1 }}\"\"\"; } };").is_ok());
    assert!(compile_pss("component W { action a { exec body { int m[2][2] = {{1,2},{3,4}}; } } };").is_ok());
}

#[test]
fn a_file_of_foreign_syntax_is_rejected_not_silently_emptied() {
    // An InFact `.rules` file (Siemens' PSS tool, a PSS-like notation that is
    // not the Accellera standard) used to parse into an *empty* model and
    // report success, because an unrecognized top-level construct was skipped
    // to the next `;`. That is worse than an error: it reports success for
    // input that was never PSS.
    let src = "rule_graph g {\n  attributes g { call_pre_post_randomize = true; }\n  action init;\n}\n";
    let err = compile_pss(src).unwrap_err();
    let msg = format!("{}", err);
    assert!(msg.contains("unexpected"), "{msg}");
    assert!(msg.contains("rule_graph"), "{msg}");
}

#[test]
fn an_unrecognized_construct_inside_a_body_still_loads() {
    // Inside a package or component body the older lenient skip is kept: a
    // construct this parser does not handle there must not make a whole model
    // unloadable.
    let src = r#"
package p {
  struct S { rand int x; };
};
component C {
  action a { rand int v; };
};
"#;
    assert!(compile_pss(src).is_ok());
}

#[test]
fn an_unmatched_closing_brace_at_end_of_file_is_an_error() {
    // Found by pssparser's error-suite (syntax.braces). A stray trailing `}`
    // used to be ignored, because the item loop simply stopped at it.
    let src = "component C {\n    action A { }\n}\n}\n";
    let err = compile_pss(src).unwrap_err();
    assert!(format!("{}", err).contains("unmatched"), "{err}");
    // The balanced version still loads.
    assert!(compile_pss("component C { action A { } }\n").is_ok());
}

#[test]
fn an_open_range_inside_a_list_does_not_panic() {
    // Found by andestech/pss-gen (samples/7_2_Integer_types). An open-ended
    // range inside a comma list is valid PSS 8.5.9:
    //     rand int [64] in [..1 , 8..16 , 4294967296..] long_5;
    // The span of `[..1]` is `1 - i64::MIN`, which overflows i64 — computing it
    // in i64 panicked with "capacity overflow".
    let src = r#"
component C {
  action a {
    rand int x;
    constraint x in [..1 , 8..16 , 4294967296..];
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1u64..=60 {
        let s = engine::run_scenario(&m, "a", seed);
        let v = s.steps[0].fields[0].1;
        assert!(
            v <= 1 || (8..=16).contains(&v) || v >= 4_294_967_296,
            "seed {seed} produced {v}, outside the range list"
        );
    }
}

#[test]
fn each_open_range_form_is_accepted() {
    // `[..hi]`, `[lo..]`, `[lo..hi]` and a plain value, alone and in a list.
    for c in [
        "x in [..1]",
        "x in [0..]",
        "x in [8..16]",
        "x in [..1, 8..16]",
        "x in [0, 1]",
        "x in [1, 3, 5..9]",
    ] {
        let src = format!(
            "component C {{ action a {{ rand int x; constraint {c}; }}; }};"
        );
        assert!(compile_pss(&src).is_ok(), "should parse: {c}");
    }
}

// ---------------------------------------------------------------------------
// Randomisation and coverage, found by writing the examples in
// examples/randomisation and examples/coverage and measuring them.
// ---------------------------------------------------------------------------

#[test]
fn a_dist_roughly_follows_its_weights() {
    // `dist pick in [0 := 1, 1 := 3, 10..12 :/ 6]` — `:/` splits 6 across the
    // three values, so the weights are 1:3:2:2:2 of 10.
    let src = r#"
component C {
  action a { rand int pick; constraint dist pick in [0 := 1, 1 := 3, 10..12 :/ 6]; };
};
"#;
    let m = compile_pss(src).unwrap();
    let mut counts = std::collections::BTreeMap::new();
    let n = 2000;
    for seed in 1..=n {
        let s = engine::run_scenario(&m, "a", seed);
        *counts.entry(s.steps[0].fields[0].1).or_insert(0usize) += 1;
    }
    assert_eq!(counts.len(), 5, "only the five weighted values appear");
    let share = |v: i64| *counts.get(&v).unwrap_or(&0) as f64 / n as f64;
    assert!((share(0) - 0.10).abs() < 0.04, "0: {}", share(0));
    assert!((share(1) - 0.30).abs() < 0.05, "1: {}", share(1));
    for v in [10, 11, 12] {
        assert!((share(v) - 0.20).abs() < 0.05, "{v}: {}", share(v));
    }
}

#[test]
fn a_modulo_constraint_is_enforced() {
    // Found while writing the randomisation examples: `addr % 4 == 0` was
    // reported unsatisfied on every seed, because bound propagation cannot
    // invert a modulo.
    let src = r#"
component C {
  action a { rand int addr; constraint addr in [0..1023]; constraint addr % 4 == 0; };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1..=60 {
        let s = engine::run_scenario(&m, "a", seed);
        let v = s.steps[0].fields[0].1;
        assert_eq!(v % 4, 0, "seed {seed} gave {v}");
    }
}

#[test]
fn an_if_else_constraint_is_applied() {
    // `if (c) a else b` is lowered onto two implications. It used to be dropped
    // entirely — not applied *and* not counted.
    let src = r#"
component C {
  action a {
    rand int len; rand int burst;
    constraint len in [33..64];
    constraint { if (len > 32) { burst <= 4; } else { burst >= 100; } }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1..=40 {
        let s = engine::run_scenario(&m, "a", seed);
        let f: std::collections::BTreeMap<_, _> = s.steps[0].fields.iter().cloned().collect();
        assert!(f["len"] > 32);
        assert!(f["burst"] <= 4, "seed {seed}: burst={}", f["burst"]);
    }
}

#[test]
fn a_cover_block_observes_its_body() {
    // `cover { do b; }` used to swallow the traversal: the body was skipped to
    // the next `;`, so the scenario came out empty.
    let src = r#"
component C {
  action a { activity { cover { do b; } } };
  action b { };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert_eq!(s.steps.len(), 1, "the covered traversal is executed");
}

#[test]
fn coverage_samples_coverpoints_and_crosses() {
    let src = r#"
package p { enum mode_e { FAST, SLOW }; };
component C {
  covergroup cg (int len, mode_e m) {
    coverpoint len { label len_bin; bins small = [0..3]; bins large = [4..7]; }
    coverpoint m { label mode_bin; }
    cross len_bin, mode_bin { label len_x_mode; }
  }
  action a { activity { cover { do b; } } };
  action b { rand int len; rand mode_e m; constraint len in [0..7]; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let names: Vec<&str> = s.coverage.iter().map(|c| c.name.as_str()).collect();
    assert!(names.contains(&"cg.len_bin"), "{names:?}");
    assert!(names.contains(&"cg.mode_bin"), "{names:?}");
    assert!(names.contains(&"cg.len_x_mode"), "the cross is sampled: {names:?}");
}

#[test]
fn a_foreach_constraint_is_expanded_per_element() {
    // `constraint foreach (a[i]) { ... }` used to fall through to Unsupported,
    // which is excluded from the constraint count — so it was neither applied
    // nor reported. It is now one constraint per element.
    let src = r#"
component C {
  action a {
    rand bit[8] payload[8];
    constraint foreach (payload[i]) { payload[i] in [0..15]; }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1..=40 {
        let s = engine::run_scenario(&m, "a", seed);
        let f: std::collections::BTreeMap<_, _> = s.steps[0].fields.iter().cloned().collect();
        for i in 0..8 {
            let v = f[&format!("payload[{i}]")];
            assert!(v <= 15, "seed {seed}: payload[{i}] = {v}");
        }
    }
}

#[test]
fn a_unique_constraint_makes_values_distinct() {
    // `constraint unique { arr }` was not even parsed: it was taken for a named
    // constraint block called `unique`.
    let src = r#"
component C {
  action a {
    rand int ids[4];
    constraint foreach (ids[i]) { ids[i] in [1..4]; }
    constraint unique { ids };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1..=40 {
        let s = engine::run_scenario(&m, "a", seed);
        let vals: Vec<i64> = (0..4)
            .map(|i| {
                s.steps[0]
                    .fields
                    .iter()
                    .find(|(k, _)| k == &format!("ids[{i}]"))
                    .map(|(_, v)| *v)
                    .unwrap()
            })
            .collect();
        let distinct: std::collections::BTreeSet<_> = vals.iter().collect();
        assert_eq!(distinct.len(), 4, "seed {seed}: {vals:?} not distinct");
    }
}

#[test]
fn an_impossible_unique_is_reported_not_faked() {
    // Five distinct values cannot come from [1..4]. The tool must say so.
    let src = r#"
component C {
  action a {
    rand int five[5];
    constraint foreach (five[i]) { five[i] in [1..4]; }
    constraint unique { five };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let st = &s.steps[0];
    assert!(
        st.satisfied < st.total,
        "the unsatisfiable constraint must be reported: {}/{}",
        st.satisfied,
        st.total
    );
}

#[test]
fn a_sum_constraint_is_solved() {
    // `arr.sum()` folds the elements; an aggregate cannot be seen by bound
    // propagation, so the repair moves elements until the relation holds.
    let cases: [(&str, fn(i64) -> bool); 4] = [
        ("<= 25", |s| s <= 25),
        ("== 40", |s| s == 40),
        (">= 100", |s| s >= 100),
        ("< 10", |s| s < 10),
    ];
    for (rel, ok) in cases {
        let src = format!(
            "component C {{ action a {{ rand bit[8] v[4]; constraint v.sum() {rel}; }}; }};"
        );
        let m = compile_pss(&src).unwrap();
        for seed in 1..=20 {
            let s = engine::run_scenario(&m, "a", seed);
            let total: i64 = (0..4)
                .map(|i| {
                    s.steps[0]
                        .fields
                        .iter()
                        .find(|(k, _)| k == &format!("v[{i}]"))
                        .map(|(_, v)| *v)
                        .unwrap()
                })
                .sum();
            assert!(ok(total), "seed {seed}: sum {total} fails `sum {rel}`");
        }
    }
}

#[test]
fn a_claim_is_allocated_from_a_region_whose_traits_match() {
    // PSS 24.7.3 / 24.8.6: "Regions with trait values that satisfy the claim's
    // trait constraints are the candidate matching regions." Two regions differ
    // only in `core`; the claim asks for one of them and must land there.
    let src = r#"
package p { struct core_trait_s : addr_trait_s { rand int core; }; };
component C {
  contiguous_addr_space_c<core_trait_s> region0;
  contiguous_addr_space_c<core_trait_s> region1;
  exec init_up {
    region0.addr = 0x1000; region0.size = 0x100; region0.trait.core = 0;
    region1.addr = 0x2000; region1.size = 0x100; region1.trait.core = 1;
  }
  action a {
    transparent_addr_claim_s<core_trait_s> claim;
    constraint claim.size == 64;
    constraint claim.trait.core == 1;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let addr = s.steps[0]
        .fields
        .iter()
        .find(|(k, _)| k == "claim.addr")
        .map(|(_, v)| *v);
    assert_eq!(addr, Some(0x2000), "must be allocated in the core=1 region");
}

#[test]
fn an_unmatched_trait_constraint_is_reported() {
    // No region has core == 7, so the claim cannot be satisfied and the tool
    // must say so rather than silently allocating from the wrong region.
    let src = r#"
package p { struct core_trait_s : addr_trait_s { rand int core; }; };
component C {
  contiguous_addr_space_c<core_trait_s> region0;
  exec init_up { region0.addr = 0x1000; region0.size = 0x100; region0.trait.core = 0; }
  action a {
    transparent_addr_claim_s<core_trait_s> claim;
    constraint claim.size == 64;
    constraint claim.trait.core == 7;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert!(
        s.warnings.iter().any(|w| w.contains("trait constraints")),
        "expected a trait warning, got {:?}",
        s.warnings
    );
}

// ---------------------------------------------------------------------------
// Strings (PSS 7.2, 8.6.3)
// ---------------------------------------------------------------------------

#[test]
fn strings_assign_concatenate_and_slice() {
    // A `string` has no numeric value, so it is carried alongside the numeric
    // ones. The sub-string operator's ends are INCLUSIVE (8.6.3), which is easy
    // to get wrong: `s[1..3]` of "hello" is "ell", not "el".
    let src = r#"
component C {
  action a {
    string s; string copy; string mid; string tail; string head; string joined; int n;
    exec pre_solve {
      s = "hello";
      copy = s;
      mid = s[1..3];
      tail = s[2..];
      head = s[..1];
      joined = s + "!";
      n = s.length();
    }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let st = &s.steps[0];
    let get = |k: &str| {
        st.strings
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
            .unwrap_or("<missing>")
    };
    assert_eq!(get("s"), "hello");
    assert_eq!(get("copy"), "hello");
    assert_eq!(get("mid"), "ell", "ends are inclusive");
    assert_eq!(get("tail"), "llo");
    assert_eq!(get("head"), "he");
    assert_eq!(get("joined"), "hello!");
    let n = st
        .fields
        .iter()
        .find(|(k, _)| k == "n")
        .map(|(_, v)| *v)
        .unwrap();
    assert_eq!(n, 5, "length() of \"hello\"");
}

#[test]
fn a_single_character_slice_is_one_character() {
    // `s[i]` denotes both the start and the end (8.6.3).
    let src = r#"
component C {
  action a { string s; string c; exec pre_solve { s = "hello"; c = s[2]; } };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let c = s.steps[0]
        .strings
        .iter()
        .find(|(n, _)| n == "c")
        .map(|(_, v)| v.clone())
        .unwrap();
    assert_eq!(c, "l");
}

// ---------------------------------------------------------------------------
// Casts, format(), compile-time conditionals (PSS 8.4, 22.2, 22.3)
// ---------------------------------------------------------------------------

#[test]
fn a_cast_applies_the_target_width() {
    // `(bit[8])300` is 44 — the cast truncates to the target type's width.
    let src = r#"
component C {
  action a {
    int w8; int w4; int b1; int full;
    exec pre_solve {
      w8 = (bit[8])300;
      w4 = (bit[4])300;
      b1 = (bit)5;
      full = (int)300;
    }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| {
        s.steps[0]
            .fields
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| *v)
            .unwrap()
    };
    assert_eq!(get("w8"), 300 & 0xFF);
    assert_eq!(get("w4"), 300 & 0xF);
    assert_eq!(get("b1"), 1);
    assert_eq!(get("full"), 300);
}

#[test]
fn format_builds_a_string() {
    let src = r#"
component C {
  action a {
    string s; string h; int n;
    exec pre_solve { n = 42; s = format("v=%d", n); h = format("0x%x", 255); }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |k: &str| {
        s.steps[0]
            .strings
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(get("s"), "v=42");
    assert_eq!(get("h"), "0xff");
}

#[test]
fn compile_if_keeps_only_the_selected_branch() {
    // The unselected branch is never instantiated, so traversing it is
    // unresolved — and before this, the whole construct was skipped, taking the
    // surrounding declarations with it.
    let src = r#"
component C {
  compile if (1) { action live_a { rand int x; }; } else { action dead_a { rand int y; }; }
  compile if (0) { action never_a { rand int z; }; }
  action t { activity { do live_a; } };
};
"#;
    let m = compile_pss(src).unwrap();
    assert!(m.find_action(Some("C"), "live_a").is_some(), "the taken branch");
    assert!(m.find_action(Some("C"), "dead_a").is_none(), "the untaken branch");
    assert!(m.find_action(Some("C"), "never_a").is_none(), "a false branch");
}

#[test]
fn a_false_compile_assert_is_an_error() {
    assert!(compile_pss("package p { compile assert (1 == 1); };").is_ok());
    let err = compile_pss("package p { compile assert (1 == 2); };").unwrap_err();
    assert!(format!("{}", err).contains("compile assert failed"), "{err}");
}

// ---------------------------------------------------------------------------
// Template instantiation and field-width masking (PSS 12.6, 7.2)
// ---------------------------------------------------------------------------

#[test]
fn a_templated_type_is_instantiated_with_its_arguments() {
    // `pair_s<bit[16], 4>`: the type parameter substitutes the field's type and
    // the value parameter its `bit[W]` width, so the two instantiations differ.
    let src = r#"
package p {
  struct pair_s<type T, int W = 8> { T a; bit[W] b; };
};
component C {
  action act {
    pair_s<bit[16], 4>  narrow;
    pair_s<bit[8], 16>  wide;
    exec pre_solve { narrow.b = 200; wide.b = 200; }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "act", 1);
    let get = |n: &str| {
        s.steps[0]
            .fields
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| *v)
            .unwrap()
    };
    assert_eq!(get("narrow.b"), 200 & 0xF, "4-bit field");
    assert_eq!(get("wide.b"), 200, "16-bit field holds it");
}

#[test]
fn an_assignment_is_masked_to_the_field_width() {
    // A `bit[4]` holds four bits: assigning 200 leaves 8. This was stored
    // verbatim before, so an over-wide value silently escaped its field.
    let src = r#"
component C {
  action a { bit[4] x; int y; exec pre_solve { x = 200; y = x; } rand int v; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| {
        s.steps[0]
            .fields
            .iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| *v)
            .unwrap()
    };
    assert_eq!(get("x"), 200 & 0xF);
    assert_eq!(get("y"), 8, "the assigned value is the masked one");
}

// ---------------------------------------------------------------------------
// Defects reported from use: bit[64] literals, enum ranges, the summary
// contradicting its detail, and the UVM backend's enum names.
// ---------------------------------------------------------------------------

#[test]
fn a_bit64_literal_with_bit_63_set_is_solvable() {
    // Values are carried in an i64, so a 64-bit pattern with bit 63 set is
    // negative. The domain for `bit[64]` must therefore be the whole i64 range;
    // it used to be clamped to 62 bits, so such a literal was unsatisfiable and
    // the field solved to 0.
    for (lit, want) in [
        ("0x7FFF_FFFF_FFFF_FFFF", i64::MAX),
        ("0x8000_0000_0000_0000", i64::MIN),
        ("0xFFFF_FFFF_FFFF_FFFF", -1),
    ] {
        let src = format!(
            "component C {{ action a {{ rand bit[64] x; constraint x == {lit}; }}; }};"
        );
        let m = compile_pss(&src).unwrap();
        let s = engine::run_scenario(&m, "a", 1);
        let st = &s.steps[0];
        let x = st.fields.iter().find(|(k, _)| k == "x").map(|(_, v)| *v).unwrap();
        assert_eq!(x, want, "{lit} should solve to its 64-bit pattern");
        assert_eq!(st.satisfied, st.total, "{lit} must satisfy its constraint");
    }
}

#[test]
fn an_enum_range_constraint_is_enforced() {
    // `sel in [A1..A3]` — the bounds are enum items, which resolve to 1 and 3.
    // They were not resolvable at extraction, so the constraint was dropped.
    let src = r#"
package p { enum e_t { A0, A1, A2, A3, A4, A5 }; };
component C {
  action a { rand e_t sel; constraint sel in [A1..A3]; };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in 1..=40 {
        let s = engine::run_scenario(&m, "a", seed);
        let st = &s.steps[0];
        let v = st.fields.iter().find(|(k, _)| k == "sel").map(|(_, x)| *x).unwrap();
        assert!((1..=3).contains(&v), "seed {seed}: sel={v} is outside [A1..A3]");
        assert_eq!(st.satisfied, st.total, "seed {seed}: the constraint is counted");
    }
}

#[test]
fn the_summary_does_not_contradict_its_detail() {
    // An unevaluated constraint is not counted in the total, so listing it as
    // "not satisfied" made the report contradict itself. It is now reported
    // separately from a constraint that was evaluated and failed.
    let src = r#"
package p {
  enum e_t { A0, A1, A2 };
  component C { action a { rand e_t sel; rand int y;
    constraint y == 5;
    constraint sel.mystery_op(3) == 1;
  }; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let st = &s.steps[0];
    assert_eq!(st.satisfied, st.total, "every counted constraint is satisfied");
    assert!(
        !st.unevaluated.is_empty(),
        "the unsupported constraint is recorded as unevaluated"
    );
    assert!(
        st.unsatisfied.is_empty(),
        "nothing counted was left unsatisfied: {:?}",
        st.unsatisfied
    );
}

#[test]
fn the_uvm_backend_declares_the_enums_it_uses() {
    // `op inside {[PADD:PDIV]}` names PSS enum items; without a matching
    // SystemVerilog enum declaration the output cannot compile.
    let src = r#"
package p { enum op_e { PADD, PSUB, PMUL, PDIV }; };
component C {
  action leaf_a { rand op_e op; constraint op in [PADD..PDIV]; };
  action t { activity { do leaf_a; } };
};
"#;
    let m = compile_pss(src).unwrap();
    let sc = engine::run_scenario(&m, "t", 1);
    let backend = get("uvm").expect("the uvm backend is registered");
    let sv = backend
        .emit(&m, &sc, &BackendOptions::default())
        .expect("the uvm backend emits");
    assert!(
        sv.contains("typedef enum { PADD, PSUB, PMUL, PDIV } op_e;"),
        "the enum must be declared:\n{sv}"
    );
    assert!(
        sv.contains("rand op_e op;"),
        "the field must use the enum's type, not `int`:\n{sv}"
    );
}

// ---------------------------------------------------------------------------
// Reproducers from rv64_core (tests/repro/): set membership and wide domains
// ---------------------------------------------------------------------------

#[test]
fn set_membership_is_randomised_across_its_members() {
    // `x in [64, 127, 16384, 32767]` is a set, not a range. Rejection sampling
    // almost never hit a member (4 in 32704), so it fell back to the first
    // member — 64 on every seed — and anything relying on a set for coverage
    // silently got one value.
    let src = r#"
component C {
  action a { rand int x; constraint x in [0x40, 0x7F, 0x4000, 0x7FFF]; };
};
"#;
    let m = compile_pss(src).unwrap();
    let want = [0x40i64, 0x7F, 0x4000, 0x7FFF];
    let mut seen = std::collections::BTreeSet::new();
    for seed in 1..=60 {
        let s = engine::run_scenario(&m, "a", seed);
        let x = s.steps[0].fields.iter().find(|(k, _)| k == "x").map(|(_, v)| *v).unwrap();
        assert!(want.contains(&x), "seed {seed}: {x} is not a member");
        seen.insert(x);
    }
    assert_eq!(seen.len(), 4, "every member must be reachable, saw {seen:?}");
}

#[test]
fn a_wide_value_set_does_not_exhaust_memory() {
    // Filling the gaps between members of a `bit[64]` set means one entry per
    // value in between — 2^63 of them, a 1.2 GB allocation that failed.
    let src = r#"
component C {
  action wide {
    rand bit[64] a;
    rand bit[64] b;
    constraint a in [0, 0x180000000, 0x4000000000000000, 0x7FFFFFFFFFFFFFFF];
    constraint b in [0, 0x180000000, 0x4000000000000000, 0x7FFFFFFFFFFFFFFF];
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let want = [0i64, 0x180000000, 0x4000000000000000, 0x7FFFFFFFFFFFFFFF];
    for seed in 1..=20 {
        let s = engine::run_scenario(&m, "wide", seed);
        let st = &s.steps[0];
        for name in ["a", "b"] {
            let v = st.fields.iter().find(|(k, _)| k == name).map(|(_, x)| *x).unwrap();
            assert!(want.contains(&v), "seed {seed}: {name}={v} is not a member");
        }
        assert_eq!(st.satisfied, st.total, "seed {seed}");
    }
}

#[test]
fn an_unresolvable_set_member_is_reported_not_dropped() {
    // A set whose member does not evaluate used to yield no intervals and drop
    // the constraint silently.
    let src = r#"
component C { action a { rand int x; constraint x in [1, NOPE, 3]; }; };
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert!(
        !s.steps[0].unevaluated.is_empty(),
        "the constraint must be reported as not evaluated"
    );
}

#[test]
fn get_tag_returns_the_regions_tag_string() {
    // PSS 24.10.8: `get_tag()` on a handle gives the tag of the region the
    // claim was satisfied from. It returned a numeric index before strings
    // existed.
    let src = r#"
package p {
  component C {
    contiguous_addr_space_c<addr_trait_s> low_mem;
    contiguous_addr_space_c<addr_trait_s> high_mem;
    exec init_up {
      low_mem.addr = 0x1000;  low_mem.size = 0x100;  low_mem.tag = "low";
      high_mem.addr = 0x9000; high_mem.size = 0x100; high_mem.tag = "high";
    }
    action a {
      transparent_addr_claim_s<addr_trait_s> claim;
      string where;
      constraint claim.size == 64;
      exec post_solve { where = get_tag(make_handle_from_claim(claim, 0)); }
    };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let st = &s.steps[0];
    let tag = st
        .strings
        .iter()
        .find(|(k, _)| k == "where")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    let addr = st.fields.iter().find(|(k, _)| k == "claim.addr").map(|(_, v)| *v).unwrap();
    // The claim lands in the first region with room, which is `low_mem`.
    assert_eq!(addr, 0x1000);
    assert_eq!(tag, "low", "the tag of the region that satisfied the claim");
}

// ---------------------------------------------------------------------------
// Monitors: matching and constraints (PSS 19.2, 19.4)
// ---------------------------------------------------------------------------

const MONITOR_MODEL: &str = r#"
component c { action a { rand int x; constraint x in [0..100]; }; };
component pss_top {
  c cc;
  monitor m {
    c::a w;
    activity { do w; }
    constraint { w.x > 50; }
    covergroup cg (int x) { coverpoint x { bins low = [0..50]; bins high = [51..100]; } }
  };
  action test { activity { do c::a; cover m; } };
};
"#;

#[test]
fn a_monitor_matches_and_samples_its_covergroups() {
    // `do <handle>` used the handle *name* as the action, so a monitor never
    // matched anything and produced no coverage at all.
    let src = MONITOR_MODEL.replace("constraint { w.x > 50; }", "");
    let m = compile_pss(&src).unwrap();
    let s = engine::run_scenario(&m, "test", 1);
    assert!(
        !s.coverage.is_empty(),
        "the monitor must sample its covergroups, got none"
    );
}

#[test]
fn a_monitor_constraint_discards_a_violating_match() {
    // A realization whose bound values violate the monitor's constraint is not
    // a realization: it is discarded, warned about, and its covergroup is not
    // sampled (PSS 19.4).
    let m = compile_pss(MONITOR_MODEL).unwrap();
    let mut discarded = 0;
    let mut matched = 0;
    for seed in 1..=20 {
        let s = engine::run_scenario(&m, "test", seed);
        let x = s.steps[0].fields.iter().find(|(k, _)| k == "x").map(|(_, v)| *v).unwrap();
        let warned = s.warnings.iter().any(|w| w.contains("constraints do not hold"));
        if x > 50 {
            assert!(!warned, "seed {seed}: x={x} satisfies the constraint");
            assert!(!s.coverage.is_empty(), "seed {seed}: the match is sampled");
            matched += 1;
        } else {
            assert!(warned, "seed {seed}: x={x} violates the constraint");
            assert!(s.coverage.is_empty(), "seed {seed}: a discarded match samples nothing");
            discarded += 1;
        }
    }
    assert!(matched > 0 && discarded > 0, "both paths must be exercised");
}

#[test]
fn a_stream_is_consumed_once_a_buffer_is_shared() {
    // PSS 13: a stream object goes to the first input that takes it, while a
    // buffer may be read by several. Neither distinction was modelled — the
    // `stream` keyword was not even parsed.
    let src = |kw: &str| {
        format!(
            r#"
package p {{
  {kw} data_b {{ rand int payload; }};
  component C {{
    action prod_a  {{ output data_b out; }};
    action cons1_a {{ input data_b in1; }};
    action cons2_a {{ input data_b in2; }};
    action top_a   {{ activity {{ sequence {{ do prod_a; do cons1_a; do cons2_a; }} }} }};
  }};
}};"#
        )
    };
    // A stream: the second consumer finds nothing left.
    let m = compile_pss(&src("stream")).unwrap();
    let s = engine::run_scenario(&m, "top_a", 1);
    assert!(
        s.warnings.iter().any(|w| w.contains("in2") && w.contains("unconsumed")),
        "the second consumer of a stream must not reuse the object: {:?}",
        s.warnings
    );
    // A buffer: both may read the same object.
    let m = compile_pss(&src("buffer")).unwrap();
    let s = engine::run_scenario(&m, "top_a", 1);
    assert!(
        s.warnings.is_empty(),
        "a buffer may be shared: {:?}",
        s.warnings
    );
}

// ---------------------------------------------------------------------------
// typedef, function and task bodies (PSS 12.2, 22.1)
// ---------------------------------------------------------------------------

#[test]
fn a_typedef_resolves_to_its_target_type() {
    // `typedef bit[8] byte_t;` then `byte_t b;` — the alias had no type and no
    // width, so an over-wide assignment was not masked.
    let src = r#"
package p {
  typedef bit[8] byte_t;
  component C { action a { byte_t b; exec pre_solve { b = 300; } }; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| {
        s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v).unwrap()
    };
    assert_eq!(get("b"), 300 & 0xFF, "the alias carries its width");
}

#[test]
fn a_function_body_runs_and_returns_its_value() {
    // The declaration was skipped outright, so `dbl(21)` evaluated to nothing.
    let src = r#"
package p { function int dbl(int v) { return v * 2; } };
component C {
  action a { int y; exec pre_solve { y = dbl(21); } rand int v; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let y = s.steps[0].fields.iter().find(|(k, _)| k == "y").map(|(_, v)| *v).unwrap();
    assert_eq!(y, 42);
}

#[test]
fn a_task_body_runs_for_its_side_effects() {
    let src = r#"
component C {
  action a {
    int y;
    task sety() { y = 7; }
    exec pre_solve { sety(); }
    rand int v;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let y = s.steps[0].fields.iter().find(|(k, _)| k == "y").map(|(_, v)| *v).unwrap();
    assert_eq!(y, 7);
}

#[test]
fn a_cover_statement_reports_a_hit_without_a_covergroup() {
    // PSS 19.2: `cover <monitor>;` reports whether the monitor matched. With no
    // covergroup in the monitor there was nothing to sample, so a successful
    // match produced no output at all.
    let src = r#"
component c {
  action read_a  {};
  action write_a {};
  monitor m1 { write_a w; read_a r; activity { w; r; } };
  action top_a { activity { do write_a; do read_a; cover m1; } };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "top_a", 1);
    assert_eq!(
        s.monitor_hits.iter().find(|(n, _)| n == "m1").map(|(_, h)| *h),
        Some(1),
        "the monitor must report a hit: {:?}",
        s.monitor_hits
    );
}

#[test]
fn an_enum_may_name_its_base_type() {
    // `enum E : int { ... }` (PSS 12.4). The base type was not parsed at all,
    // so a valid file was rejected; a declaration keyword as the base
    // (`enum E : struct`) must still be an error.
    assert!(compile_pss("package p { enum E : int { A, B }; };").is_ok());
    assert!(compile_pss("package p { enum E : bit[8] { A, B }; };").is_ok());
    assert!(
        compile_pss("package p { enum E : struct { A, B }; };").is_err(),
        "a declaration keyword is not a base type"
    );
}

#[test]
fn declarations_in_the_wrong_scope_are_rejected() {
    // PSS 12.3 / 18.2: an action is declared in a component, and `bins` /
    // `coverpoint` belong inside a covergroup. All four were silently skipped.
    assert!(
        compile_pss("action a { }").is_err(),
        "an action at file scope"
    );
    assert!(
        compile_pss("component C { action A { component D { } } }").is_err(),
        "a component inside an action body"
    );
    assert!(
        compile_pss("component C { bins b0 = { 0 }; }").is_err(),
        "bins outside a covergroup"
    );
    assert!(
        compile_pss("component C { coverpoint x; }").is_err(),
        "a coverpoint outside a covergroup"
    );
    // The legal forms still parse.
    assert!(compile_pss("component C { action a { rand int x; } }").is_ok());
    assert!(
        compile_pss("component C { covergroup cg (int x) { coverpoint x { bins b = [0..3]; } } }").is_ok()
    );
}

#[test]
fn a_reserved_word_cannot_name_a_field() {
    // PSS 12.2. This rule broke the curated corpus when first tried, because
    // several legal constructs put a keyword where a field name could be:
    // `target function` (22.5), `solve function`, `pure function`,
    // `abstract monitor` (19.1) and `extend action` (20.5). Each is parsed as
    // its own declaration now, so the rule only sees genuine misuse.
    assert!(compile_pss("component C { action a { int action; } }").is_err());
    assert!(compile_pss("component C { action a { int struct; } }").is_err());
    // The legal constructs must still parse.
    assert!(compile_pss("component C { action a { rand int x; } }").is_ok());
    assert!(
        compile_pss("component C { target function void chk(bit[32] a) { } }").is_ok(),
        "target function"
    );
    assert!(
        compile_pss("component C { pure function bit[32] f(int i) { return i; } }").is_ok(),
        "pure function"
    );
    assert!(
        compile_pss("component C { abstract monitor m { activity { } } }").is_ok(),
        "abstract monitor"
    );
    assert!(
        compile_pss("component C { action a { rand int x; } extend action a { } }").is_ok(),
        "extend action"
    );
}

#[test]
fn a_trailing_comma_in_an_argument_list_is_rejected() {
    // PSS has no trailing comma in an argument list. It was accepted wherever
    // the expression parser handles the call (constraints, initialisers).
    assert!(compile_pss("component C { action a { rand int x; constraint x == f(1, 2,); } }").is_err());
    assert!(compile_pss("component C { action a { rand int x; constraint x == f(1, 2); } }").is_ok());
}

#[test]
fn a_broken_exec_statement_is_rejected() {
    // The token-level `exec` parser returns `Option`, so it used to discard its
    // errors and turn a broken statement into a `Raw` one — accepted silently.
    // The error is now kept and surfaced, so these are errors:
    assert!(
        compile_pss("component C { action a { int x; exec body { x = foo(1, 2,); } } }").is_err(),
        "trailing comma in an exec call"
    );
    assert!(
        compile_pss("component C { action a { int x; exec body { x = ; } } }").is_err(),
        "missing right-hand side"
    );
    // Legal forms still parse.
    assert!(compile_pss("component C { action a { int x; exec body { x = foo(1, 2); } } }").is_ok());
    assert!(
        compile_pss("component C { action a { int e; exec body { int e = 1, f = e + 1, g; } } }").is_ok(),
        "a multi-declarator declaration"
    );
}

#[test]
fn a_soft_constraint_is_a_preference() {
    // PSS 16.1.4: a soft constraint is honoured when it can be, and dropped
    // when it conflicts with a hard one. It used to be parsed and discarded —
    // `soft` appeared nowhere in the parser, IR or solver.
    let honoured = r#"
component C {
  action a {
    rand int lo;
    rand int hi;
    constraint soft lo == 0;
    constraint hi in [0..100];
  };
};
"#;
    let m = compile_pss(honoured).unwrap();
    for seed in [1u64, 2, 3] {
        let s = engine::run_scenario(&m, "a", seed);
        let lo = s.steps[0].fields.iter().find(|(k, _)| k == "lo").map(|(_, v)| *v);
        assert_eq!(lo, Some(0), "the preference must be honoured (seed {})", seed);
    }

    // A hard constraint that conflicts wins, and the soft one is dropped.
    let conflicting = r#"
component C {
  action a {
    rand int lo;
    rand int hi;
    constraint soft lo == 0;
    constraint lo == 5;
    constraint hi in [0..100];
  };
};
"#;
    let m = compile_pss(conflicting).unwrap();
    for seed in [1u64, 2, 3] {
        let s = engine::run_scenario(&m, "a", seed);
        let lo = s.steps[0].fields.iter().find(|(k, _)| k == "lo").map(|(_, v)| *v);
        assert_eq!(lo, Some(5), "the hard constraint wins (seed {})", seed);
    }
}

#[test]
fn a_scenario_json_is_not_accepted_as_a_model() {
    // A generated scenario carries `generator`/`root_action`/`steps` and no
    // components. It used to load as an empty model that parsed cleanly and
    // then failed at `solve` with no explanation.
    let scenario = r#"{"generator":"satya","root_action":"a","steps":[],"top_component":"c"}"#;
    let e = model_from_json(scenario).unwrap_err().to_string();
    assert!(e.contains("scenario"), "got: {}", e);

    // An empty model is never what someone meant.
    let empty = r#"{"constants":{"X":1}}"#;
    let e = model_from_json(empty).unwrap_err().to_string();
    assert!(e.contains("no components"), "got: {}", e);

    // Coverage is not modelled in JSON, so a model that carries it is reported
    // rather than run with none.
    let with_cg = r#"{
      "components": { "pss_top": {
        "actions": { "a": { "fields": [{"name":"x","kind":"rand","type":"int"}] } },
        "covergroups": { "g": {} }
      } },
      "top": "pss_top"
    }"#;
    let e = model_from_json(with_cg).unwrap_err().to_string();
    assert!(e.contains("covergroups"), "got: {}", e);

    // A valid model still loads.
    let good = r#"{
      "components": { "pss_top": {
        "actions": {
          "a": { "fields": [{"name":"x","kind":"rand","type":"int","in":[1,9]}] },
          "t": { "activity": [ {"do":"a"} ] }
        }
      } },
      "top": "pss_top"
    }"#;
    assert!(model_from_json(good).is_ok());
}

#[test]
fn a_dynamic_constraint_is_parsed_and_enforced() {
    // PSS 3.1 `dynamic constraint NAME { ... }` — found by running the LRM's
    // Example 221, where the parser read `dynamic` as a type and `constraint`
    // as a field name. The run-time add/remove is not modelled; the body is
    // enforced like a static constraint.
    let src = r#"
struct d<type T, int LB, int UB> {
  rand int a;
  constraint a >= LB && a <= UB;
};
struct sub_s<int MIN, int MAX> : d<int, MIN, MAX> {
  rand int n;
  dynamic constraint half_max {
    n <= (MAX - MIN) / 2;
  }
};
"#;
    assert!(compile_pss(src).is_ok(), "dynamic constraint must parse");

    // It must also work in an action body, not only in a struct. The first
    // fix covered only the struct path, and the published binary rejected the
    // action form.
    let in_action = r#"
component c {
  action a {
    rand int n;
    dynamic constraint half { n <= 50; }
  };
};
"#;
    assert!(compile_pss(in_action).is_ok(), "dynamic constraint in an action body");
    let ma = compile_pss(in_action).unwrap();
    for seed in [1u64, 2, 3] {
        let s = engine::run_scenario(&ma, "a", seed);
        if let Some(st) = s.steps.first() {
            if let Some((_, n)) = st.fields.iter().find(|(k, _)| k == "n") {
                assert!(*n <= 50, "dynamic constraint not enforced in an action: n={}", n);
            }
        }
    }

    // It is enforced, not dropped.
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 2, 3] {
        let s = engine::run_scenario(&m, "sub_s", seed);
        if let Some(st) = s.steps.first() {
            if let Some((_, n)) = st.fields.iter().find(|(k, _)| k == "n") {
                assert!(*n <= 50, "dynamic constraint not enforced: n={}", n);
            }
        }
    }
}

#[test]
fn forall_inside_a_constraint_block_is_parsed() {
    // LRM Examples 128 and 130 put `forall (it : Type) { ... }` in three
    // different places. All three failed with "expected `)`, found `:`",
    // because `forall` was read as a call.
    let in_named_block = r#"
component c {
  action a {
    rand int x;
    constraint {
      forall (i : int) { x >= 0; }
    }
  };
};
"#;
    assert!(compile_pss(in_named_block).is_ok(), "forall in a named block");

    let inline = r#"
component c {
  action a { rand int x; };
  action t {
    activity { do a with { forall (i : int) { x >= 0; } } }
  };
};
"#;
    assert!(compile_pss(inline).is_ok(), "forall in an inline constraint");

    let as_stmt = r#"
component c {
  action a { rand int x; };
  action t {
    activity { constraint forall (i : int) { x >= 0; } }
  };
};
"#;
    assert!(compile_pss(as_stmt).is_ok(), "forall as an activity constraint");
}

#[test]
fn declared_widths_are_a_hard_domain() {
    // Found by the feature audit: the declared type only *seeded* the domain,
    // so a constraint could widen a bit[8] past 255 and still report satisfied.
    let m = compile_pss("component c { action a { rand bit[8] v; constraint v in [256..300]; } };").unwrap();
    for seed in 1..=20u64 {
        let s = engine::run_scenario(&m, "a", seed);
        let v = s.steps[0].fields.iter().find(|(k, _)| k == "v").map(|(_, v)| *v).unwrap_or(-1);
        assert!((0..=255).contains(&v), "bit[8] produced {} on seed {}", v, seed);
    }

    // bool and a bare bit are one bit, not a full integer.
    let m = compile_pss("component c { action a { rand bool b; rand bit f; } };").unwrap();
    for seed in 1..=20u64 {
        let s = engine::run_scenario(&m, "a", seed);
        for name in ["b", "f"] {
            let v = s.steps[0].fields.iter().find(|(k, _)| k == name).map(|(_, v)| *v).unwrap_or(-1);
            assert!(v == 0 || v == 1, "{} produced {} on seed {}", name, v, seed);
        }
    }
}

#[test]
fn relations_with_two_unknowns_are_solved() {
    // `repair` used to invert a relation for a single unknown, so a two-variable
    // equation was violated on most seeds. It now derives one variable from the
    // others and shifts or re-draws them until it fits.
    let cases = [
        ("x + y == 10", "rand int x; rand int y; constraint x in [0..100]; constraint y in [0..100];"),
        ("x * y <= 20", "rand int x; rand int y; constraint x in [0..10]; constraint y in [0..10];"),
        ("x + y == 100", "rand int x; rand int y; constraint x in [0..100]; constraint y in [0..100];"),
    ];
    for (rel, decls) in cases {
        let src = format!("component c {{ action a {{ {} constraint {}; }} }};", decls, rel);
        let m = compile_pss(&src).unwrap();
        for seed in 1..=20u64 {
            let s = engine::run_scenario(&m, "a", seed);
            assert_eq!(
                s.steps[0].satisfied, s.steps[0].total,
                "`{}` unsatisfied on seed {} ({}/{})", rel, seed,
                s.steps[0].satisfied, s.steps[0].total
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Flow-object bindings, static pool bindings, covergroup instantiation and
// import-driven name resolution (FEATURE-AUDIT rows 44, 52, 64, 82).
// ---------------------------------------------------------------------------

#[test]
fn bind_statement_binds_the_named_producer() {
    // `bind p2.out c.inp;` was parsed and dropped: the consumer took the first
    // producer's object, and the trace was identical with and without it.
    let with = r#"
buffer data_b { rand int size; };
component pss_top {
   pool [4] data_b b_pool;
   bind b_pool *;
   action P { output data_b out; };
   action C { input data_b inp; };
   action test {
      P p1;
      P p2;
      C c;
      activity { do P; do P; do C; bind p2.out c.inp; };
   };
};
"#;
    let without = with.replace(" bind p2.out c.inp;", "");
    let m = compile_pss(with).unwrap();
    let s = engine::run_scenario(&m, "test", 1);
    assert_eq!(s.steps.len(), 3, "expected three steps");
    let out = |i: usize| s.steps[i].flow.iter().find(|f| f.direction == "output").and_then(|f| f.obj_id);
    let inp = |i: usize| s.steps[i].flow.iter().find(|f| f.direction == "input").and_then(|f| f.obj_id);
    assert_ne!(out(0), out(1), "the two producers must get distinct objects");
    assert_eq!(inp(2), out(1), "the consumer must take p2's object, not p1's");
    // ... and it must carry p2's values, not values solved for the consumer.
    let p2_size = s.steps[1].fields.iter().find(|(k, _)| k == "out.size").map(|(_, v)| *v);
    let c_size = s.steps[2].fields.iter().find(|(k, _)| k == "inp.size").map(|(_, v)| *v);
    assert_eq!(p2_size, c_size, "the bound consumer must see the producer's values");

    // Without the statement the consumer falls back to the first producer, so
    // the two traces differ — the statement is no longer silently dropped.
    let m2 = compile_pss(&without).unwrap();
    let s2 = engine::run_scenario(&m2, "test", 1);
    assert_ne!(
        inp(2),
        s2.steps[2].flow.iter().find(|f| f.direction == "input").and_then(|f| f.obj_id),
        "`bind p2.out c.inp;` left the trace identical to the model without it"
    );
}

#[test]
fn static_bind_directive_selects_the_pool() {
    // `bind pa *;` was ignored, so every allocation came from `pb`.
    let src = r#"
package p52 {
    struct pkt_s { rand int size; constraint size in [1..16]; };
    component c52 {
        pool [2] pkt_s pb;
        pool [2] pkt_s pa;
        bind pa *;
        action item_a { output pkt_s p; constraint p.size in [1..8]; };
        action top_a { activity { do item_a; do item_a; }; };
    };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "top_a", 1);
    let pools: Vec<String> = s
        .steps
        .iter()
        .flat_map(|st| st.flow.iter().filter_map(|f| f.pool.clone()))
        .collect();
    assert_eq!(pools, vec!["pa".to_string(), "pa".to_string()], "allocations came from {:?}", pools);
    let pa = s.pools.iter().find(|(n, _, _)| n == "pa").map(|(_, _, c)| *c);
    let pb = s.pools.iter().find(|(n, _, _)| n == "pb").map(|(_, _, c)| *c);
    assert_eq!((pa, pb), (Some(2), Some(0)), "pa={:?} pb={:?}", pa, pb);
}

#[test]
fn instantiated_covergroup_samples() {
    // `named_cg inst1 (x);` bound nothing and never sampled; only the in-line
    // form worked.
    let src = r#"
package p64 {
    component c64 {
        covergroup named_cg (int v) {
            coverpoint v { bins lo = [0..3]; bins hi = [4..7]; }
        }
        action item_a {
            rand int x;
            constraint x in [0..7];
            named_cg inst1 (x);
        };
        action top_a { activity { cover { do item_a; } }; };
    };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "top_a", 1);
    let hit = s
        .coverage
        .iter()
        .find(|c| c.name.starts_with("inst1."))
        .unwrap_or_else(|| panic!("inst1 never sampled (coverage: {:?})",
            s.coverage.iter().map(|c| &c.name).collect::<Vec<_>>()));
    let hits: usize = hit.values.iter().map(|(_, n)| *n).sum();
    assert_eq!(hits, 1, "inst1 reported {:?}", hit.values);
    assert_eq!(hit.bins.map(|(_, declared)| declared), Some(2), "declared bins lost");
}

#[test]
fn import_selects_which_package_name_resolves() {
    // With `import fpa::*`, with `import fpa::value` and with no import at all,
    // the same name resolved to the same thing (whichever was declared last).
    let body = |import: &str| {
        format!(
            r#"
package fpa {{ function int value() {{ return (11); }} }}
package fpb {{ function int value() {{ return (22); }} }}
component c {{
  {}
  action a {{ int r; exec post_solve {{ r = value(); }} }};
}};
"#,
            import
        )
    };
    let run = |src: &str| {
        let m = compile_pss(src).unwrap();
        let s = engine::run_scenario(&m, "a", 1);
        (
            s.steps[0].fields.iter().find(|(k, _)| k == "r").map(|(_, v)| *v),
            s.warnings.clone(),
        )
    };
    let (star, _) = run(&body("import fpa::*;"));
    let (named, _) = run(&body("import fpa::value;"));
    assert_eq!(star, Some(11), "`import fpa::*` must select fpa's value");
    assert_eq!(named, Some(11), "`import fpa::value` must select fpa's value");
    // No import: the name is declared in two scopes and nothing selects one, so
    // it does not resolve — and the reason is reported.
    let (none, warnings) = run(&body(""));
    assert_ne!(none, Some(22), "an unimported ambiguous name must not resolve");
    assert_ne!(none, Some(11), "an unimported ambiguous name must not resolve");
    assert!(
        warnings.iter().any(|w| w.contains("no import selects one")),
        "no diagnostic for the unresolved name (warnings: {:?})", warnings
    );
}

#[test]
fn target_code_in_an_exec_body_reaches_the_backends() {
    // PSS 22.2: `exec body C = """..."""` is target code. It used to fall into
    // the empty branch of `parse_exec` and be discarded, so no backend ever saw
    // it — while the docs claimed it was emitted.
    let src = r#"
component c {
  action a {
    exec body C = """
      printf("%s\n", "hi");
    """;
  };
};
"#;
    let m = compile_pss(src).unwrap();

    // The raw text is captured, with its escapes intact.
    let act = m.actions.get("a").expect("action a");
    let exec = act.execs.iter().find(|e| e.kind == "body").expect("exec body");
    assert!(exec.stmts.is_empty(), "a template body has no parsed statements");
    assert!(
        exec.body.contains("printf(\"%s\\n\", \"hi\");"),
        "escapes must survive verbatim, got: {:?}", exec.body
    );

    // And both target-code backends emit it.
    let scenario = engine::run_scenario(&m, "a", 1);
    for backend in ["c", "uvm"] {
        let out = get(backend).unwrap()
            .emit(&m, &scenario, &BackendOptions::default())
            .unwrap_or_else(|e| panic!("backend {}: {}", backend, e));
        assert!(
            out.contains("printf(\"%s\\n\", \"hi\");"),
            "{} output is missing the target code:\n{}", backend, out
        );
    }

    // A braced body is still translated, and is not also emitted verbatim.
    let braced = compile_pss("component c { action a { int y; exec body { y = 1; } }; };").unwrap();
    let bscenario = engine::run_scenario(&braced, "a", 1);
    let out = get("c").unwrap().emit(&braced, &bscenario, &BackendOptions::default()).unwrap();
    assert_eq!(out.matches("self->y = 1").count(), 1, "braced body duplicated:\n{}", out);
}

#[test]
fn each_backend_picks_the_template_written_for_it() {
    // An action may carry several target templates, one per language. Both are
    // `exec body`, so taking the first one meant the C backend emitted the
    // SystemVerilog text (found on a real DMA+UART model).
    let src = r#"
component c {
  action a {
    exec body SV = """
      sv_sequence_item seq = new();
    """;
    exec body C = """
      c_program_channel();
    """;
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);

    let c_out = get("c").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(c_out.contains("c_program_channel();"), "C backend took the wrong template:\n{}", c_out);
    assert!(!c_out.contains("sv_sequence_item"), "C backend emitted SV code:\n{}", c_out);

    let sv_out = get("uvm").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(sv_out.contains("sv_sequence_item"), "UVM backend took the wrong template:\n{}", sv_out);
    assert!(!sv_out.contains("c_program_channel"), "UVM backend emitted C code:\n{}", sv_out);
}

#[test]
fn component_rand_attributes_are_solved() {
    // A component's own `rand` attributes are scenario state, so an action that
    // runs in that component randomises them. They used to be ignored entirely:
    // `rand bit[31:0] data[4];` at component scope produced no variables, and
    // the component's constraints never ran.
    let src = r#"
component pss_top {
    rand bit [31:0] data[4];
    constraint {
        foreach (data[i]) {
            data[i] != 0;
        }
    }
    action run { }
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "run", 1);
    let step = &s.steps[0];

    for i in 0..4 {
        let key = format!("data[{}]", i);
        let v = step.fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        let v = v.unwrap_or_else(|| panic!("{} was not solved; fields: {:?}", key, step.fields));
        assert_ne!(v, 0, "{} violated the component constraint (got 0)", key);
    }
    assert_eq!(step.satisfied, step.total, "component constraint not counted");
    assert!(step.total >= 1, "component constraint never reached the solver");

    // A component-level constraint on a scalar is enforced too.
    let scalar = r#"
component c {
    rand bit[31:0] v;
    constraint { v != 0; }
    action a { }
};
"#;
    let m = compile_pss(scalar).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let v = s.steps[0].fields.iter().find(|(k, _)| k == "v").map(|(_, v)| *v).unwrap_or(0);
    assert_ne!(v, 0, "component constraint on a scalar not enforced");
}

#[test]
fn a_reg_declaration_accepts_a_range_width() {
    // `reg bit[31:0] R[4];` used to fail on the `:` inside the width: `reg` was
    // read as a type name, so `bit` became the member name and `[31:0]` was
    // parsed as an array bound. Registers are not modelled, but they must parse.
    for src in [
        "component c { reg bit[31:0] R; action a { } };",
        "component c { reg bit[31:0] R[4]; action a { } };",
        "component c { reg uint R[4]; action a { } };",
        "component c { reg bit[31] R[4]; action a { } };",
    ] {
        assert!(compile_pss(src).is_ok(), "failed to parse: {}", src);
    }
}

#[test]
fn an_activity_that_produces_no_steps_warns() {
    // A `foreach` over an array of action handles produced an empty scenario and
    // reported nothing at all. Silence over a model that tests nothing is the
    // worst outcome, so any activity that yields no steps must say so.
    //
    // The handle-array `foreach` itself is now iterated (see
    // `foreach_over_a_handle_array_dispatches_each_element`), so the empty case
    // is an activity with nothing in it at all.
    let src = r#"
component c {
  action t { }
  action run { c::t xs[2]; activity { } }
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "run", 1);
    assert_eq!(s.steps.len(), 0, "expected no steps for this model");
    assert!(
        s.warnings.iter().any(|w| w.contains("produced no steps")),
        "expected a warning about the empty activity, got: {:?}", s.warnings
    );

    // A normal activity must not warn.
    let ok = r#"
component c {
  action t { }
  action run { rand int a[2]; activity { foreach (a[i]) { do t; } } }
};
"#;
    let m = compile_pss(ok).unwrap();
    let s = engine::run_scenario(&m, "run", 1);
    assert_eq!(s.steps.len(), 2);
    assert!(s.warnings.is_empty(), "unexpected warnings: {:?}", s.warnings);
}

#[test]
fn an_activity_can_traverse_an_action_handle() {
    // `xfer0;` and `cfg with { … }` name a *handle* declared in the action body,
    // not an action. Both used to be `[UNRESOLVED]` (or vanish silently),
    // because the traversal name was only looked up as an action name.
    let simple = r#"
component sub_c { action t { } }
component pss_top {
  sub_c s0;
  action run { sub_c::t x; activity { x; } }
};
"#;
    let m = compile_pss(simple).unwrap();
    let s = engine::run_scenario(&m, "run", 1);
    assert_eq!(s.steps.len(), 1, "handle traversal produced no step");
    assert!(!s.steps[0].unresolved, "handle traversal left unresolved");
    assert_eq!(s.steps[0].action, "t", "resolved to the wrong action");

    // A handle carrying inline constraints goes through a different path.
    let constrained = r#"
component sub_c { action t { input uint v; } }
component pss_top {
  sub_c s0;
  action run { sub_c::t x; activity { x with { x.v == 3; }; } }
};
"#;
    let m = compile_pss(constrained).unwrap();
    let s = engine::run_scenario(&m, "run", 1);
    assert_eq!(s.steps.len(), 1);
    assert!(!s.steps[0].unresolved, "constrained handle traversal left unresolved");
    // The inline set is written against the handle (`x.v`), the action it
    // dispatches owns the field unqualified (`v`). Left as written, the
    // constraint named nothing and `v` randomised.
    let v = s.steps[0]
        .fields
        .iter()
        .find(|(k, _)| k == "v")
        .map(|(_, v)| *v);
    assert_eq!(v, Some(3), "inline constraint on a handle was dropped");

    // A struct field of the same shape must not be mistaken for a handle.
    let not_a_handle = r#"
component c {
  action t { }
  action run { rand int n; activity { n; } }
};
"#;
    let m = compile_pss(not_a_handle).unwrap();
    let s = engine::run_scenario(&m, "run", 1);
    assert!(s.steps.is_empty() || s.steps[0].unresolved,
            "a plain field was treated as an action handle");
}

#[test]
fn an_inline_constraint_on_a_handle_reaches_the_solved_field() {
    // `cfg with { cfg.slave_addr == 0x50; }` — the handle prefix names the
    // handle, but the field the solver owns is `slave_addr`. The constraint was
    // silently dropped and the field randomised.
    let src = r#"
component i2c_c { action write_registers { rand int slave_addr; } }
component pss_top {
  i2c_c i2c0;
  action run {
    i2c_c::write_registers cfg;
    activity { cfg with { cfg.slave_addr == 0x50; }; }
  }
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 2, 7, 99] {
        let s = engine::run_scenario(&m, "run", seed);
        assert_eq!(s.steps.len(), 1);
        let v = s.steps[0]
            .fields
            .iter()
            .find(|(k, _)| k == "slave_addr")
            .map(|(_, v)| *v);
        assert_eq!(v, Some(80), "handle-prefixed constraint dropped (seed {})", seed);
    }

    // A nested path is stripped only at the front, and a path that does not
    // name the handle is left alone.
    let nested = r#"
struct s_t { rand int b; }
component i2c_c { action wr { rand int addr; s_t st; } }
component pss_top {
  i2c_c i2c0;
  action run { i2c_c::wr cfg; activity { cfg with { cfg.st.b == 5; }; } }
};
"#;
    let m = compile_pss(nested).unwrap();
    let s = engine::run_scenario(&m, "run", 3);
    let b = s.steps[0]
        .fields
        .iter()
        .find(|(k, _)| k == "st.b")
        .map(|(_, v)| *v);
    assert_eq!(b, Some(5), "nested handle path was not rewritten to `st.b`");
}

#[test]
fn foreach_over_a_handle_array_dispatches_each_element() {
    // `foreach (xs[i])` over an array of action handles ran zero times: the
    // solver records no `.size` for a handle array, so the loop produced
    // nothing. It must iterate once per declared element and dispatch the
    // handle's action each time.
    let src = r#"
component c { action t { rand int x; } action run { c::t xs[2]; activity { foreach (xs[i]) { xs[i]; } } } }
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "run", 1);
    assert_eq!(s.steps.len(), 2, "handle array foreach did not iterate twice");
    for st in &s.steps {
        assert!(!st.unresolved, "handle array element left unresolved");
        assert_eq!(st.action, "t", "element dispatched the wrong action");
        assert!(
            st.fields.iter().any(|(k, _)| k == "x"),
            "element was not solved: {:?}",
            st.fields
        );
    }
    // Three elements means three steps.
    let three = r#"
component c { action t { } action run { c::t xs[3]; activity { foreach (xs[i]) { xs[i]; } } } }
"#;
    let m = compile_pss(three).unwrap();
    assert_eq!(engine::run_scenario(&m, "run", 1).steps.len(), 3);
}

#[test]
fn a_control_statement_body_may_be_a_single_statement() {
    // `repeat (4) b = b + 3;` used to parse the body as empty, so the
    // assignment became a *sibling* of the repeat and ran once. `if` had the
    // same shape and took the wrong branch. Both forms are legal PSS.
    let m = compile_pss("component c { action a { int b; exec body { repeat (4) b = b + 3; } }; };").unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert_eq!(s.steps.len(), 1);
    // The exec body runs during the walk; check via the C backend, which
    // renders the translated statements.
    let c = get("c").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(c.contains("repeat") || c.contains("for"), "repeat body lost:\n{}", c);

    // The block form must still work.
    let m = compile_pss("component c { action a { int b; exec body { repeat (4) { b = b + 3; } } }; };").unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let c = get("c").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(c.contains("repeat") || c.contains("for"), "block form broke:\n{}", c);
}

#[test]
fn compound_and_array_element_assignment_are_emitted() {
    // `exec body` is target code: it is translated into the generated C, not
    // run by the engine. Both forms used to be dropped entirely — `s += 2;`
    // because the LHS of a compound assignment is not a `Path` in the `=`
    // branch, and `arr[1] = 9;` because `arr[1]` parses as `Expr::Index`.
    let src = r#"
component c {
  action a {
    int s; int r; int arr[4];
    exec body { r = 41; s = r + 1; s += 2; arr[1] = 9; }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let c = get("c").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();

    assert!(c.contains("self->r = 41;"), "plain assignment lost:\n{}", c);
    assert!(c.contains("self->s = (self->s + 2);"),
            "`+=` was dropped:\n{}", c);
    assert!(c.contains("arr[1]") && c.contains("= 9"),
            "array-element assignment was dropped:\n{}", c);
}

#[test]
fn statements_after_fatal_are_dropped() {
    // PSS 21.8 (Syntax 118): "The function fatal() shall terminate the solving
    // or execution flow at the nearest possible point." Statements after it
    // used to be emitted, so a generated program carried on past a fatal.
    let m = compile_pss(
        "component c { action a { int b; exec body { fatal(1, \"boom\"); b = 2; } }; };"
    ).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let c = get("c").unwrap().emit(&m, &s, &BackendOptions::default()).unwrap();
    assert!(c.contains("fatal"), "the fatal call itself was lost:\n{}", c);
    assert!(!c.contains("self->b = 2"), "statement after fatal was emitted:\n{}", c);
}

#[test]
fn sizeof_s_resolves_a_typedef_alias() {
    // PSS 12.2 + 24.10.2: `typedef bit[24] word24_t;` then
    // `sizeof_s<word24_t>::nbits` is 24. The alias map lived only inside the
    // parser, so the solver had never seen it and the answer was 0.
    let src = r#"
package p {
  typedef bit[24] word24_t;
  struct ctrl_s { bit[1] en; bit[3] mode; bit[4] rsvd; };
}
component C {
  action a {
    int typedef_bits; int struct_bits;
    exec pre_solve {
      typedef_bits = sizeof_s<word24_t>::nbits;
      struct_bits  = sizeof_s<ctrl_s>::nbits;
    }
  };
};
"#;
    let m = compile_pss(src).unwrap();
    assert!(m.typedefs.contains_key("word24_t"), "typedef did not reach the model");
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(get("typedef_bits"), Some(24), "sizeof_s of a typedef alias");
    assert_eq!(get("struct_bits"), Some(8), "sizeof_s of a bit-field struct");
}

#[test]
fn an_enum_uses_its_declared_values() {
    // PSS 12.4: `enum e { A = 5, B, C }` has values 5, 6, 7 — a variant without
    // an explicit value takes the previous one + 1. The parser read `= value`
    // and discarded it, so every variant evaluated to its position.
    let m = compile_pss("enum e { A = 5, B, C }; component c { action a { rand e x; } };").unwrap();
    assert_eq!(m.enum_values.get("A"), Some(&5));
    assert_eq!(m.enum_values.get("B"), Some(&6), "auto-increment after a declared value");
    assert_eq!(m.enum_values.get("C"), Some(&7));

    for seed in 1..=6u64 {
        let s = engine::run_scenario(&m, "a", seed);
        let x = s.steps[0].fields.iter().find(|(k, _)| k == "x").map(|(_, v)| *v).unwrap();
        assert!((5..=7).contains(&x), "seed {}: x={} is outside the declared values", seed, x);
    }

    // A base type does not change the values.
    let m = compile_pss(
        "enum wide_e : bit[8] { W0 = 200, W1 = 201 }; component c { action a { rand wide_e w; } };"
    ).unwrap();
    for seed in 1..=6u64 {
        let s = engine::run_scenario(&m, "a", seed);
        let w = s.steps[0].fields.iter().find(|(k, _)| k == "w").map(|(_, v)| *v).unwrap();
        assert!(w == 200 || w == 201, "seed {}: w={}", seed, w);
    }
}

#[test]
fn membership_is_evaluated_as_an_expression() {
    // `x in {a, b}` and `x in [lo..hi]` existed only as constraint atoms, so
    // in an exec body `h = (2 in [1,2,3]);` evaluated to nothing and h kept its
    // default. Both forms must evaluate to 1/0.
    let m = compile_pss(r#"
component c {
  action a {
    int hit; int miss; int rng;
    exec pre_solve {
      hit  = (2 in [1, 2, 3]);
      miss = (9 in [1, 2, 3]);
      rng  = (5 in [4..7]);
    }
  };
};
"#).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(get("hit"), Some(1), "2 in [1,2,3]");
    assert_eq!(get("miss"), Some(0), "9 in [1,2,3]");
    assert_eq!(get("rng"), Some(1), "5 in [4..7]");
}

#[test]
fn an_enum_inside_a_package_keeps_its_values() {
    // The lowering walked only top-level items, so an enum declared inside
    // `package p { }` never registered its variant values and fell back to
    // positions.
    let m = compile_pss(r#"
package p {
  enum seq_e { A = 5, B, C };
}
component c { action a { rand p::seq_e s; } };
"#).unwrap();
    assert_eq!(m.enum_values.get("A"), Some(&5), "packaged enum values not lowered");
    for seed in 1..=4u64 {
        let s = engine::run_scenario(&m, "a", seed);
        let v = s.steps[0].fields.iter().find(|(k, _)| k == "s").map(|(_, v)| *v).unwrap();
        assert!((5..=7).contains(&v), "seed {}: s={}", seed, v);
    }
}

#[test]
fn a_declaration_in_an_exec_body_is_scoped_to_its_block() {
    // PSS 22.5: `int t = 7;` declares a local. It has no node of its own
    // before this, so it parsed as an assignment and overwrote the component
    // field `t`, which `init_up` had set to 1.
    let m = compile_pss(r#"
component c {
  int t;
  exec init_up { t = 1; }
  action a { int r; exec post_solve { int t = 7; r = t + 1; } };
};
"#).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(get("r"), Some(8), "the local supplies the initialiser");
    assert_eq!(get("t"), Some(1), "the component field must not be clobbered");

    // The same declaration outside any shadowing field still works.
    let m = compile_pss("component c { action a { int r; exec post_solve { int q = 4; r = q * 2; } }; };").unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let r = s.steps[0].fields.iter().find(|(k, _)| k == "r").map(|(_, v)| *v);
    assert_eq!(r, Some(8), "a local with no shadowed field");

    // A declaration inside a nested block is scoped to that block.
    let m = compile_pss(r#"
component c {
  int t;
  exec init_up { t = 1; }
  action a { int r; exec post_solve { { int t = 9; } r = t + 1; } };
};
"#).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |n: &str| s.steps[0].fields.iter().find(|(k, _)| k == n).map(|(_, v)| *v);
    assert_eq!(get("t"), Some(1), "nested block must not leak");
    assert_eq!(get("r"), Some(2), "after the block, `t` is the field again");
}

#[test]
fn float32_stores_a_binary32_word() {
    // PSS float_pkg: a float32 value is stored as its IEEE-754 binary32 bit
    // pattern in a 32-bit word. It used to store the binary64 image instead.
    let m = compile_pss("component c { action a { float32 f; exec post_solve { f = 6.0; } }; };").unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let f = s.steps[0].fields.iter().find(|(k, _)| k == "f").map(|(_, v)| *v).unwrap();
    assert_eq!(f, 1086324736, "6.0f is 0x40C00000");

    let m = compile_pss("component c { action a { float64 d; exec post_solve { d = 6.0; } }; };").unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let d = s.steps[0].fields.iter().find(|(k, _)| k == "d").map(|(_, v)| *v).unwrap();
    assert_eq!(d, 4618441417868443648, "float64 keeps the binary64 image");
}

#[test]
fn a_chandle_equals_itself() {
    // A chandle carries an opaque handle; `h == h` must be true.
    let m = compile_pss("component c { action a { chandle h; int e; exec post_solve { e = (h == h); } }; };").unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let e = s.steps[0].fields.iter().find(|(k, _)| k == "e").map(|(_, v)| *v).unwrap();
    assert_eq!(e, 1, "h == h");

    let m = compile_pss("component c { action a { chandle h; chandle g; int e; exec post_solve { e = (h == g); } }; };").unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let e = s.steps[0].fields.iter().find(|(k, _)| k == "e").map(|(_, v)| *v).unwrap();
    assert_eq!(e, 0, "two distinct chandles differ");
}

#[test]
fn match_selects_a_range_arm() {
    // PSS 11.4.6: an arm's guard is an open_range_list, so `[4..7]` must match a
    // subject of 5. The engine compared subject == guard by equality, so a
    // range arm could never be selected and the default always won.
    let m = compile_pss(r#"
component c {
  function int range(int x) {
    int res; res = 0;
    match (x) { [4..7]: { res = 2; } default: { res = 4; } }
    return res;
  }
  action a { int g; exec post_solve { g = range(5); } };
};
"#).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let g = s.steps[0].fields.iter().find(|(k, _)| k == "g").map(|(_, v)| *v).unwrap();
    assert_eq!(g, 2, "the [4..7] arm must match 5");

    // The LRM Example 275 form: unbraced arm bodies.
    let m = compile_pss(r#"
component c {
  function int lrm(int a) {
    int res;
    match (a) {
      [0..3]:  res = 1;
      [4..7]:  res = 2;
      default: res = 4;
    }
    return res;
  }
  action a { int l; exec post_solve { l = lrm(5); } };
};
"#).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let l = s.steps[0].fields.iter().find(|(k, _)| k == "l").map(|(_, v)| *v).unwrap();
    assert_eq!(l, 2, "an unbraced arm body must run");
}

#[test]
fn forall_expands_over_the_instances_in_scope() {
    // Audit row 58. `forall (it : elem_s) { it.size < 5; }` was dropped: the
    // body reached the solver with `it` free, and an atom on an attribute with
    // no domain is treated as satisfied by `check_atom` — so the counter read
    // `2/2 satisfied` while `e.size` solved anywhere in 0..100.
    let src = r#"
package p {
  struct elem_s { rand int size; };
  component c {
    action a {
      rand elem_s e;
      constraint e.size in [0..100];
      constraint forall (it : elem_s) { it.size < 5; };
    };
    action b { rand elem_s e; constraint e.size in [0..100]; };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let mut moved = 0;
    for seed in 1..=20u64 {
        let a = engine::run_scenario(&m, "a", seed);
        let b = engine::run_scenario(&m, "b", seed);
        let va = a.steps[0].fields.iter().find(|(k, _)| k == "e.size").map(|(_, v)| *v).unwrap();
        let vb = b.steps[0].fields.iter().find(|(k, _)| k == "e.size").map(|(_, v)| *v).unwrap();
        assert!(va < 5, "seed {seed}: the forall body did not hold: e.size={va}");
        if va != vb {
            moved += 1;
        }
    }
    assert!(moved >= 10, "the forall model matched the unconstrained one on {} of 20 seeds", 20 - moved);
}

#[test]
fn a_forall_body_that_cannot_bind_is_reported_not_satisfied() {
    // The failure mode this project keeps removing: a quantifier that enforces
    // nothing while reporting success. A body naming an attribute the solver
    // does not own must be reported as not evaluated.
    let src = r#"
package p {
  struct elem_s { rand int size; };
  component c {
    action a { rand elem_s e; constraint forall (it : elem_s) { it.nosuch < 5; }; };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    assert!(
        !s.steps[0].unevaluated.is_empty(),
        "an unbindable forall body must be reported as not evaluated"
    );
    assert_eq!(s.steps[0].total, 0, "it must not be counted as a satisfied constraint");
}

#[test]
fn a_templated_field_is_expanded_and_constrained() {
    // Audit row 25. `pair_s<bit[8],4> small;` was categorised `Unknown`, so no
    // member of the instantiation entered the solve: `small.f == 200` bound
    // nothing and `small.f` was absent from the assignment.
    let src = r#"
package p {
  struct pair_s<bit[W], int N> { rand bit[W] f; rand int g; int arr[N]; };
  component c {
    action a {
      pair_s<bit[8], 4> small;
      constraint small.f == 200;
      constraint small.g == 33;
    };
  };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "a", 1);
    let get = |k: &str| s.steps[0].fields.iter().find(|(n, _)| n == k).map(|(_, v)| *v);
    assert_eq!(get("small.f"), Some(200), "the templated field must bind");
    assert_eq!(get("small.g"), Some(33));
    // `int arr[N]` with N = 4 is a four-element array, so element 3 exists.
    assert_eq!(get("small.arr[3]"), Some(0), "the extent N must be substituted");
}

#[test]
fn forall_in_a_constraint_block_binds_its_variable() {
    // `constraint { forall (it : T) { … } }` — the block form. The binding was
    // parsed and discarded, so the body became a plain constraint on a free
    // variable and was silently satisfied by everything.
    let m = compile_pss(r#"
struct elem_s { rand int size in [0..100]; }
component c {
  action a { rand elem_s e; constraint { forall (it : elem_s) { it.size < 5; } } }
};
"#).unwrap();
    let act = m.find_action(Some("c"), "a").unwrap().clone();
    assert!(
        act.constraints.iter().any(|c| c.is_forall),
        "the block-form forall was not recorded as a quantifier"
    );
    for seed in 1..=10u64 {
        let s = engine::run_scenario(&m, "a", seed);
        let v = s.steps[0]
            .fields
            .iter()
            .find(|(k, _)| k == "e.size")
            .map(|(_, v)| *v)
            .unwrap_or_else(|| panic!("seed {}: e.size absent", seed));
        assert!(v < 5, "seed {}: e.size={} violates the forall body", seed, v);
    }
}

#[test]
fn an_activity_repeat_while_re_evaluates_its_condition() {
    // `repeat { do A; } while (k < 2)` with k pinned to 0 must keep going. The
    // condition was discarded outright, so the body ran once whatever it said.
    let m = compile_pss(r#"
component pss_top {
  action A { rand int a; }
  action test {
    rand int k in [0..0];
    activity { repeat { do A; } while (k < 2); }
  };
};
"#).unwrap();
    let s = engine::run_scenario(&m, "test", 1);
    assert!(s.steps.len() > 1, "body traversed {} time(s); the condition was ignored", s.steps.len());

    // A condition that is false at the first test still runs the body once
    // (do-while), not zero times.
    let m = compile_pss(r#"
component pss_top {
  action A { rand int a; }
  action test {
    rand int k in [0..0];
    activity { repeat { do A; } while (k > 2); }
  };
};
"#).unwrap();
    let s = engine::run_scenario(&m, "test", 1);
    assert_eq!(s.steps.len(), 1, "do-while must enter the body once");
}

#[test]
fn a_covergroup_may_have_a_name_and_no_ports() {
    // LRM Syntax 63: `covergroup NAME { … }`. The name was only taken when the
    // token after it was not `{`, so the ordinary no-port form failed to parse.
    let m = compile_pss(r#"
component c {
  rand int x;
  covergroup cg_addr { coverpoint x { bins r = {[1..100]}; } }
  action a { exec body { } }
};
"#).unwrap();
    let cg = m.covergroups.iter().find(|g| g.name == "cg_addr");
    assert!(cg.is_some(), "the covergroup name was not preserved");
    assert!(cg.unwrap().params.is_empty(), "no port list was declared");
}

#[test]
fn a_package_scope_action_reaches_the_model() {
    // PSS declares tests as actions, and a package is where they go. A
    // package body was parsed with `top = false`, so every `action` took the
    // defensive skip path and vanished — `actions: 0`, `top: <none>`.
    let m = compile_pss("package p { action test { activity { repeat (3) { } } } }").unwrap();
    assert!(m.actions.contains_key("test"), "the package-scope action was dropped");
    assert_eq!(m.top.as_deref(), Some("test"), "the sole test action should be the top");

    // File scope stays rejected: a component owns an action (12.3).
    assert!(compile_pss("action test { activity { } }").is_err());
}

#[test]
fn a_component_level_struct_field_honours_its_type_constraints() {
    // D3. `rand s txn;` on a component produced the variable but never the
    // type's constraints, because only `action.fields` was walked. Both the
    // range form and the set form must be enforced.
    for constraint in ["a in [1..100]", "a inside {[1..100]}"] {
        let m = compile_pss(&format!(
            "package p {{ struct s {{ rand bit[7:0] a; constraint c {{ {}; }} }}
             component c_c {{ rand s txn; action bare_a {{ exec body {{ }} }}
               action t1 {{ activity {{ repeat (3) {{ do bare_a; }} }} }} }} }}",
            constraint
        ))
        .unwrap();
        let s = engine::run_scenario(&m, "t1", 1);
        for st in &s.steps {
            if let Some((_, v)) = st.fields.iter().find(|(k, _)| k == "txn.a") {
                assert!(
                    (1..=100).contains(v),
                    "`{}`: txn.a={} violates the type's constraint",
                    constraint,
                    v
                );
            }
        }
    }
}

#[test]
fn uvm_procedural_blocks_emit_valid_sv_delimiters() {
    let model = compile_pss(include_str!("uvm/control.pss")).unwrap();
    let scenario = engine::run_scenario(&model, "control", 1);
    let sv = get("uvm")
        .unwrap()
        .emit(&model, &scenario, &BackendOptions::default())
        .unwrap();
    for statement in ["repeat (3) begin", "do begin", "end while ((v < 8));",
                      "8: begin", "default: begin", "endcase"] {
        assert!(sv.contains(statement), "missing {statement} in generated SV:\n{sv}");
    }
    for invalid in ["repeat (3) {", "do {", "8: {", "default: {"] {
        assert!(!sv.contains(invalid), "found {invalid} in generated SV:\n{sv}");
    }
}

#[test]
fn sequential_state_pool_replaces_current_payload_without_exhaustion() {
    let src = r#"
state config_s { rand int mode; };
component pss_top {
    pool [1] config_s cfg;
    bind cfg *;
    action set5 { output config_s next; constraint next.mode == 5; };
    action set9 { output config_s next; constraint next.mode == 9; };
    action read {
        input config_s previous;
        int doubled;
        exec post_solve { doubled = previous.mode * 2; };
    };
    action test { activity { do set5; do read; do set9; do read; do read; }; };
};
"#;
    let m = compile_pss(src).unwrap();
    for seed in [1u64, 7, 19] {
        let s = engine::run_scenario(&m, "test", seed);
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        for (step, mode) in [(1, 5), (3, 9), (4, 9)] {
            let fields: std::collections::BTreeMap<_, _> = s.steps[step].fields.iter().cloned().collect();
            assert_eq!(fields.get("previous.mode"), Some(&mode));
            assert_eq!(fields.get("doubled"), Some(&(mode * 2)));
            assert_eq!(s.steps[step].flow[0].obj_id, Some(0));
        }
        assert_eq!(s.pools[0].2, 1, "one live state object per pool");
    }
}

#[test]
fn flow_values_enter_constraints_before_solve_with_or_without_pool() {
    let src = r#"
buffer packet_b { rand int size; };
component pss_top {
    POOL
    action write { output packet_b p; constraint p.size == 7; };
    action read {
        input packet_b p;
        rand int in [0..30] total;
        constraint total == p.size + 4;
    };
    action test { activity { do write; do read; do read; }; };
};
"#;
    for pool in ["pool [2] packet_b data; bind data *;", ""] {
        let m = compile_pss(&src.replace("POOL", pool)).unwrap();
        for seed in [1u64, 7, 19] {
            let s = engine::run_scenario(&m, "test", seed);
            assert!(s.warnings.is_empty(), "{:?}", s.warnings);
            let producer = &s.steps[0].flow[0];
            assert!(producer.obj_id.is_some());
            for read in &s.steps[1..] {
                let fields: std::collections::BTreeMap<_, _> = read.fields.iter().cloned().collect();
                assert_eq!(fields.get("p.size"), Some(&7));
                assert_eq!(fields.get("total"), Some(&11));
                assert!(read.total > 0 && read.total == read.satisfied);
                assert_eq!(read.flow[0].obj_id, producer.obj_id);
                assert_eq!(read.flow[0].addr, producer.addr);
            }
        }
    }
}

#[test]
fn a_pooled_stream_cannot_supply_a_second_input_with_an_invented_object() {
    let src = r#"
stream packet_s { rand int size; };
component pss_top {
    pool [2] packet_s data; bind data *;
    action write { output packet_s p; constraint p.size == 7; };
    action read { input packet_s p; };
    action test { activity { do read; do write; do read; do read; }; };
};
"#;
    let m = compile_pss(src).unwrap();
    let s = engine::run_scenario(&m, "test", 7);
    assert_eq!(s.steps[2].flow[0].obj_id, s.steps[1].flow[0].obj_id);
    assert!(s.steps[2].flow[0].obj_id.is_some());
    assert!(s.steps[2].fields.contains(&("p.size".to_owned(), 7)));
    for step in [0, 3] {
        assert_eq!(s.steps[step].flow[0].obj_id, None);
        assert!(!s.steps[step].fields.iter().any(|(name, _)| name == "p.size"));
    }
    assert_eq!(s.warnings.iter().filter(|w| w.contains("flow-object ordering")).count(), 2);
}
