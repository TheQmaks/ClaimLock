use super::*;

#[test]
fn test_cmd_pos_transitions_for_functions_and_arguments() {
    // `f() { ... }` -> Start -> FirstWord -> EmptyParenOpen -> Start
    let p = CmdPos::Start.on_word();
    assert_eq!(p, CmdPos::FirstWord);
    assert!(!p.is_cmd_start());
    let p = p.on_open_paren();
    assert_eq!(p, CmdPos::EmptyParenOpen);
    assert!(p.is_cmd_start());
    assert_eq!(p.on_close_inner_paren(), CmdPos::Start);

    // `f () { ... }` with whitespace before `()`
    let p = CmdPos::Start.on_word().on_whitespace().on_open_paren();
    assert_eq!(p, CmdPos::EmptyParenOpen);
    assert_eq!(p.on_close_inner_paren(), CmdPos::Start);

    // `echo { case`: `{` after `echo ` transitions to Args (NOT cmd start)
    let arg_pos = CmdPos::Start.on_word().on_whitespace().on_word();
    assert_eq!(arg_pos, CmdPos::Args);
    assert!(!arg_pos.is_cmd_start());

    // `echo @() case`: `(` after `Args` does NOT become EmptyParenOpen
    let extglob_close = arg_pos.on_open_paren().on_close_inner_paren();
    assert_eq!(extglob_close, CmdPos::Args);

    // `function f { ... }`: ExpectFuncName -> FuncNameWord -> AfterFuncName (cmd_start!)
    let after_fn = CmdPos::ExpectFuncName.on_word().on_whitespace();
    assert_eq!(after_fn, CmdPos::AfterFuncName);
    assert!(after_fn.is_cmd_start());
}
