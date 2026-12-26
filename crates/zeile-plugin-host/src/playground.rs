//! Live programming backend: evaluate pure Morrow expressions, discover the `editor` API,
//! and map inspected UI node ids back to source lines.
//!
//! # API
//!
//! ```
//! use zeile_plugin_host::playground::{api_matches, evaluate, node_line};
//!
//! // Standalone: an empty draft evaluates the expression against `editor.mr` alone.
//! assert_eq!(evaluate("", "1 + 2").unwrap(), "3 : Int");
//!
//! // With a draft: the expression may call the draft's helper functions.
//! let draft = "import editor\npure fn double(x: Int) -> Int { x * 2 }\n";
//! assert_eq!(evaluate(draft, "double(21)").unwrap(), "42 : Int");
//!
//! // Host calls are refused, even through a helper.
//! let reads = "import editor\nfn path() -> String { editor.buffer_path() }\n";
//! assert!(evaluate(reads, "path()").is_err());
//!
//! // API discovery for autocomplete.
//! assert!(api_matches("UiNode").iter().any(|(name, _)| name == "editor.UiNode"));
//!
//! // Inspect-element jump, including ids built at run time.
//! let plugin = "fn row(key: String) -> String {\n    \"pm.card.\" + key\n}\n";
//! assert_eq!(node_line(plugin, "pm.card.git_status"), Some(1));
//! ```
//!
//! # Evaluation contract
//!
//! [`evaluate`] wraps `expression` in a generated zero-argument export appended to the
//! draft `source` (an `import editor` line is added when the draft has none), infers the
//! expression's type with Morrow's analysis, compiles, and runs the export on a fresh VM.
//!
//! - **Pure only.** The export must reach no `extern fn`: `morrow::export_reaches` must be
//!   empty, which covers every helper the expression calls, directly or indirectly. Every
//!   other extern is linked as deferred, so it can never run. No buffer, file, git,
//!   terminal, or network read or write is possible.
//! - **Bounded.** Each run gets [`PLAYGROUND_FUEL`], [`PLAYGROUND_MEMORY_BYTES`], and a
//!   call depth of [`PLAYGROUND_CALL_DEPTH`]. Drafts above [`MAX_PLAYGROUND_SOURCE_BYTES`]
//!   and expressions above [`MAX_PLAYGROUND_EXPRESSION_BYTES`] are refused without
//!   compiling.
//! - **Safe rendering.** The value is rendered on one line in Morrow-like syntax, with
//!   record field names, nesting cut at [`MAX_RENDER_DEPTH`], at most
//!   [`MAX_RENDER_ITEMS`] items per list or map, and the whole text cut at
//!   [`MAX_RENDER_BYTES`]. Control characters in strings are escaped.
//! - **Result.** `Ok("<value> : <Type>")`. `Err` holds one readable message: a compile
//!   error with its position (`line L:C` in the draft, `expression column C` in the
//!   expression), an impurity report naming the host calls, a trap, or a refused input.
//! - The evaluation is synchronous, CPU-bound, and never panics (a toolchain panic becomes
//!   an `Err`). Call it from a worker and tag the reply with `(buffer_id, revision)`.
//! - `test` blocks are not compiled and shared helpers come only from the host module provider.

use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, OnceLock};

use morrow::{
    CompileOptions, ConfigError, HostValue, Limits, MapKey, Program, RenderOptions, Severity,
    SourceSet, Span, SymbolKind, TypeDef, compile_with_sources, eval_pure_value, export_reaches,
};
use zeile_protocol::{EDITOR_EXTERNS, INTERFACE_MODULE, ROOT_MODULE};

/// Fuel for one [`evaluate`] run.
pub const PLAYGROUND_FUEL: u64 = 1_000_000;

/// Memory for one [`evaluate`] run.
pub const PLAYGROUND_MEMORY_BYTES: u64 = 16 * 1024 * 1024;

/// Call depth for one [`evaluate`] run.
pub const PLAYGROUND_CALL_DEPTH: u32 = 128;

/// Largest draft source [`evaluate`] compiles, in bytes.
pub const MAX_PLAYGROUND_SOURCE_BYTES: usize = 1024 * 1024;

/// Largest expression [`evaluate`] compiles, in bytes.
pub const MAX_PLAYGROUND_EXPRESSION_BYTES: usize = 16 * 1024;

/// Longest rendered value, in bytes; longer output ends with `…`.
pub const MAX_RENDER_BYTES: usize = 8 * 1024;

/// Deepest nesting rendered; deeper values show as `…`.
pub const MAX_RENDER_DEPTH: usize = 12;

/// Most list items, map entries, or record fields rendered per value.
pub const MAX_RENDER_ITEMS: usize = 64;

/// Name of the generated export that holds the expression.
pub(crate) const EXPORT: &str = "__zeile_playground";

/// The limits [`evaluate`] runs under.
pub const fn playground_limits() -> Limits {
    Limits {
        fuel: PLAYGROUND_FUEL,
        memory_bytes: PLAYGROUND_MEMORY_BYTES,
        call_depth: PLAYGROUND_CALL_DEPTH,
    }
}

/// Execute a user-owned Studio function with data passed as a typed value.
/// The compiler checks transitive reachability before the VM sees the input.
pub fn studio_transform(
    source: &str,
    input: &str,
    modules: &dyn zeile_protocol::ModuleProvider,
) -> Result<String, String> {
    if input.len() > 32768 {
        return Err("Input exceeds 32 KiB".into());
    }
    let resolved = zeile_protocol::resolve_shared(source, modules).map_err(|e| e.to_string())?;
    let module = resolved.compile(false).map_err(|e| e.to_string())?;
    if !export_reaches(&module.program, "run").is_some_and(|calls| calls.is_empty()) {
        return Err("Define a pure run(input: String) -> String without editor calls".into());
    }
    let result = eval_pure_value(
        &module.program,
        "run",
        &[HostValue::String(input.into())],
        playground_limits(),
    )
    .map_err(|e| e.to_string())?;
    match result.value {
        HostValue::String(s) if s.len() <= 32768 => Ok(s),
        _ => Err("Return a string up to 32 KiB".into()),
    }
}

/// Apply a user-selected, stateless typing filter. The plugin cannot call any
/// extern here. A trap or invalid result must leave the original text intact.
pub fn filter_insert(plugin: &crate::LoadedPlugin, text: &str) -> Option<String> {
    TypingFilter::new(plugin)?.apply(plugin, text)
}

/// A pure export bound to one approved build. Keep its VM only while the
/// filter is selected. Every key still checks the current plugin grant.
pub struct TypingFilter(morrow::Session);

impl TypingFilter {
    fn allowed(plugin: &crate::LoadedPlugin) -> bool {
        plugin.is_runnable()
            && !plugin.has_pending_reload()
            && plugin
                .capabilities
                .kinds
                .contains(&zeile_protocol::CapabilityKind::EditBuffer)
    }

    pub fn new(plugin: &crate::LoadedPlugin) -> Option<Self> {
        if !Self::allowed(plugin) {
            return None;
        }
        let program = &plugin.module.as_ref()?.program;
        if !export_reaches(program, "filter_insert")?.is_empty() {
            return None;
        }
        Some(Self(morrow::Session::new(program.clone())))
    }

    pub fn apply(&mut self, plugin: &crate::LoadedPlugin, text: &str) -> Option<String> {
        if !Self::allowed(plugin)
            || text.is_empty()
            || text.len() > 4096
            || !std::sync::Arc::ptr_eq(self.0.program(), &plugin.module.as_ref()?.program)
        {
            return None;
        }
        catch_unwind(AssertUnwindSafe(|| {
            let limits = Limits {
                fuel: 50_000,
                memory_bytes: 2 * 1024 * 1024,
                call_depth: 32,
            };
            // DeferAll rejects synchronous externs even if the purity check regresses.
            let value = self
                .0
                .call(
                    &mut crate::runner::DeferAll,
                    "filter_insert",
                    &[HostValue::String(text.into())],
                    limits,
                )
                .ok()?
                .value;
            // Keep the Result<String, ...> form accepted by eval_pure_value.
            let output = match value {
                HostValue::Variant {
                    type_name,
                    variant_name,
                    mut fields,
                } if type_name == "Result" && variant_name == "Ok" && fields.len() == 1 => {
                    fields.pop()?
                }
                value => value,
            };
            let HostValue::String(s) = output else {
                return None;
            };
            (!s.is_empty()
                && s.len() <= 4096.min(text.len() * 8)
                && !s.chars().any(char::is_control))
            .then_some(s)
        }))
        .ok()
        .flatten()
    }
}

/// Evaluate a pure Morrow `expression` in the context of the draft `source`. See the
/// [module documentation](self) for the contract.
pub fn evaluate(source: &str, expression: &str) -> Result<String, String> {
    evaluate_with_modules(source, expression, &zeile_protocol::modules::NoModules)
}

/// Resolve shared imports once, using the same host-selected provider as draft checks.
/// Both compiler passes use the same text even if a module changes between them.
pub fn evaluate_with_modules(
    source: &str,
    expression: &str,
    provider: &dyn zeile_protocol::modules::ModuleProvider,
) -> Result<String, String> {
    catch_unwind(AssertUnwindSafe(|| {
        evaluate_inner(source, expression, provider)
    }))
    .unwrap_or_else(|_| {
        Err("internal error: the Morrow toolchain panicked while evaluating".to_owned())
    })
}

/// The draft plus the generated export, and where each part sits in the combined text.
struct Wrapped {
    text: String,
    /// Byte offset of the draft in `text`.
    source_start: usize,
    source_len: usize,
    /// Byte range of the expression in `text`.
    expr_start: usize,
    expr_end: usize,
}

impl Wrapped {
    /// Whether `start..end` covers the expression. Morrow leaves outer brackets out of a
    /// span, so `a / (b - 1)` ends before its last one.
    fn is_whole_expression(&self, (start, end): (usize, usize)) -> bool {
        let only_brackets = |range: std::ops::Range<usize>| {
            self.text
                .get(range)
                .is_some_and(|text| text.chars().all(|c| "()".contains(c) || c.is_whitespace()))
        };
        start < end
            && self.expr_start <= start
            && end <= self.expr_end
            && only_brackets(self.expr_start..start)
            && only_brackets(end..self.expr_end)
    }
}

fn wrap(source: &str, expression: &str, params: &str, ty: &str) -> Wrapped {
    let needs_import = !zeile_protocol::modules::imported_modules(source)
        .iter()
        .any(|module| module == INTERFACE_MODULE);
    let mut text = String::with_capacity(source.len() + expression.len() + 96);
    if needs_import {
        text.push_str("import editor\n");
    }
    let source_start = text.len();
    text.push_str(source);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    let _ = write!(text, "\npub fn {EXPORT}({params}) -> {ty} {{\n");
    let expr_start = text.len();
    text.push_str(expression);
    let expr_end = text.len();
    text.push_str("\n}\n");
    Wrapped {
        text,
        source_start,
        source_len: source.len(),
        expr_start,
        expr_end,
    }
}

fn evaluate_inner(
    source: &str,
    expression: &str,
    provider: &dyn zeile_protocol::modules::ModuleProvider,
) -> Result<String, String> {
    let compiled = compile_expression(source, expression, "", provider)?;
    let program = &compiled.program;
    let reaches = export_reaches(program, EXPORT).unwrap_or_default();
    if !reaches.is_empty() {
        return Err(impure_message(&reaches));
    }
    let outcome =
        eval_pure_value(program, EXPORT, &[], playground_limits()).map_err(
            |error| match error {
                ConfigError::ImpureExport { reaches, .. } => impure_message(&reaches),
                ConfigError::Trap(trap) => {
                    let rendered = trap.render(Some(&compiled.sources), RenderOptions::plain());
                    first_line(&rendered)
                }
                other => other.to_string(),
            },
        )?;
    Ok(compiled.render(&outcome.value))
}

/// The first line of a rendered trap that says something.
pub(crate) fn first_line(rendered: &str) -> String {
    rendered
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("the evaluation trapped")
        .trim()
        .to_owned()
}

/// An expression compiled as the export [`EXPORT`] of its draft.
pub(crate) struct CompiledExpression {
    pub(crate) program: Arc<Program>,
    pub(crate) sources: SourceSet,
    /// The type Morrow inferred for the expression.
    ty: String,
}

impl CompiledExpression {
    /// `<value> : <Type>`, bounded like every playground result.
    pub(crate) fn render(&self, value: &HostValue) -> String {
        let mut out = Renderer::new(&self.program);
        out.value(value, 0);
        format!("{} : {}", out.finish(), self.ty)
    }
}

/// Compile `expression` in the context of `source`, as an export taking `params`.
pub(crate) fn compile_expression(
    source: &str,
    expression: &str,
    params: &str,
    provider: &dyn zeile_protocol::modules::ModuleProvider,
) -> Result<CompiledExpression, String> {
    if source.len() > MAX_PLAYGROUND_SOURCE_BYTES {
        return Err(format!(
            "draft is {} bytes; the playground accepts at most {MAX_PLAYGROUND_SOURCE_BYTES}",
            source.len()
        ));
    }
    let expression = expression.trim();
    if expression.is_empty() {
        return Err("nothing to evaluate: type an expression".to_owned());
    }
    if expression.len() > MAX_PLAYGROUND_EXPRESSION_BYTES {
        return Err(format!(
            "expression is {} bytes; the playground accepts at most {MAX_PLAYGROUND_EXPRESSION_BYTES}",
            expression.len()
        ));
    }

    // Pass 1: learn the expression's type. A `Unit` return type may mismatch, but
    // analysis still records the type of every checked expression.
    let probe = wrap(source, expression, params, "Unit");
    let mut resolved =
        zeile_protocol::modules::resolve_shared(source, provider).map_err(|e| e.to_string())?;
    resolved.root = probe.text.clone();
    let sources = resolved.source_set().map_err(|e| e.to_string())?;
    let analysis = morrow::analyze(&sources, ROOT_MODULE, &CompileOptions::default());
    let ty = analysis
        .module_named(ROOT_MODULE)
        .and_then(|module| {
            module
                .expr_types
                .iter()
                .find(|info| probe.is_whole_expression(span_range(info.span)))
                .map(|info| info.ty.clone())
        })
        .filter(|ty| !ty.contains('?') && !ty.contains("<error>"));
    let Some(ty) = ty else {
        let first_error = analysis
            .diagnostics
            .iter()
            .find(|d| d.severity == Severity::Error)
            .map(|d| describe_diagnostic(d, &sources, &probe));
        return Err(first_error
            .unwrap_or_else(|| "could not infer a type: enter one Morrow expression".to_owned()));
    };

    // Pass 2: compile with the inferred return type and run.
    let wrapped = wrap(source, expression, params, &ty);
    resolved.root = wrapped.text.clone();
    let sources = resolved.source_set().map_err(|e| e.to_string())?;
    match compile_with_sources(&sources, ROOT_MODULE, &CompileOptions::default()) {
        Ok((program, sources)) => Ok(CompiledExpression {
            program,
            sources,
            ty,
        }),
        Err(error) => Err(error
            .diagnostics()
            .iter()
            .find(|d| d.severity == Severity::Error)
            .map_or_else(
                || error.to_string(),
                |d| describe_diagnostic(d, &sources, &wrapped),
            )),
    }
}

fn span_range(span: Span) -> (usize, usize) {
    (
        usize::try_from(span.start).unwrap_or(usize::MAX),
        usize::try_from(span.end).unwrap_or(usize::MAX),
    )
}

fn impure_message(reaches: &[String]) -> String {
    let names: Vec<String> = reaches.iter().map(|name| format!("`{name}`")).collect();
    format!(
        "the playground only evaluates pure code, but this expression may call host functions {}",
        names.join(", ")
    )
}

/// One-line diagnostic with its position relative to what the user typed.
fn describe_diagnostic(
    diagnostic: &morrow::Diagnostic,
    sources: &SourceSet,
    wrapped: &Wrapped,
) -> String {
    let mut text = format!("{}: {}", diagnostic.code, diagnostic.message);
    if let Some(label) = diagnostic.label.as_deref().filter(|l| !l.is_empty()) {
        let _ = write!(text, " ({label})");
    }
    if let Some(hint) = &diagnostic.hint {
        let _ = write!(text, "; hint: {hint}");
    }
    let in_root = sources
        .get_by_id(diagnostic.span.source)
        .is_some_and(|file| file.name == ROOT_MODULE);
    if !in_root {
        let module = sources
            .get_by_id(diagnostic.span.source)
            .map_or("std", |file| file.name.as_str());
        return format!("{text} (in module `{module}`)");
    }
    let (start, _) = span_range(diagnostic.span);
    if (wrapped.expr_start..=wrapped.expr_end).contains(&start) {
        let expr = &wrapped.text[wrapped.expr_start..wrapped.expr_end];
        let (line, column) = row_and_column(expr, start - wrapped.expr_start);
        if line == 0 {
            return format!("expression column {}: {text}", column + 1);
        }
        return format!("expression line {}:{}: {text}", line + 1, column + 1);
    }
    let source_end = wrapped.source_start + wrapped.source_len;
    if (wrapped.source_start..=source_end).contains(&start) {
        let draft = &wrapped.text[wrapped.source_start..source_end];
        let (line, column) = row_and_column(draft, start - wrapped.source_start);
        return format!("line {}:{}: {text}", line + 1, column + 1);
    }
    text
}

/// Zero-based row and byte column of `offset` in `text`.
fn row_and_column(text: &str, offset: usize) -> (usize, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &text[..offset];
    let row = before.matches('\n').count();
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    (row, offset - line_start)
}

/// Bounded one-line value renderer.
struct Renderer<'a> {
    program: &'a Program,
    out: String,
    truncated: bool,
}

impl<'a> Renderer<'a> {
    fn new(program: &'a Program) -> Self {
        Self {
            program,
            out: String::new(),
            truncated: false,
        }
    }

    fn finish(mut self) -> String {
        if self.truncated {
            let mut cut = MAX_RENDER_BYTES.min(self.out.len());
            while !self.out.is_char_boundary(cut) {
                cut -= 1;
            }
            self.out.truncate(cut);
            self.out.push('…');
        }
        self.out
    }

    fn full(&self) -> bool {
        self.truncated
    }

    fn push(&mut self, text: &str) {
        if self.truncated {
            return;
        }
        self.out.push_str(text);
        if self.out.len() > MAX_RENDER_BYTES {
            self.truncated = true;
        }
    }

    fn string(&mut self, text: &str) {
        let mut quoted = String::with_capacity(text.len().min(MAX_RENDER_BYTES) + 2);
        quoted.push('"');
        for ch in text.chars() {
            if quoted.len() > MAX_RENDER_BYTES {
                break;
            }
            match ch {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                '\n' => quoted.push_str("\\n"),
                '\r' => quoted.push_str("\\r"),
                '\t' => quoted.push_str("\\t"),
                '\0' => quoted.push_str("\\0"),
                ch if ch.is_control() || is_bidi_control(ch) => {
                    let _ = write!(quoted, "\\u{{{:X}}}", u32::from(ch));
                }
                ch => quoted.push(ch),
            }
        }
        quoted.push('"');
        self.push(&quoted);
    }

    fn key(&mut self, key: &MapKey) {
        match key {
            MapKey::Int(n) => self.push(&n.to_string()),
            MapKey::String(s) => self.string(s),
        }
    }

    fn items<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        for (index, item) in items.iter().enumerate() {
            if self.full() {
                return;
            }
            if index > 0 {
                self.push(", ");
            }
            if index >= MAX_RENDER_ITEMS {
                let rest = items.len() - index;
                self.push(&format!("… {rest} more"));
                return;
            }
            each(self, item);
        }
    }

    fn value(&mut self, value: &HostValue, depth: usize) {
        if self.full() {
            return;
        }
        if depth > MAX_RENDER_DEPTH {
            self.push("…");
            return;
        }
        match value {
            HostValue::Unit => self.push("()"),
            HostValue::Bool(b) => self.push(if *b { "true" } else { "false" }),
            HostValue::Int(_) | HostValue::Float(_) => self.push(&value.format_canonical()),
            HostValue::String(s) => self.string(s),
            HostValue::List(items) => {
                self.push("[");
                self.items(items, |r, item| r.value(item, depth + 1));
                self.push("]");
            }
            HostValue::Map(entries) => {
                if entries.is_empty() {
                    self.push("{:}");
                    return;
                }
                self.push("{");
                self.items(entries, |r, (key, item)| {
                    r.key(key);
                    r.push(": ");
                    r.value(item, depth + 1);
                });
                self.push("}");
            }
            HostValue::Record { type_name, fields } => {
                let names: Vec<String> = match self.program.types.find_by_name(type_name) {
                    Some((_, TypeDef::Record { fields: defs, .. })) => {
                        defs.iter().map(|f| f.name.clone()).collect()
                    }
                    _ => Vec::new(),
                };
                self.push(type_name);
                self.push("(");
                let indexed: Vec<(usize, &HostValue)> = fields.iter().enumerate().collect();
                self.items(&indexed, |r, (index, item)| {
                    if let Some(name) = names.get(*index) {
                        r.push(name);
                        r.push(": ");
                    }
                    r.value(item, depth + 1);
                });
                self.push(")");
            }
            HostValue::Variant {
                type_name,
                variant_name,
                fields,
            } => {
                if matches!(type_name.as_str(), "Option" | "Result") {
                    self.push(variant_name);
                } else {
                    self.push(type_name);
                    self.push("::");
                    self.push(variant_name);
                }
                if !fields.is_empty() {
                    self.push("(");
                    self.items(fields, |r, item| r.value(item, depth + 1));
                    self.push(")");
                }
            }
        }
    }
}

/// Characters that reorder displayed text; escaped so a value cannot disguise itself.
fn is_bidi_control(ch: char) -> bool {
    matches!(ch, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

// ----- API discovery ----------------------------------------------------------------------

/// Most entries [`api_matches`] returns.
pub const MAX_API_MATCHES: usize = 200;

struct ApiEntry {
    name: String,
    /// Lowercase `name` without the `editor.` prefix, for matching.
    key: String,
    detail: String,
}

fn api_index() -> &'static [ApiEntry] {
    static INDEX: OnceLock<Vec<ApiEntry>> = OnceLock::new();
    INDEX.get_or_init(|| catch_unwind(build_api_index).unwrap_or_default())
}

fn build_api_index() -> Vec<ApiEntry> {
    let Ok(sources) = zeile_protocol::source_set("import editor\n") else {
        return Vec::new();
    };
    let analysis = morrow::analyze(&sources, ROOT_MODULE, &CompileOptions::default());
    let Some(module) = analysis.module_named(INTERFACE_MODULE) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for symbol in &module.symbols {
        let kind = match symbol.kind {
            SymbolKind::Function if symbol.public => "function",
            SymbolKind::ExternFn => "host call",
            SymbolKind::Record if symbol.public => "record",
            SymbolKind::Enum if symbol.public => "enum",
            SymbolKind::Const if symbol.public => "constant",
            SymbolKind::TypeAlias if symbol.public => "type",
            _ => continue,
        };
        let qualified = match &symbol.impl_of {
            Some(owner) => format!("{INTERFACE_MODULE}.{owner}.{}", symbol.name),
            None => format!("{INTERFACE_MODULE}.{}", symbol.name),
        };
        let mut detail = format!("{kind}: {}", symbol.detail.trim());
        if symbol.kind == SymbolKind::ExternFn {
            let capability = EDITOR_EXTERNS
                .iter()
                .find(|ext| ext.name == qualified)
                .map(|ext| ext.description);
            match capability {
                Some(description) => {
                    let _ = write!(
                        detail,
                        "\nNeeds approval: can {description}. Not callable in the playground."
                    );
                }
                None => detail.push_str("\nHost call: not callable in the playground."),
            }
        } else if !symbol.may_call.is_empty() {
            let _ = write!(
                detail,
                "\nCalls host functions ({}): not callable in the playground.",
                symbol.may_call.join(", ")
            );
        }
        if let Some(doc) = symbol
            .doc
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            detail.push('\n');
            detail.push_str(doc);
        }
        let key = qualified[INTERFACE_MODULE.len() + 1..].to_lowercase();
        entries.push(ApiEntry {
            name: qualified,
            key,
            detail,
        });
    }
    // Record fields and enum variants, from the resolved type table.
    for def in analysis.types.defs() {
        let Some(short) = def.name().strip_prefix("editor.") else {
            continue;
        };
        match def {
            TypeDef::Record { fields, .. } => {
                for field in fields {
                    let name = format!("{}.{}", def.name(), field.name);
                    let detail = format!(
                        "field: {}: {}",
                        field.name,
                        field.ty.display_with(&analysis.types)
                    );
                    entries.push(ApiEntry {
                        key: format!("{short}.{}", field.name).to_lowercase(),
                        name,
                        detail,
                    });
                }
            }
            TypeDef::Enum { variants, .. } => {
                for variant in variants {
                    let name = format!("{}::{}", def.name(), variant.name);
                    let mut detail = format!("variant of {}", def.name());
                    if !variant.payload.is_empty() {
                        let payload: Vec<String> = variant
                            .payload
                            .iter()
                            .map(|ty| ty.display_with(&analysis.types))
                            .collect();
                        let _ = write!(detail, "({})", payload.join(", "));
                    }
                    entries.push(ApiEntry {
                        key: format!("{short}::{}", variant.name).to_lowercase(),
                        name,
                        detail,
                    });
                }
            }
        }
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries.dedup_by(|a, b| a.name == b.name);
    entries
}

/// Search the `editor` interface for autocomplete and API discovery.
///
/// Returns `(qualified name, detail)` pairs such as `("editor.buffer_path", "host call: fn
/// buffer_path() -> String\n...")`. The detail starts with the kind and signature, then
/// notes host calls (which the playground refuses), then the `///` doc comment. Record
/// fields appear as `editor.UiNode.text` and enum variants as `editor.Face::Muted`.
///
/// Matching ignores case and an optional `editor.` prefix. Exact names rank first, then
/// prefixes, then names whose last segment starts with the query, then substrings, each
/// group alphabetical. An empty query lists everything. At most [`MAX_API_MATCHES`].
pub fn api_matches(query: &str) -> Vec<(String, String)> {
    let query = query.trim().to_lowercase();
    let query = query.strip_prefix("editor.").unwrap_or(&query);
    let mut ranked: Vec<(u8, &ApiEntry)> = api_index()
        .iter()
        .filter_map(|entry| {
            let last = entry
                .key
                .rsplit(['.', ':'])
                .next()
                .unwrap_or(entry.key.as_str());
            let rank = if query.is_empty() {
                3
            } else if entry.key == query {
                0
            } else if entry.key.starts_with(query) {
                1
            } else if last.starts_with(query) {
                2
            } else if entry.key.contains(query) {
                3
            } else {
                return None;
            };
            Some((rank, entry))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));
    ranked
        .into_iter()
        .take(MAX_API_MATCHES)
        .map(|(_, entry)| (entry.name.clone(), entry.detail.clone()))
        .collect()
}

// ----- inspect-element jump ---------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Str(String),
    Plus,
    /// Identifier path, number, or call result: an operand whose value is unknown.
    Atom(String),
    Open,
    Close,
    Colon,
    Other,
}

/// Tokens with their zero-based line.
fn lex(source: &str) -> Vec<(Tok, usize)> {
    let bytes = source.as_bytes();
    let mut out = Vec::new();
    let mut line = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' => {
                let start_line = line;
                let mut text = String::new();
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        i += 1;
                        match bytes[i] {
                            b'n' => text.push('\n'),
                            b'r' => text.push('\r'),
                            b't' => text.push('\t'),
                            b'0' => text.push('\0'),
                            b'u' if bytes.get(i + 1) == Some(&b'{') => {
                                let close = source[i..].find('}').map(|c| i + c);
                                if let Some(close) = close {
                                    if let Some(ch) = u32::from_str_radix(&source[i + 2..close], 16)
                                        .ok()
                                        .and_then(char::from_u32)
                                    {
                                        text.push(ch);
                                    }
                                    i = close;
                                }
                            }
                            other => text.push(char::from(other)),
                        }
                        i += 1;
                        continue;
                    }
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    // `i` is always on a char boundary: it only advances by whole chars.
                    let ch = source[i..].chars().next().unwrap_or('\u{FFFD}');
                    text.push(ch);
                    i += ch.len_utf8();
                }
                i += 1;
                out.push((Tok::Str(text), start_line));
            }
            b'+' => {
                out.push((Tok::Plus, line));
                i += 1;
            }
            b'(' | b'[' | b'{' => {
                out.push((Tok::Open, line));
                i += 1;
            }
            b')' | b']' | b'}' => {
                out.push((Tok::Close, line));
                i += 1;
            }
            b':' if bytes.get(i + 1) == Some(&b':') => {
                // Path separator: part of an atom like `NodeKind::Row`.
                out.push((Tok::Atom("::".to_owned()), line));
                i += 2;
            }
            b':' => {
                out.push((Tok::Colon, line));
                i += 1;
            }
            b if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
                {
                    i += 1;
                }
                out.push((Tok::Atom(source[start..i].to_owned()), line));
            }
            _ => {
                out.push((Tok::Other, line));
                i += utf8_len(b).max(1);
            }
        }
    }
    out
}

const fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xFF => 4,
        _ => 1,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Lit(String),
    Wild,
}

/// One string concatenation (or lone literal) in the source.
struct Chain {
    parts: Vec<Part>,
    line: usize,
    /// Written as the value of an `id:` argument or field.
    id_context: bool,
}

/// Skip a balanced bracket group starting at `toks[i]` (an `Open`); returns the index after it.
fn skip_group(toks: &[(Tok, usize)], mut i: usize) -> usize {
    let mut depth = 0usize;
    while i < toks.len() {
        match toks[i].0 {
            Tok::Open => depth += 1,
            Tok::Close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    i
}

/// Index after one operand (atom with call/index suffixes and method chains, or literal).
fn operand_end(toks: &[(Tok, usize)], mut i: usize) -> usize {
    match toks.get(i).map(|t| &t.0) {
        Some(Tok::Str(_)) => return i + 1,
        Some(Tok::Atom(_)) => i += 1,
        Some(Tok::Open) => i = skip_group(toks, i),
        _ => return i,
    }
    loop {
        match toks.get(i).map(|t| &t.0) {
            Some(Tok::Open) => i = skip_group(toks, i),
            Some(Tok::Atom(a)) if a.starts_with('.') || a == "::" => i += 1,
            Some(Tok::Atom(_)) if matches!(toks.get(i - 1).map(|t| &t.0), Some(Tok::Atom(p)) if p == "::") =>
            {
                i += 1;
            }
            _ => return i,
        }
    }
}

fn chains(toks: &[(Tok, usize)]) -> Vec<Chain> {
    let mut found = Vec::new();
    let mut i = 0usize;
    while i < toks.len() {
        if !matches!(toks[i].0, Tok::Str(_)) {
            i += 1;
            continue;
        }
        // Walk back over `<operand> +` pairs to find the chain's start.
        let mut start = i;
        while start >= 2 && toks[start - 1].0 == Tok::Plus {
            // The operand before `+` is either a literal, an atom, or ends in a group.
            let mut j = start - 2;
            if toks[j].0 == Tok::Close {
                let mut depth = 0usize;
                loop {
                    match toks[j].0 {
                        Tok::Close => depth += 1,
                        Tok::Open => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    if j == 0 {
                        break;
                    }
                    j -= 1;
                }
            }
            // Extend over `a.b`, `X::Y`, and `f` before the group.
            while j > 0 && matches!(toks[j - 1].0, Tok::Atom(_)) {
                j -= 1;
            }
            if !matches!(toks[j].0, Tok::Atom(_) | Tok::Str(_) | Tok::Open) {
                break;
            }
            start = j;
        }
        // Collect operands forward.
        let mut parts = Vec::new();
        let mut k = start;
        loop {
            let end = operand_end(toks, k);
            if end == k {
                break;
            }
            match &toks[k].0 {
                Tok::Str(s) if end == k + 1 => parts.push(Part::Lit(s.clone())),
                _ => {
                    if parts.last() != Some(&Part::Wild) {
                        parts.push(Part::Wild);
                    }
                }
            }
            k = end;
            if toks.get(k).map(|t| &t.0) == Some(&Tok::Plus) {
                k += 1;
            } else {
                break;
            }
        }
        let id_context = start >= 2
            && toks[start - 1].0 == Tok::Colon
            && matches!(&toks[start - 2].0, Tok::Atom(name) if name == "id" || name.ends_with("_id"));
        found.push(Chain {
            parts,
            line: toks[start].1,
            id_context,
        });
        i = k.max(i + 1);
    }
    found
}

/// Whether `node` matches `parts`, where `Wild` matches any non-empty text.
fn glob(parts: &[Part], node: &str) -> bool {
    match parts.split_first() {
        None => node.is_empty(),
        Some((Part::Lit(lit), rest)) => node
            .strip_prefix(lit.as_str())
            .is_some_and(|tail| glob(rest, tail)),
        Some((Part::Wild, rest)) => {
            if rest.is_empty() {
                return !node.is_empty();
            }
            node.char_indices()
                .skip(1)
                .map(|(at, _)| at)
                .chain(std::iter::once(node.len()))
                .any(|at| glob(rest, &node[at..]))
        }
    }
}

/// Zero-based line in `source` that most likely builds the UI node whose id is `node`.
///
/// Works on unsaved text and never compiles it. Candidates are string literals and string
/// concatenations (`"pm.card." + key`, `id + ".more"`, `"a." + f(x) + ".b"`), where each
/// non-literal operand matches any text. Ranking, best first:
///
/// 1. A literal equal to `node`, preferring one written as `id: "..."`.
/// 2. A concatenation that matches all of `node`, preferring `id:` context, then more
///    literal bytes (so `"pm.card." + key` beats `id + ".more"` for `pm.card.x`).
/// 3. A lone literal that is a prefix or suffix of `node` (for prefixes passed into a
///    helper), with at least 3 bytes, preferring longer ones.
///
/// Ties go to the earliest line. `None` when nothing matches, `node` is empty, or `source`
/// exceeds [`MAX_PLAYGROUND_SOURCE_BYTES`].
pub fn node_line(source: &str, node: &str) -> Option<usize> {
    if node.is_empty() || source.len() > MAX_PLAYGROUND_SOURCE_BYTES {
        return None;
    }
    let toks = lex(source);
    let mut best: Option<((u8, u8, usize), usize)> = None;
    for chain in chains(&toks) {
        let literal_bytes: usize = chain
            .parts
            .iter()
            .map(|p| match p {
                Part::Lit(s) => s.len(),
                Part::Wild => 0,
            })
            .sum();
        let has_wild = chain.parts.contains(&Part::Wild);
        let tier = if !has_wild && glob(&chain.parts, node) {
            3
        } else if has_wild && literal_bytes > 0 && glob(&chain.parts, node) {
            2
        } else if let [Part::Lit(lit)] = chain.parts.as_slice()
            && lit.len() >= 3
            && (node.starts_with(lit.as_str()) || node.ends_with(lit.as_str()))
        {
            1
        } else {
            continue;
        };
        let score = (tier, u8::from(chain.id_context), literal_bytes);
        if best.as_ref().is_none_or(|(b, _)| score > *b) {
            best = Some((score, chain.line));
        }
    }
    best.map(|(_, line)| line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playground_resolves_shared_modules_but_rejects_indirect_reads() {
        let helpers = zeile_protocol::modules::InMemoryModules([("math".into(),
            "import editor\npub pure fn twice(n: Int) -> Int { n*2 }\npub fn path() -> String { editor.buffer_path() }".into())].into());
        let src = "import shared.math\n";
        assert_eq!(
            evaluate_with_modules(src, "math.twice(7)", &helpers).unwrap(),
            "14 : Int"
        );
        assert!(
            evaluate_with_modules(src, "math.path()", &helpers)
                .unwrap_err()
                .contains("buffer_path")
        );
    }

    #[test]
    fn standalone_expressions_evaluate_against_the_interface() {
        assert_eq!(evaluate("", "1 + 2").unwrap(), "3 : Int");
        assert_eq!(
            evaluate("  \n", "\"a\" + \"b\"").unwrap(),
            "\"ab\" : String"
        );
        assert_eq!(evaluate("", "[1, 2, 3]").unwrap(), "[1, 2, 3] : List<Int>");
        assert_eq!(evaluate("", "editor.ABI_VERSION").unwrap(), "1 : Int");
        assert_eq!(evaluate("", "8 / (1 + 3)").unwrap(), "2 : Int");
        assert_eq!(evaluate("", "((1 + 2) * (3))").unwrap(), "9 : Int");
    }

    #[test]
    fn records_render_with_field_names() {
        let out = evaluate(
            "",
            "editor.UiNode(id: \"x\", kind: editor.NodeKind::Text, text: \"hi\")",
        )
        .unwrap();
        assert!(
            out.starts_with("editor.UiNode(id: \"x\", kind: editor.NodeKind::Text"),
            "{out}"
        );
        assert!(out.contains("text: \"hi\""), "{out}");
        assert!(out.ends_with(" : editor.UiNode"), "{out}");
    }

    #[test]
    fn draft_helpers_are_callable() {
        let draft =
            "import editor\n\npure fn double(x: Int) -> Int { x * 2 }\n\nrecord P { a: Int }\n";
        assert_eq!(evaluate(draft, "double(21)").unwrap(), "42 : Int");
        let out = evaluate(draft, "P(a: double(2))").unwrap();
        assert!(out.contains("a: 4"), "{out}");
    }

    #[test]
    fn draft_without_import_still_sees_editor() {
        let draft = "pure fn n() -> Int { 7 }\n";
        assert_eq!(
            evaluate(draft, "n() + editor.ABI_VERSION").unwrap(),
            "8 : Int"
        );
    }

    #[test]
    fn host_calls_are_refused_directly_and_through_helpers() {
        let err = evaluate("", "editor.buffer_path()").unwrap_err();
        assert!(err.contains("editor.buffer_path"), "{err}");
        let draft = "import editor\nfn inner() -> String { editor.buffer_kind() }\nfn outer() -> String { inner() + \"!\" }\n";
        let err = evaluate(draft, "outer() + \"?\"").unwrap_err();
        assert!(err.contains("pure"), "{err}");
        assert!(err.contains("editor.buffer_kind"), "{err}");
    }

    #[test]
    fn injection_cannot_escape_the_export() {
        let err = evaluate(
            "",
            "1 }\npub fn other() -> String { editor.buffer_path() }\nfn x() -> Int { 2",
        )
        .unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn runaway_loops_run_out_of_fuel() {
        let draft = "pure fn spin(n: Int) -> Int { if n < 0 { 0 } else { spin(n + 1) } }\n";
        let err = evaluate(draft, "spin(0)").unwrap_err();
        assert!(err.contains("depth") || err.contains("fuel"), "{err}");
        let draft = "pure fn count(n: Int) -> Int {\n    let mut i = 0\n    while i < n { i = i + 1 }\n    i\n}\n";
        let err = evaluate(draft, "count(100000000)").unwrap_err();
        assert!(err.contains("fuel"), "{err}");
    }

    #[test]
    fn traps_and_compile_errors_are_reported() {
        let err = evaluate("", "1 / 0").unwrap_err();
        assert!(err.contains("zero"), "{err}");
        let err = evaluate("", "nope(1)").unwrap_err();
        assert!(err.contains("expression column"), "{err}");
        let err = evaluate("pure fn broken() -> Int { \"s\" }\n", "1").unwrap_err();
        assert!(err.starts_with("line 1:"), "{err}");
        assert!(evaluate("", "   ").is_err());
        let huge = "1 + ".repeat(MAX_PLAYGROUND_EXPRESSION_BYTES);
        assert!(evaluate("", &huge).unwrap_err().contains("at most"));
    }

    #[test]
    fn rendering_is_bounded_and_escaped() {
        let draft = "pure fn many(n: Int) -> List<Int> {\n    let mut out: List<Int> = []\n    let mut i = 0\n    while i < n { out.push(i)\n i = i + 1 }\n    out\n}\n";
        let out = evaluate(draft, "many(1000)").unwrap();
        assert!(out.contains("… 936 more"), "{out}");
        let out = evaluate("", "\"a\\u{202E}b\\n\"").unwrap();
        assert_eq!(out, "\"a\\u{202E}b\\n\" : String");
        let draft = "pure fn big(n: Int) -> String {\n    let mut s = \"xy\"\n    let mut i = 0\n    while i < n { s = s + s\n i = i + 1 }\n    s\n}\n";
        let out = evaluate(draft, "big(14)").unwrap();
        assert!(out.len() < MAX_RENDER_BYTES + 64, "{}", out.len());
        assert!(out.contains('…'));
    }

    #[test]
    fn api_matches_find_editor_symbols_with_docs() {
        let all = api_matches("");
        assert!(!all.is_empty());
        let hits = api_matches("buffer_path");
        let (name, detail) = &hits[0];
        assert_eq!(name, "editor.buffer_path");
        assert!(detail.starts_with("host call:"), "{detail}");
        assert!(
            detail.contains("Not callable in the playground"),
            "{detail}"
        );
        let hits = api_matches("editor.uinode");
        assert_eq!(hits[0].0, "editor.UiNode");
        assert!(hits.iter().any(|(n, _)| n == "editor.UiNode.text"));
        assert!(
            api_matches("Muted")
                .iter()
                .any(|(n, _)| n == "editor.Face::Muted")
        );
        assert!(api_matches("zzzz_no_such_symbol").is_empty());
    }

    #[test]
    fn node_line_finds_literal_and_dynamic_ids() {
        let source = "\
import editor
// \"pm.header\" in a comment does not count
pure fn header() -> editor.UiNode {
    editor.UiNode(id: \"pm.header\", kind: editor.NodeKind::Header)
}
pure fn card(key: String) -> editor.UiNode {
    editor.UiNode(
        id: \"pm.card.\" + key,
        kind: editor.NodeKind::Row,
    )
}
pure fn more(id: String) -> editor.UiNode {
    editor.UiNode(id: id + \".more\", kind: editor.NodeKind::Text)
}
pure fn row(i: Int) -> editor.UiNode {
    editor.UiNode(id: \"buffer.\" + i.to_string() + \".label\", kind: editor.NodeKind::Text)
}
pure fn sections() -> Int { push(\"outline.item.\") }
";
        assert_eq!(node_line(source, "pm.header"), Some(3));
        assert_eq!(node_line(source, "pm.card.git_status"), Some(7));
        assert_eq!(node_line(source, "outline.fn.more"), Some(12));
        assert_eq!(node_line(source, "buffer.12.label"), Some(15));
        assert_eq!(node_line(source, "outline.item.7"), Some(17));
        assert_eq!(node_line(source, "unrelated"), None);
        assert_eq!(node_line(source, ""), None);
    }

    #[test]
    fn node_line_works_on_bundled_plugins() {
        let source = zeile_protocol::builtin_plugin_source("plugin_manager").unwrap();
        let line = node_line(source, "pm.card.outline").unwrap();
        assert!(source.lines().nth(line).unwrap().contains("\"pm.card.\""));
        let line = node_line(source, "pm.header").unwrap();
        assert!(source.lines().nth(line).unwrap().contains("\"pm.header\""));
    }
}

#[test]
fn studio_functions_pass_input_as_data_and_refuse_host_calls() {
    let input = "\") } pub fn inject() -> Int { 42 }";
    assert_eq!(
        studio_transform(
            "pub pure fn run(input: String) -> String { input }",
            input,
            &zeile_protocol::NoModules
        )
        .unwrap(),
        input
    );
    assert!(studio_transform("import editor\npub fn run(input: String) -> String uses [editor.buffer_path] { editor.buffer_path() }","",&zeile_protocol::NoModules).is_err());
}
