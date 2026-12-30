use std::cell::OnceCell;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use tree_sitter::Node;

use crate::errors::ClaimLockError;
use crate::extractors::languages::{
    GoFileTypeIndex, GoIotaShadowTracker, LanguageId, LanguageSpec, MAX_AST_DEPTH, SymbolMatch,
    is_go_predeclared_iota_ref, node_text,
};

use super::normalize_delim::{
    collect_trailing_commas, is_for_header_semicolon, is_trailing_comma_in_ctx,
};
pub(super) use super::normalize_helpers::NormFragment;
use super::normalize_helpers::{
    StripChildrenPolicy, canonicalize_plain_string, emit_go_comment_token,
    find_python_docstring_id, is_atomic_literal_node, is_callable_with_body,
    is_java_field_declarator, is_java_initializer_block, is_java_member_container,
    is_java_private_member, is_jsx_attr_string, is_plain_quote_language,
    is_whitespace_sensitive_leaf, normalize_jsx_text, python_debug_interpolation_prefix,
    strip_children_policy, strip_outer_quotes, strip_rust_macro_sep_trivia,
};
use super::py_signature::{
    SigMode, build_py_annotated_tokens, build_py_union_tokens, is_py_union_type_node,
    split_py_annotated_doc,
};
use super::{
    AstVisitCharger, ExtractionBudget, ParsedSource, SubtreeNormKey, is_js_ts_language,
    js_export_specifier_source,
};

#[derive(Clone, Copy)]
enum IotaMode {
    None,
    Inline(usize),
    Template,
}

struct NormSink<'a> {
    out: Vec<String>,
    iota_positions: Vec<usize>,
    visits: AstVisitCharger<'a>,
}

impl<'a> NormSink<'a> {
    const fn new(budget: Option<&'a mut ExtractionBudget>, target_label: &'a str) -> Self {
        Self {
            out: Vec::new(),
            iota_positions: Vec::new(),
            visits: AstVisitCharger::new(budget, target_label),
        }
    }

    fn push_iota_placeholder(&mut self) {
        self.iota_positions.push(self.out.len());
        self.out.push(String::new());
    }
}

#[derive(Clone, Copy)]
struct NormContext<'a> {
    src: &'a [u8],
    spec: LanguageSpec,
    sig_mode: SigMode,
    strip_callable_bodies: bool,
    iota_mode: IotaMode,
    go_import_map: Option<&'a BTreeMap<String, String>>,
    go_cgo_comments: Option<&'a HashSet<usize>>,
    parsed: &'a ParsedSource,
    go_types: &'a OnceCell<Option<Arc<GoFileTypeIndex>>>,
    target_label: &'a str,
    parent_kind: Option<&'static str>,
    grandparent_kind: Option<&'static str>,
    skip_trailing_comma: bool,
}

impl<'a> NormContext<'a> {
    fn root(
        parsed: &'a ParsedSource,
        go_import_map: Option<&'a BTreeMap<String, String>>,
        go_types: &'a OnceCell<Option<Arc<GoFileTypeIndex>>>,
        target_label: &'a str,
    ) -> Self {
        Self {
            src: parsed.source_bytes(),
            spec: parsed.spec(),
            sig_mode: SigMode::Body,
            strip_callable_bodies: false,
            iota_mode: IotaMode::None,
            go_import_map,
            go_cgo_comments: parsed.go_cgo_comments(),
            parsed,
            go_types,
            target_label,
            parent_kind: None,
            grandparent_kind: None,
            skip_trailing_comma: false,
        }
    }

    fn child(self, parent: Node<'_>) -> Self {
        Self {
            parent_kind: Some(parent.kind()),
            grandparent_kind: self.parent_kind,
            skip_trailing_comma: false,
            ..self
        }
    }

    fn composite_child(
        self,
        parent: Node<'_>,
        strip_callable_bodies: bool,
        iota_mode: IotaMode,
        skip_trailing_comma: bool,
    ) -> Self {
        Self {
            strip_callable_bodies,
            iota_mode,
            skip_trailing_comma,
            ..self.child(parent)
        }
    }
}

#[derive(Clone, Copy)]
struct SubtreeNormOpts<'a> {
    signature_mode: bool,
    go_iota_index: Option<usize>,
    go_import_map: Option<&'a BTreeMap<String, String>>,
    target_label: &'a str,
}

fn normalize_subtree_cached(
    parsed: &ParsedSource,
    node: Node<'_>,
    opts: SubtreeNormOpts<'_>,
    budget: &mut ExtractionBudget,
) -> Result<Arc<NormFragment>, ClaimLockError> {
    let track_iota = opts.go_iota_index.is_some();
    let key = SubtreeNormKey {
        node_id: node.id(),
        signature_mode: opts.signature_mode,
        track_iota,
    };
    if let Some(hit) = parsed.get_subtree_norm(key) {
        return Ok(hit);
    }
    let go_types = OnceCell::new();
    let ctx = NormContext {
        sig_mode: SigMode::from_flag(opts.signature_mode),
        iota_mode: if track_iota {
            IotaMode::Template
        } else {
            IotaMode::None
        },
        ..NormContext::root(parsed, opts.go_import_map, &go_types, opts.target_label)
    };
    let mut sink = NormSink::new(Some(budget), opts.target_label);
    emit_norm_node_with_iota(node, ctx, 0, &mut sink)?;
    let frag = Arc::new(NormFragment::from_tokens(&sink.out, &sink.iota_positions));
    parsed.insert_subtree_norm(key, Arc::clone(&frag));
    Ok(frag)
}

fn push_cached_subtree(
    parsed: &ParsedSource,
    node: Node<'_>,
    opts: SubtreeNormOpts<'_>,
    sink: &mut NormSink<'_>,
) -> Result<(), ClaimLockError> {
    let frag = if let Some(budget) = sink.visits.budget.as_deref_mut() {
        normalize_subtree_cached(parsed, node, opts, budget)?
    } else {
        let mut fallback = ExtractionBudget::for_node(node);
        normalize_subtree_cached(parsed, node, opts, &mut fallback)?
    };
    let len = frag.rendered_len(opts.go_iota_index);
    if len > 0 {
        if let Some(budget) = sink.visits.budget.as_deref_mut() {
            budget.charge_bytes(len, opts.target_label)?;
        }
        sink.out.push(frag.render(opts.go_iota_index));
    }
    Ok(())
}

pub(super) fn normalize_symbol_cst_cached(
    parsed: &ParsedSource,
    sym: &SymbolMatch<'_>,
    strip_fn_bodies: bool,
    go_import_map: Option<&BTreeMap<String, String>>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let spec = parsed.spec();
    let go_types = OnceCell::new();
    let prefix_ctx = NormContext {
        sig_mode: SigMode::from_flag(strip_fn_bodies),
        ..NormContext::root(parsed, go_import_map, &go_types, target_label)
    };
    let main_ctx = NormContext {
        strip_callable_bodies: strip_fn_bodies,
        iota_mode: sym.go_iota_index.map_or(IotaMode::None, IotaMode::Inline),
        ..prefix_ctx
    };
    let subtree_opts = SubtreeNormOpts {
        signature_mode: strip_fn_bodies,
        go_iota_index: None,
        go_import_map,
        target_label,
    };
    let mut sink = NormSink::new(Some(budget), target_label);
    for &prefix in &sym.prefix_nodes {
        push_cached_subtree(parsed, prefix, subtree_opts, &mut sink)?;
    }
    for &inline_prefix in &sym.inline_prefix_nodes {
        emit_norm_node_with_iota(inline_prefix, prefix_ctx, 0, &mut sink)?;
    }
    emit_norm_node_with_iota(sym.node, main_ctx, 0, &mut sink)?;
    // Go implicit `const` continuations (`const ( A T = iota; B )`) inherit both the type and
    // value expression from an earlier `const_spec`, so include them in `(body)` and `(signature)`.
    if spec.id == LanguageId::Go && sym.node.kind() == "const_spec" {
        if sym.node.child_by_field_name("type").is_none()
            && let Some(type_node) = sym.go_type_node
        {
            push_cached_subtree(parsed, type_node, subtree_opts, &mut sink)?;
        }
        if sym.node.child_by_field_name("value").is_none()
            && let Some(val_node) = sym.value_node
        {
            sink.out.push("=".to_owned());
            let val_opts = SubtreeNormOpts {
                go_iota_index: sym.go_iota_index,
                ..subtree_opts
            };
            push_cached_subtree(parsed, val_node, val_opts, &mut sink)?;
        }
    }
    if is_js_ts_language(spec.id)
        && let Some(source) = js_export_specifier_source(sym.node)
    {
        sink.out.push("from".to_owned());
        emit_norm_node_with_iota(source, prefix_ctx, 0, &mut sink)?;
    }
    if is_js_ts_language(spec.id)
        && let Some(offset) = sym.ts_enum_offset
    {
        sink.out.push("=".to_owned());
        if let Some(base_node) = sym.ts_enum_base_node {
            push_cached_subtree(parsed, base_node, subtree_opts, &mut sink)?;
            sink.out.push(format!("(enum_offset +{offset})"));
        } else {
            sink.out.push(format!("(enum_value {offset})"));
        }
    }
    let joined = sink.out.join(" ");
    budget.charge_bytes(joined.len(), target_label)?;
    Ok(joined)
}

pub(super) fn normalize_value_cst_cached(
    parsed: &ParsedSource,
    val_node: Node<'_>,
    go_iota_index: Option<usize>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let opts = SubtreeNormOpts {
        signature_mode: false,
        go_iota_index,
        go_import_map: None,
        target_label,
    };
    let frag = normalize_subtree_cached(parsed, val_node, opts, budget)?;
    budget.charge_bytes(frag.rendered_len(go_iota_index), target_label)?;
    Ok(frag.render(go_iota_index))
}

pub(super) fn normalize_cst_budgeted(
    parsed: &ParsedSource,
    node: Node<'_>,
    target_label: &str,
    budget: &mut ExtractionBudget,
) -> Result<String, ClaimLockError> {
    let go_types = OnceCell::new();
    let ctx = NormContext::root(parsed, None, &go_types, target_label);
    let mut sink = NormSink::new(Some(budget), target_label);
    emit_norm_node_with_iota(node, ctx, 0, &mut sink)?;
    let joined = sink.out.join(" ");
    budget.charge_bytes(joined.len(), target_label)?;
    Ok(joined)
}

fn emit_norm_node_with_iota(
    node: Node<'_>,
    ctx: NormContext<'_>,
    depth: usize,
    sink: &mut NormSink<'_>,
) -> Result<(), ClaimLockError> {
    if depth > MAX_AST_DEPTH {
        return Err(ClaimLockError::broken_target(
            ctx.target_label,
            format!("AST nesting depth exceeds limit of {MAX_AST_DEPTH}"),
        ));
    }
    sink.visits.tick()?;

    if ctx.spec.comment_kinds.contains(&node.kind()) {
        emit_go_comment_token(
            node,
            ctx.spec.id,
            ctx.src,
            ctx.go_cgo_comments,
            &mut sink.out,
        );
        return Ok(());
    }

    if !matches!(ctx.iota_mode, IotaMode::None)
        && ctx.spec.id == LanguageId::Go
        && is_go_predeclared_iota_ref(node, ctx.src, || {
            ctx.go_types
                .get_or_init(|| ctx.parsed.go_type_index())
                .as_deref()
        })
    {
        match ctx.iota_mode {
            IotaMode::Inline(iota_idx) => sink.out.push(format!("(iota {iota_idx})")),
            IotaMode::Template => sink.push_iota_placeholder(),
            IotaMode::None => {}
        }
        return Ok(());
    }

    if is_jsx_attr_string(node, ctx.spec.id, ctx.parent_kind, depth)
        && let Some(inner) = strip_outer_quotes(node_text(node, ctx.src))
    {
        sink.out.push(format!("(jsx_string {inner:?})"));
        return Ok(());
    }

    if is_plain_quote_language(ctx.spec.id)
        && node.kind() == "string"
        && let Some(canon) = canonicalize_plain_string(node_text(node, ctx.src))
    {
        sink.out.push(format!("(string {canon})"));
        return Ok(());
    }

    if is_atomic_literal_node(node.kind()) {
        let raw = node_text(node, ctx.src);
        sink.out.push(format!("({} {raw:?})", node.kind()));
        return Ok(());
    }

    match (ctx.spec.id, node.kind()) {
        (LanguageId::Python, "format_specifier") => {
            return emit_norm_with_hidden_gaps(node, ctx, HiddenGapMode::Verbatim, depth, sink);
        }
        (LanguageId::Rust, "token_repetition_pattern" | "token_repetition") => {
            return emit_norm_with_hidden_gaps(node, ctx, HiddenGapMode::MacroSep, depth, sink);
        }
        _ => {}
    }

    if node.child_count() == 0 {
        emit_norm_leaf(node, ctx, depth, &mut sink.out);
        return Ok(());
    }

    if ctx.sig_mode.is_signature() {
        match ctx.spec.id {
            LanguageId::Go if node.kind() == "qualified_type" => {
                if let Some(import_map) = ctx.go_import_map {
                    return emit_go_qualified_type_canonical(node, ctx, import_map, depth, sink);
                }
            }
            LanguageId::Python if try_emit_py_signature_type(node, ctx, depth, sink)? => {
                return Ok(());
            }
            LanguageId::Java if matches!(node.kind(), "modifiers" | "annotated_type") => {
                return emit_java_modifiers_canonical(node, ctx, depth, sink);
            }
            _ => {}
        }
    }

    emit_norm_composite(node, ctx, depth, sink)
}

fn emit_norm_leaf(node: Node<'_>, ctx: NormContext<'_>, depth: usize, out: &mut Vec<String>) {
    if node.is_named() && node.kind() == "jsx_text" {
        if let Some(clean) = normalize_jsx_text(node_text(node, ctx.src)) {
            out.push(format!("(jsx_text {clean:?})"));
        }
        return;
    }
    if node.is_named() && is_whitespace_sensitive_leaf(node.kind()) {
        let raw = node_text(node, ctx.src);
        out.push(format!("({} {raw:?})", node.kind()));
        return;
    }
    let raw = node_text(node, ctx.src).trim();
    if raw.is_empty() {
        return;
    }
    if ctx.spec.optional_semicolons
        && !node.is_named()
        && raw == ";"
        && !is_for_header_semicolon(node, ctx.parent_kind, ctx.grandparent_kind, depth)
    {
        return;
    }
    if !node.is_named()
        && raw == ","
        && is_trailing_comma_in_ctx(node, ctx.skip_trailing_comma, depth, ctx.src, ctx.spec)
    {
        return;
    }
    out.push(raw.to_owned());
}

fn emit_norm_composite(
    node: Node<'_>,
    ctx: NormContext<'_>,
    depth: usize,
    sink: &mut NormSink<'_>,
) -> Result<(), ClaimLockError> {
    let is_callable = is_callable_with_body(node);
    let skipped_body_id = (ctx.strip_callable_bodies && is_callable)
        .then(|| node.child_by_field_name("body").map(|b| b.id()))
        .flatten();
    let docstring_id = ctx
        .spec
        .has_python_docstrings
        .then(|| find_python_docstring_id(node, ctx.src, ctx.spec.comment_kinds))
        .flatten();
    let strip_java_field_init = ctx.strip_callable_bodies
        && ctx.spec.id == LanguageId::Java
        && is_java_field_declarator(node);
    let skipped_field_val_id = strip_java_field_init
        .then(|| node.child_by_field_name("value").map(|v| v.id()))
        .flatten();
    let skip_java_private_children = ctx.strip_callable_bodies
        && ctx.spec.id == LanguageId::Java
        && depth > 0
        && is_java_member_container(node.kind());

    let wrap = node.is_named();
    let start_len = sink.out.len();
    if wrap {
        sink.out.push(format!("({}", node.kind()));
    }
    if ctx.spec.id == LanguageId::Python
        && node.kind() == "interpolation"
        && let Some(debug_prefix) = python_debug_interpolation_prefix(node, ctx.src)
    {
        sink.out.push(format!("(debug_prefix {debug_prefix:?})"));
    }

    let child_strip_policy = if ctx.strip_callable_bodies && !is_callable {
        strip_children_policy(node, ctx.spec, depth == 0)
    } else {
        StripChildrenPolicy::None
    };
    let mut go_iota = (ctx.spec.id == LanguageId::Go && !matches!(ctx.iota_mode, IotaMode::None))
        .then(|| GoIotaShadowTracker::enter(node, ctx.src, depth));
    let trailing_commas = collect_trailing_commas(node, ctx.parent_kind, ctx.src, ctx.spec);

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if Some(child.id()) == skipped_body_id
            || Some(child.id()) == docstring_id
            || (strip_java_field_init
                && (child.kind() == "=" || Some(child.id()) == skipped_field_val_id))
            || (skip_java_private_children
                && (is_java_private_member(child, ctx.src) || is_java_initializer_block(child)))
        {
            continue;
        }
        let child_iota_mode = if go_iota
            .as_ref()
            .is_some_and(|t| t.is_shadowed_for_child(child))
        {
            IotaMode::None
        } else {
            ctx.iota_mode
        };
        let mut child_ctx = ctx.composite_child(
            node,
            child_strip_policy.applies_to(child),
            child_iota_mode,
            trailing_commas.contains(child.id()),
        );
        if ctx.sig_mode.is_signature() && ctx.spec.id == LanguageId::Python && node.kind() == "type"
        {
            child_ctx.sig_mode = SigMode::PyType;
        }
        emit_norm_node_with_iota(child, child_ctx, depth + 1, sink)?;
        if let Some(tracker) = go_iota.as_mut() {
            tracker.advance_after(node, child, ctx.src);
        }
    }

    if wrap {
        if sink.out.len() == start_len + 1 {
            // Node had only skipped children (e.g. comment-only wrapper); drop empty marker.
            sink.out.pop();
        } else {
            sink.out.push(")".to_owned());
        }
    }

    Ok(())
}

#[derive(Clone, Copy)]
enum HiddenGapMode {
    Verbatim,
    MacroSep,
}

// Preserves semantic hidden terminals (`.visible = false`) dropped by `node.children()`:
// Python `format_specifier` static text (`Verbatim`) and Rust `macro_rules!` repetition
// separators after `)` (`MacroSep`).
fn emit_norm_with_hidden_gaps(
    node: Node<'_>,
    ctx: NormContext<'_>,
    mode: HiddenGapMode,
    depth: usize,
    sink: &mut NormSink<'_>,
) -> Result<(), ClaimLockError> {
    let emit_gap = |start: usize, end: usize, out: &mut Vec<String>| {
        let Some(gap) = (end > start)
            .then(|| ctx.src.get(start..end))
            .flatten()
            .and_then(|b| std::str::from_utf8(b).ok())
        else {
            return;
        };
        match mode {
            HiddenGapMode::Verbatim if !gap.is_empty() => out.push(format!("{gap:?}")),
            HiddenGapMode::MacroSep => {
                let sep = strip_rust_macro_sep_trivia(gap);
                if !sep.is_empty() {
                    out.push(format!("(macro_sep {sep:?})"));
                }
            }
            HiddenGapMode::Verbatim => {}
        }
    };

    sink.out.push(format!("({}", node.kind()));
    let mut active = matches!(mode, HiddenGapMode::Verbatim);
    let mut prev_end = node.start_byte();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if active {
            emit_gap(prev_end, child.start_byte(), &mut sink.out);
        }
        emit_norm_node_with_iota(child, ctx.child(node), depth + 1, sink)?;
        if !child.is_named() && child.kind() == ")" {
            active = true;
        }
        prev_end = prev_end.max(child.end_byte());
    }
    if active {
        emit_gap(prev_end, node.end_byte(), &mut sink.out);
    }
    sink.out.push(")".to_owned());
    Ok(())
}

fn emit_go_qualified_type_canonical(
    node: Node<'_>,
    ctx: NormContext<'_>,
    import_map: &BTreeMap<String, String>,
    depth: usize,
    sink: &mut NormSink<'_>,
) -> Result<(), ClaimLockError> {
    let pkg_id = node.child_by_field_name("package").map(|p| p.id());
    let start_len = sink.out.len();
    sink.out.push(format!("({}", node.kind()));

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if Some(child.id()) == pkg_id {
            let pkg = node_text(child, ctx.src).trim();
            if !pkg.is_empty() {
                let canonical = import_map.get(pkg).map_or(pkg, String::as_str);
                sink.out.push(canonical.to_owned());
            }
        } else {
            emit_norm_node_with_iota(child, ctx.child(node), depth + 1, sink)?;
        }
    }

    if sink.out.len() == start_len + 1 {
        sink.out.pop();
    } else {
        sink.out.push(")".to_owned());
    }
    Ok(())
}

fn emit_java_modifiers_canonical(
    node: Node<'_>,
    ctx: NormContext<'_>,
    depth: usize,
    sink: &mut NormSink<'_>,
) -> Result<(), ClaimLockError> {
    let mut annotations = Vec::new();
    let mut other_tokens = Vec::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let mut child_sink = NormSink {
            out: Vec::new(),
            iota_positions: Vec::new(),
            visits: AstVisitCharger::new(sink.visits.budget.as_deref_mut(), ctx.target_label),
        };
        emit_norm_node_with_iota(child, ctx.child(node), depth + 1, &mut child_sink)?;
        if matches!(child.kind(), "annotation" | "marker_annotation") {
            if !child_sink.out.is_empty() {
                annotations.push(child_sink.out.join(" "));
            }
        } else {
            other_tokens.extend(child_sink.out);
        }
    }
    if annotations.is_empty() && other_tokens.is_empty() {
        return Ok(());
    }
    annotations.sort();
    sink.out.push(format!("({}", node.kind()));
    sink.out.extend(annotations);
    sink.out.extend(other_tokens);
    sink.out.push(")".to_owned());
    Ok(())
}

fn try_emit_py_signature_type(
    node: Node<'_>,
    ctx: NormContext<'_>,
    depth: usize,
    sink: &mut NormSink<'_>,
) -> Result<bool, ClaimLockError> {
    let mut emit_sub = |n: Node<'_>, sub_ctx: NormContext<'_>, buf: &mut Vec<String>| {
        let mut sub = NormSink::new(sink.visits.budget.as_deref_mut(), ctx.target_label);
        emit_norm_node_with_iota(n, sub_ctx, depth + 1, &mut sub)?;
        buf.extend(sub.out);
        Ok(())
    };
    if ctx.sig_mode.is_py_type()
        && is_py_union_type_node(node, ctx.src, ctx.spec.comment_kinds)
        && let Some(tokens) =
            build_py_union_tokens(node, ctx.src, ctx.spec.comment_kinds, |m, b| {
                emit_sub(m, ctx, b)
            })?
    {
        sink.out.extend(tokens);
        return Ok(true);
    }
    if let Some(split) = split_py_annotated_doc(node, ctx.src, ctx.spec.comment_kinds) {
        let tokens = build_py_annotated_tokens(&split, |n, keep_ty, b| {
            let next_mode = if keep_ty && ctx.sig_mode.is_py_type() {
                SigMode::PyType
            } else {
                SigMode::Signature
            };
            emit_sub(
                n,
                NormContext {
                    sig_mode: next_mode,
                    ..ctx
                },
                b,
            )
        })?;
        sink.out.extend(tokens);
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
#[path = "../../../tests/unit/extractors/treesitter/normalize.rs"]
mod tests;
