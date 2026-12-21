use satya::{compile_pss, engine};

#[test]
fn resolves_inherited_fields_through_qualified_and_same_package_bases() {
    let model = compile_pss(
        r#"
        package unrelated {
            struct base_s { rand int unrelated_value; };
        };
        package family {
            struct base_s {
                rand bit[4] n;
                constraint n == 6;
            };
            struct intermediate_s : base_s {
                rand int inherited_second;
                constraint inherited_second == n + 3;
            };
        };
        package derived {
            struct leaf_s : family::intermediate_s {
                rand bit[2] own;
            };
            component pss_top {
                action a {
                    rand leaf_s value;
                    constraint value.own == 3;
                };
            };
        };
        "#,
    )
    .expect("legal data inheritance should lower");
    let typ = &model.types["derived::leaf_s"];
    assert_eq!(
        typ.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
        ["n", "inherited_second", "own"]
    );
    assert_eq!(typ.fields[0].bits, Some(4));

    for seed in 1..=8 {
        let scenario = engine::run_scenario(&model, "a", seed);
        let step = &scenario.steps[0];
        for (field, expected) in [("value.n", 6), ("value.inherited_second", 9), ("value.own", 3)] {
            let value = step.fields.iter().find(|(name, _)| name == field).map(|(_, v)| *v);
            assert_eq!(value, Some(expected), "{field}, seed {seed}");
        }
        assert_eq!(step.satisfied, step.total, "seed {seed}");
    }
}

#[test]
fn rejects_cycles_instead_of_using_a_partial_struct() {
    let result = compile_pss(
        r#"
        package example {
            struct A : B { int a; };
            struct B : A { int b; };
        };
        "#,
    );
    let err = result.expect_err("no finite field set exists for a cycle");
    assert!(err.message.contains("cyclic data type inheritance"));
}
