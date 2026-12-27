use super::*;

#[test]
fn test_syntax_table_pass44_dotenv_raw_strings_and_url_suppress_modes() {
    for path in [".env", ".env.local", "config/app.env"] {
        let syn = generic_comment_syntax_for_path(path);
        assert_eq!(syn.multiline(), MultilineDialect::Dotenv, "{path}");
        assert!(syn.has(COMMENT_HASH), "{path}");
    }

    for path in ["a.cpp", "a.cc", "a.cxx", "a.h", "a.hh", "a.hpp", "a.hxx"] {
        let syn = generic_comment_syntax_for_path(path);
        assert!(syn.has(CPP_RAW_STRINGS), "{path}");
        assert!(syn.has(CPP_DIGIT_SEP), "{path}");
        assert_eq!(
            syn.url_suppress(),
            UrlSuppressMode::PreprocessorOnly,
            "{path}"
        );
    }
    let c_syn = generic_comment_syntax_for_path("a.c");
    assert!(!c_syn.has(CPP_RAW_STRINGS));
    assert!(c_syn.has(CPP_DIGIT_SEP));
    assert_eq!(c_syn.url_suppress(), UrlSuppressMode::PreprocessorOnly);

    let swift_syn = generic_comment_syntax_for_path("App.swift");
    assert!(swift_syn.has(SWIFT_RAW_STRINGS));
    assert!(swift_syn.has(NESTED_BLOCK_COMMENTS));
    assert_eq!(swift_syn.url_suppress(), UrlSuppressMode::Never);

    for path in [
        "a.cs",
        "a.java",
        "a.js",
        "a.jsx",
        "a.mjs",
        "a.cjs",
        "a.ts",
        "a.tsx",
        "a.mts",
        "a.cts",
        "a.go",
        "a.rs",
        "a.kt",
        "a.kts",
        "a.scala",
        "a.dart",
        "a.groovy",
        "a.php",
        "a.zig",
        "a.v",
        "a.d",
        "Jenkinsfile",
    ] {
        let syn = generic_comment_syntax_for_path(path);
        assert_eq!(syn.url_suppress(), UrlSuppressMode::Never, "{path}");
    }

    for path in ["styles.css", "notes.txt", "main.tf", "cfg.jsonc"] {
        let syn = generic_comment_syntax_for_path(path);
        assert_eq!(syn.url_suppress(), UrlSuppressMode::Always, "{path}");
    }
}

#[test]
fn test_syntax_table_pass45_semicolon_hash_c_splice_and_csharp_verbatim() {
    for path in ["Makefile", "GNUmakefile", "rules.mk", "run.sh", "run.zsh"] {
        let syn = generic_comment_syntax_for_path(path);
        assert!(syn.has(HASH_AFTER_SEMICOLON), "{path}");
    }
    for path in [".env", ".env.prod", "app.env", "cfg.yaml", "cfg.yml"] {
        let syn = generic_comment_syntax_for_path(path);
        assert!(!syn.has(HASH_AFTER_SEMICOLON), "{path}");
    }
    for path in ["a.c", "a.m", "a.cpp", "a.h", "a.hpp", "a.mm"] {
        let syn = generic_comment_syntax_for_path(path);
        assert!(syn.has(C_LINE_SPLICE_STRINGS), "{path}");
    }
    assert!(generic_comment_syntax_for_path("App.cs").has(CSHARP_VERBATIM_STRINGS));
    assert!(!generic_comment_syntax_for_path("App.java").has(CSHARP_VERBATIM_STRINGS));
    assert_eq!(
        generic_comment_syntax_for_path("index.php").multiline(),
        MultilineDialect::Php
    );
}
