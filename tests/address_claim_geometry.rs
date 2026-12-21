use satya::{compile_pss, engine};

fn field(step: &engine::Step, name: &str) -> Option<i64> {
    step.fields.iter().find(|(key, _)| key == name).map(|(_, value)| *value)
}

#[test]
fn claim_size_and_alignment_constrain_region_placement() {
    let model = compile_pss(r#"
component pss_top {
  transparent_addr_space_c<> mem;
  exec init_up { mem.addr = 0x1003; mem.size = 0x80; }
  action test {
    rand addr_claim_base_s first;
    rand transparent_addr_claim_s<> second;
    rand transparent_addr_claim_s<> third;
    constraint first.size == 8;
    constraint second.size == 16;
    constraint second.alignment == 16;
    constraint third.size in [4..7];
  };
};
"#).unwrap();
    for seed in 1..=20 {
        let result = engine::run_scenario(&model, "test", seed);
        let step = &result.steps[0];
        assert_eq!(field(step, "first.addr"), Some(0x1003));
        assert_eq!(field(step, "first.size"), Some(8));
        assert_eq!(field(step, "second.addr"), Some(0x1010));
        assert_eq!(field(step, "second.size"), Some(16));
        assert_eq!(field(step, "second.alignment"), Some(16));
        assert_eq!(field(step, "third.addr"), Some(0x1020));
        assert!(matches!(field(step, "third.size"), Some(4..=7)));
        assert_eq!(step.satisfied, step.total);
        assert!(step.unevaluated.is_empty(), "{:?}", step.unevaluated);
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    }
}

#[test]
fn nonallocatable_region_yields_handle_but_not_capacity() {
    let model = compile_pss(r#"
component pss_top {
  transparent_addr_space_c<> mem;
  transparent_addr_region_s<> mmio;
  addr_handle_t register_handle;
  exec init_up {
    mem.addr = 0x1000; mem.size = 16;
    mmio.addr = 0x2000; mmio.size = 1024;
    register_handle = mem.add_nonallocatable_region(mmio);
  }
  action test {
    int observed;
    rand transparent_addr_claim_s<> claim;
    exec pre_solve { observed = addr_value(register_handle); }
    constraint claim.size == 64;
  };
};
"#).unwrap();
    let result = engine::run_scenario(&model, "test", 7);
    let step = &result.steps[0];
    assert_eq!(field(step, "observed"), Some(0x2000));
    assert_eq!(field(step, "claim.addr"), None);
    assert!(result.warnings.iter().any(|w| w.contains("no region has enough free space")));
}

#[test]
fn invalid_alignment_is_not_allocated() {
    let model = compile_pss(r#"
component pss_top {
  transparent_addr_space_c<> mem;
  exec init_up { mem.addr = 0x2000; mem.size = 128; }
  action test {
    rand transparent_addr_claim_s<> claim;
    constraint claim.size == 8;
    constraint claim.alignment == 3;
  };
};
"#).unwrap();
    let result = engine::run_scenario(&model, "test", 1);
    let step = &result.steps[0];
    assert_eq!(field(step, "claim.addr"), None);
    assert!(step.unsatisfied.iter().any(|text| text.contains("claim.alignment")));
    assert!(result.warnings.iter().any(|message| message.contains("invalid size 8 or alignment 3")));
}
