//! Ordered, qualified compile-has regression cases.

use satya::compile_pss;

#[test]
fn qualified_compile_has_does_not_fall_back_to_another_packages_leaf() {
    let model = compile_pss(r#"
        package cfg { struct marker { }; };
        component d {
            compile if (compile has(cfg::marker) && !compile has(other::marker)) {
                action expected { };
            } else {
                action incorrect { };
            }
        };
    "#).unwrap();
    assert!(model.find_action(None, "expected").is_some());
    assert!(model.find_action(None, "incorrect").is_none());
}

#[test]
fn compile_has_sees_enabled_declarations_in_processing_order() {
    let model = compile_pss(r#"
        compile if (0) {
            struct disabled { };
            compile assert (0);
        } else {
            struct enabled { };
        }
        component d {
            compile if (compile has(disabled) || compile has(later) || !compile has(enabled)) {
                action incorrect { };
            } else {
                action expected { };
            }
        };
        struct later { };
        component e {
            compile if (compile has(later)) {
                action later_visible { };
            }
        };
    "#).unwrap();
    assert!(model.find_action(None, "expected").is_some());
    assert!(model.find_action(None, "later_visible").is_some());
    assert!(model.find_action(None, "incorrect").is_none());
}

#[test]
fn disabled_branches_still_require_valid_syntax() {
    let result = compile_pss(r#"
        compile if (0) {
            struct unspecified {
        }
    "#);
    assert!(result.is_err());
}
