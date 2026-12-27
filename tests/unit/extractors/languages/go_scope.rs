use super::*;
use crate::extractors::languages::{LanguageId, parse_source};

#[test]
fn collects_go_fn_params_receiver_named_results_and_type_params() {
    let src = "package p\nfunc F[T any](url int, _ string) (strings error) { return nil }\nfunc (r *Svc) M(a, b int) {}\n";
    let tree = parse_source(LanguageId::Go, src).unwrap();
    let root = tree.root_node();
    let f_node = root.named_child(1).unwrap();
    let m_node = root.named_child(2).unwrap();

    let mut tps = HashSet::new();
    collect_go_type_param_names(f_node, src.as_bytes(), &mut tps);
    assert!(tps.contains("T"));

    let mut f_params = HashSet::new();
    collect_go_fn_body_param_names(f_node, src.as_bytes(), &mut f_params);
    assert!(f_params.contains("url"));
    assert!(f_params.contains("strings"));
    assert!(!f_params.contains("_"));

    let mut m_params = HashSet::new();
    collect_go_fn_body_param_names(m_node, src.as_bytes(), &mut m_params);
    assert!(m_params.contains("r"));
    assert!(m_params.contains("a"));
    assert!(m_params.contains("b"));
}

#[test]
fn go_grouped_type_and_var_declarations_shadow_iota_for_following() {
    let grouped_type = concat!(
        "package p\n",
        "func f() {\n",
        "    type (\n",
        "        iota int\n",
        "        y [1]iota\n",
        "    )\n",
        "    _ = iota(1)\n",
        "}\n",
    );
    let grouped_var = concat!(
        "package p\n",
        "func f() int {\n",
        "    var (\n",
        "        iota = 1\n",
        "        y = iota\n",
        "    )\n",
        "    return y\n",
        "}\n",
    );
    let unshadowed = "package p\nfunc f() int { return iota }\n";

    let t_type = parse_source(LanguageId::Go, grouped_type).unwrap();
    let t_var = parse_source(LanguageId::Go, grouped_var).unwrap();
    let t_unsh = parse_source(LanguageId::Go, unshadowed).unwrap();

    let cache = OnceCell::new();
    assert!(!contains_go_iota_with_cache(
        t_type.root_node(),
        t_type.root_node(),
        grouped_type.as_bytes(),
        &cache,
    ));
    let cache2 = OnceCell::new();
    assert!(!contains_go_iota_with_cache(
        t_var.root_node(),
        t_var.root_node(),
        grouped_var.as_bytes(),
        &cache2,
    ));
    let cache3 = OnceCell::new();
    assert!(contains_go_iota_with_cache(
        t_unsh.root_node(),
        t_unsh.root_node(),
        unshadowed.as_bytes(),
        &cache3,
    ));
}

#[test]
fn go_owner_has_type_param_checks_method_receiver_and_type_params() {
    let src = concat!(
        "package p\n",
        "type Box[T any] struct{}\n",
        "func f[S any]() {}\n",
        "func (b Box[S]) m() {}\n",
        "func (b *Box[S, U]) mp() {}\n",
        "func plain() {}\n",
    );
    let tree = parse_source(LanguageId::Go, src).unwrap();
    let root = tree.root_node();
    let generic_fn = root.named_child(2).unwrap();
    let val_method = root.named_child(3).unwrap();
    let ptr_method = root.named_child(4).unwrap();
    let plain_fn = root.named_child(5).unwrap();

    assert!(go_owner_has_type_param(generic_fn, "S", src.as_bytes()));
    assert!(!go_owner_has_type_param(generic_fn, "T", src.as_bytes()));
    assert!(go_owner_has_type_param(val_method, "S", src.as_bytes()));
    assert!(!go_owner_has_type_param(val_method, "T", src.as_bytes()));
    assert!(go_owner_has_type_param(ptr_method, "S", src.as_bytes()));
    assert!(go_owner_has_type_param(ptr_method, "U", src.as_bytes()));
    assert!(!go_owner_has_type_param(plain_fn, "S", src.as_bytes()));
}

#[test]
fn go_labeled_type_var_and_const_declarations_shadow_iota_for_following() {
    let labeled_type = concat!(
        "package p\n",
        "func f() {\n",
        "L1:\n",
        "L2:\n",
        "    type iota int\n",
        "    _ = iota(1)\n",
        "    if false { goto L1; goto L2 }\n",
        "}\n",
    );
    let labeled_var = concat!(
        "package p\n",
        "func f() int {\n",
        "L:\n",
        "    var iota = 1\n",
        "    if false { goto L }\n",
        "    return iota\n",
        "}\n",
    );
    let labeled_const = concat!(
        "package p\n",
        "func f() int {\n",
        "L:\n",
        "    const iota = 1\n",
        "    if false { goto L }\n",
        "    return iota\n",
        "}\n",
    );
    for src in [labeled_type, labeled_var, labeled_const] {
        let tree = parse_source(LanguageId::Go, src).unwrap();
        let cache = OnceCell::new();
        assert!(
            !contains_go_iota_with_cache(
                tree.root_node(),
                tree.root_node(),
                src.as_bytes(),
                &cache,
            ),
            "labeled declaration should shadow iota in:\n{src}"
        );
    }
}
