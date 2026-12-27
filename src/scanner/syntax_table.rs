use std::path::Path;

use crate::extractors::extension_lowercase;

pub(super) const COMMENT_HASH: u32 = 1 << 0;
pub(super) const COMMENT_SLASH: u32 = 1 << 1;
pub(super) const COMMENT_DASH: u32 = 1 << 2;
pub(super) const COMMENT_BLOCK: u32 = 1 << 3;
pub(super) const SINGLE_QUOTE_BACKSLASH_ESCAPE: u32 = 1 << 4;
pub(super) const OUTSIDE_BACKSLASH_ESCAPE: u32 = 1 << 5;
pub(super) const NESTED_BLOCK_COMMENTS: u32 = 1 << 6;
pub(super) const HASH_NO_WHITESPACE_NEEDED: u32 = 1 << 7;
pub(super) const NO_WORD_APOSTROPHE: u32 = 1 << 8;
pub(super) const CPP_DIGIT_SEP: u32 = 1 << 9;
pub(super) const DART_RAW_PREFIX: u32 = 1 << 10;
pub(super) const CPP_RAW_STRINGS: u32 = 1 << 11;
pub(super) const SWIFT_RAW_STRINGS: u32 = 1 << 12;
pub(super) const HASH_AFTER_SEMICOLON: u32 = 1 << 13;
pub(super) const C_LINE_SPLICE_STRINGS: u32 = 1 << 14;
pub(super) const CSHARP_VERBATIM_STRINGS: u32 = 1 << 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommentKind {
    Line,
    /// Continuation of a C/C++ `\`-spliced `//` comment. `allow_directive` is `true` only when
    /// no non-whitespace comment body preceded the splice (e.g. `// \\\nclaimlock: ...` or
    /// `/\\\n/ claimlock: ...`).
    LineContinuation {
        allow_directive: bool,
    },
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MultilineDialect {
    None,
    Toml,
    Yaml,
    Sql,
    Shell,
    Dotenv,
    Php,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TripleQuoteMode {
    None,
    /// Raw `"""..."""` without backslash escaping (Kotlin, Scala, C#).
    RawDouble,
    /// Backslash-escaped `"""..."""` (Swift, Julia).
    EscapedDouble,
    /// Backslash-escaped `"""..."""` and `'''...'''` (Dart, Groovy/Gradle/Jenkinsfile, Elixir).
    EscapedDoubleAndSingle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UrlSuppressMode {
    /// Suppress `scheme://nonws` in config, stylesheet, and unknown files.
    Always,
    /// Suppress `scheme://nonws` only on `#`-preprocessor lines (C/C++/ObjC `#define URL ...`),
    /// so goto-label comments like `data://claimlock:` and `http://claimlock:` remain real comments.
    PreprocessorOnly,
    /// Never suppress `//` in code languages where unquoted URLs are not valid syntax.
    Never,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct GenericCommentSyntax {
    flags: u32,
    multiline: MultilineDialect,
    triple_quotes: TripleQuoteMode,
    url_suppress: UrlSuppressMode,
}

impl GenericCommentSyntax {
    const fn plain(flags: u32) -> Self {
        Self::new(flags, MultilineDialect::None)
    }

    const fn new(flags: u32, multiline: MultilineDialect) -> Self {
        Self {
            flags,
            multiline,
            triple_quotes: TripleQuoteMode::None,
            url_suppress: UrlSuppressMode::Always,
        }
    }

    const fn with_flag(mut self, flag: u32) -> Self {
        self.flags |= flag;
        self
    }

    const fn with_triple_quotes(mut self, mode: TripleQuoteMode) -> Self {
        self.triple_quotes = mode;
        self
    }

    const fn with_url_suppress(mut self, mode: UrlSuppressMode) -> Self {
        self.url_suppress = mode;
        self
    }

    pub(super) const fn has(self, flag: u32) -> bool {
        (self.flags & flag) != 0
    }

    pub(super) const fn multiline(self) -> MultilineDialect {
        self.multiline
    }

    pub(super) const fn triple_quotes(self) -> TripleQuoteMode {
        self.triple_quotes
    }

    pub(super) const fn url_suppress(self) -> UrlSuppressMode {
        self.url_suppress
    }
}

pub(super) fn generic_comment_syntax_for_path(rel_path: &str) -> GenericCommentSyntax {
    if let Some(syn) = syntax_for_special_filename(rel_path) {
        return syn;
    }
    syntax_for_extension(extension_lowercase(rel_path).as_deref())
}

fn syntax_for_special_filename(rel_path: &str) -> Option<GenericCommentSyntax> {
    let file_name = Path::new(rel_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(rel_path);
    if file_name == "Jenkinsfile" || file_name.starts_with("Jenkinsfile.") {
        return Some(
            GenericCommentSyntax::plain(
                COMMENT_SLASH | COMMENT_BLOCK | SINGLE_QUOTE_BACKSLASH_ESCAPE,
            )
            .with_triple_quotes(TripleQuoteMode::EscapedDoubleAndSingle)
            .with_url_suppress(UrlSuppressMode::Never),
        );
    }
    if matches!(
        file_name,
        "Vagrantfile" | "Gemfile" | "Rakefile" | "Brewfile"
    ) {
        return Some(GenericCommentSyntax::plain(
            COMMENT_HASH | SINGLE_QUOTE_BACKSLASH_ESCAPE,
        ));
    }
    if file_name == ".env" || file_name.starts_with(".env.") {
        return Some(GenericCommentSyntax::new(
            COMMENT_HASH,
            MultilineDialect::Dotenv,
        ));
    }
    if matches!(file_name, "Makefile" | "GNUmakefile") {
        return Some(GenericCommentSyntax::plain(
            COMMENT_HASH | HASH_AFTER_SEMICOLON,
        ));
    }
    if file_name == "Dockerfile"
        || file_name.starts_with("Dockerfile.")
        || matches!(
            file_name,
            "Justfile" | "Procfile" | ".gitignore" | ".dockerignore"
        )
    {
        return Some(GenericCommentSyntax::plain(COMMENT_HASH));
    }
    None
}

fn syntax_for_extension(ext: Option<&str>) -> GenericCommentSyntax {
    const HASH_SQ: u32 = COMMENT_HASH | SINGLE_QUOTE_BACKSLASH_ESCAPE;
    const DASH_BLK: u32 = COMMENT_DASH | COMMENT_BLOCK;
    const SLASH_SQ: u32 = COMMENT_SLASH | COMMENT_BLOCK | SINGLE_QUOTE_BACKSLASH_ESCAPE;
    const SLASH_NESTED: u32 = SLASH_SQ | NESTED_BLOCK_COMMENTS;
    match ext {
        Some("yaml" | "yml") => GenericCommentSyntax::new(COMMENT_HASH, MultilineDialect::Yaml),
        Some("toml") => GenericCommentSyntax::new(
            COMMENT_HASH | HASH_NO_WHITESPACE_NEEDED,
            MultilineDialect::Toml,
        ),
        Some("sh" | "bash" | "zsh" | "fish" | "ksh") => GenericCommentSyntax::new(
            COMMENT_HASH | HASH_AFTER_SEMICOLON | OUTSIDE_BACKSLASH_ESCAPE | NO_WORD_APOSTROPHE,
            MultilineDialect::Shell,
        ),
        Some("env") => GenericCommentSyntax::new(COMMENT_HASH, MultilineDialect::Dotenv),
        Some("mk") => GenericCommentSyntax::plain(COMMENT_HASH | HASH_AFTER_SEMICOLON),
        Some("ini" | "cfg" | "conf" | "properties" | "cmake" | "nix") => {
            GenericCommentSyntax::plain(COMMENT_HASH)
        }
        Some("ex" | "exs") => GenericCommentSyntax::plain(HASH_SQ)
            .with_triple_quotes(TripleQuoteMode::EscapedDoubleAndSingle),
        Some("jl") => {
            GenericCommentSyntax::plain(HASH_SQ).with_triple_quotes(TripleQuoteMode::EscapedDouble)
        }
        Some("rb" | "pl" | "pm" | "r" | "cr") => GenericCommentSyntax::plain(HASH_SQ),
        Some("sql") => {
            GenericCommentSyntax::new(DASH_BLK | NO_WORD_APOSTROPHE, MultilineDialect::Sql)
        }
        Some("ada" | "adb" | "ads" | "vhd" | "vhdl") => GenericCommentSyntax::plain(DASH_BLK),
        Some("lua" | "hs" | "elm") => {
            GenericCommentSyntax::plain(DASH_BLK | SINGLE_QUOTE_BACKSLASH_ESCAPE)
        }
        Some("c" | "m") => {
            GenericCommentSyntax::plain(SLASH_SQ | CPP_DIGIT_SEP | C_LINE_SPLICE_STRINGS)
                .with_url_suppress(UrlSuppressMode::PreprocessorOnly)
        }
        Some("h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "mm") => {
            GenericCommentSyntax::plain(
                SLASH_SQ | CPP_DIGIT_SEP | CPP_RAW_STRINGS | C_LINE_SPLICE_STRINGS,
            )
            .with_url_suppress(UrlSuppressMode::PreprocessorOnly)
        }
        Some("kt" | "kts" | "scala") => GenericCommentSyntax::plain(SLASH_NESTED)
            .with_triple_quotes(TripleQuoteMode::RawDouble)
            .with_url_suppress(UrlSuppressMode::Never),
        Some("swift") => GenericCommentSyntax::plain(SLASH_NESTED | SWIFT_RAW_STRINGS)
            .with_triple_quotes(TripleQuoteMode::EscapedDouble)
            .with_url_suppress(UrlSuppressMode::Never),
        Some("rs") => {
            GenericCommentSyntax::plain(SLASH_NESTED).with_url_suppress(UrlSuppressMode::Never)
        }
        Some("cs") => GenericCommentSyntax::plain(SLASH_SQ | CSHARP_VERBATIM_STRINGS)
            .with_triple_quotes(TripleQuoteMode::RawDouble)
            .with_url_suppress(UrlSuppressMode::Never),
        Some("dart") => GenericCommentSyntax::plain(SLASH_SQ)
            .with_triple_quotes(TripleQuoteMode::EscapedDoubleAndSingle)
            .with_flag(DART_RAW_PREFIX)
            .with_url_suppress(UrlSuppressMode::Never),
        Some("groovy" | "gradle") => GenericCommentSyntax::plain(SLASH_SQ)
            .with_triple_quotes(TripleQuoteMode::EscapedDoubleAndSingle)
            .with_url_suppress(UrlSuppressMode::Never),
        Some(
            "java" | "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "go" | "proto"
            | "zig" | "v" | "d" | "sv" | "sol",
        ) => GenericCommentSyntax::plain(SLASH_SQ).with_url_suppress(UrlSuppressMode::Never),
        Some("php") => GenericCommentSyntax::new(
            COMMENT_HASH | SLASH_SQ | NO_WORD_APOSTROPHE,
            MultilineDialect::Php,
        )
        .with_url_suppress(UrlSuppressMode::Never),
        Some("css" | "scss" | "less" | "jsonc" | "json5") => GenericCommentSyntax::plain(SLASH_SQ),
        Some("tf" | "tfvars" | "hcl" | "nomad") => {
            GenericCommentSyntax::plain(COMMENT_HASH | COMMENT_SLASH | COMMENT_BLOCK)
        }
        _ => {
            GenericCommentSyntax::plain(COMMENT_HASH | COMMENT_SLASH | COMMENT_DASH | COMMENT_BLOCK)
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/scanner/syntax_table.rs"]
mod tests;
