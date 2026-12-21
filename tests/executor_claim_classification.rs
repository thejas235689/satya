use satya::{compile_pss, engine};

#[test]
fn executor_claims_do_not_enter_address_allocation_or_report_assignment() {
    let model = compile_pss(r#"
struct core_trait_s : executor_trait_s { rand int core; };
struct local_exec_s : executor_claim_s<core_trait_s> {};
component pss_top {
  executor_c<core_trait_s> e0;
  executor_c<core_trait_s> e1;
  executor_group_c<core_trait_s> eg;
  exec init_down {
    e0.trait.core = 0;
    e1.trait.core = 1;
    eg.add_executor(e0);
    eg.add_executor(e1);
  }
  action direct { rand executor_claim_s<core_trait_s> ec; constraint ec.trait.core == 1; };
  action derived { rand local_exec_s ec; };
};
"#).unwrap();
    for name in ["direct", "derived"] {
        let result = engine::run_scenario(&model, name, 7);
        assert!(result.steps.iter().flat_map(|step| &step.fields)
                .all(|(field, _)| field != "ec.addr" && field != "__claim.ec.region"));
        assert!(result.warnings.iter().any(|message| message.contains("executor selection not evaluated")));
        assert!(result.warnings.iter().all(|message| !message.contains("address claim")));
    }
}

#[test]
fn address_claims_still_use_address_allocation() {
    let model = compile_pss(r#"
component pss_top {
  contiguous_addr_space_c<addr_trait_s> mem;
  exec init_up { mem.addr = 0x1000; mem.size = 0x100; }
  action test {
    transparent_addr_claim_s<addr_trait_s> claim;
    constraint claim.size == 64;
  };
};
"#).unwrap();
    let result = engine::run_scenario(&model, "test", 7);
    assert!(result.steps[0].fields.iter().any(|(field, value)| field == "claim.addr" && *value == 0x1000));
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}
