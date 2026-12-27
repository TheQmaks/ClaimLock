use super::*;
use crate::scanner::syntax_table::generic_comment_syntax_for_path;

#[test]
fn test_c_splice_line_comment_prefix_and_empty_prefix() {
    let mut state = CSpliceState::new();
    let mut segs = Vec::new();
    assert!(state.try_start_line_comment_splice("// first line \\", &mut segs));
    assert_eq!(segs, vec![("// first line ", None, CommentKind::Line)]);
    let (_, cont) = state.try_consume_line_comment("claimlock: a.txt").unwrap();
    assert_eq!(
        cont,
        vec![(
            "claimlock: a.txt",
            None,
            CommentKind::LineContinuation {
                allow_directive: false
            }
        )]
    );
    assert!(state.try_consume_line_comment("next").is_none());

    // Empty `// \` keeps `allow_directive = true` through whitespace-only continuations.
    let mut empty_segs = Vec::new();
    assert!(state.try_start_line_comment_splice("// \\", &mut empty_segs));
    let (_, ws_cont) = state.try_consume_line_comment("   \\").unwrap();
    assert_eq!(
        ws_cont,
        vec![(
            "   ",
            None,
            CommentKind::LineContinuation {
                allow_directive: true
            }
        )]
    );
    let (_, dir_cont) = state
        .try_consume_line_comment("claimlock: real.txt")
        .unwrap();
    assert_eq!(
        dir_cont,
        vec![(
            "claimlock: real.txt",
            None,
            CommentKind::LineContinuation {
                allow_directive: true
            }
        )]
    );
}

#[test]
fn test_c_splice_pending_slash_and_digit_sep_carry() {
    let syn = generic_comment_syntax_for_path("main.cpp");
    let mut state = CSpliceState::new();
    let mut out = String::new();
    assert_eq!(
        state.try_step_eol_splice(
            "/\\",
            0,
            EolSpliceCtx {
                syntax: syn,
                line_is_c_preprocessor: false,
                cpp_num_state: CppNumState::Ready,
                carried_cpp_raw_prefix: CppRawPrefixState::None,
            },
            &mut out
        ),
        Some(2)
    );
    let c_in = state.begin_line();
    assert!(c_in.pending_slash);

    let mut mode = ActiveMultiline::None;
    let mut next_id = 1usize;
    let mut segs = Vec::new();
    // Empty splice line preserves pending slash.
    assert_eq!(
        state.consume_pending_slash("\\", syn, &mut mode, &mut next_id, &mut segs),
        None
    );
    let c_in2 = state.begin_line();
    assert!(c_in2.pending_slash);

    assert_eq!(
        state.consume_pending_slash(
            "/ claimlock: a.txt",
            syn,
            &mut mode,
            &mut next_id,
            &mut segs
        ),
        None
    );
    assert_eq!(
        segs,
        vec![(
            " claimlock: a.txt",
            None,
            CommentKind::LineContinuation {
                allow_directive: true
            }
        )]
    );

    // Digit separator state carries across single `\` splice.
    let mut out2 = String::new();
    assert_eq!(
        state.try_step_eol_splice(
            "1\\",
            1,
            EolSpliceCtx {
                syntax: syn,
                line_is_c_preprocessor: false,
                cpp_num_state: CppNumState::DecInt,
                carried_cpp_raw_prefix: CppRawPrefixState::None,
            },
            &mut out2
        ),
        Some(2)
    );
    let c_in3 = state.begin_line();
    assert_eq!(c_in3.carried_cpp_num, CppNumState::DecInt);
}

#[test]
fn test_c_splice_pass48_pending_block_star() {
    let syn = generic_comment_syntax_for_path("main.c");
    let mut state = CSpliceState::new();
    // Pass 48 #5: pending block comment `*\\\n/` and chained `*\\\n\\\n/`.
    state.note_unclosed_block_comment(" body *\\", syn);
    assert!(state.take_pending_block_star());
    let mut blk_mode = ActiveMultiline::BlockComment { id: 1, depth: 1 };
    let mut blk_segs = Vec::new();
    assert_eq!(
        state.step_pending_block_star("\\", 1, 1, &mut blk_mode, &mut blk_segs),
        Some(Err(()))
    );
    assert!(state.take_pending_block_star());
    assert_eq!(
        state.step_pending_block_star("/ rest", 1, 1, &mut blk_mode, &mut blk_segs),
        Some(Ok(1))
    );
    assert_eq!(blk_mode, ActiveMultiline::None);
}
