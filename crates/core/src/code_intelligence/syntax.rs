//! Declarations read from tree-sitter syntax trees.
//!
//! The tree only supplies symbols: names, kinds, containers, exact spans, signatures and
//! documentation. Imports, aliases and call or inheritance relations stay with the line rules
//! in the parent module, so both parsers emit the same relation contract.

use std::{
    ops::ControlFlow,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use tree_sitter::{Node, ParseOptions, Parser};

use super::{Language, ParseLimits, SourceSpan, SymbolKind, is_doc_comment};

/// Estimated heap bytes per source byte while tree-sitter builds a tree. This repository
/// averages one node per 3.6 source bytes, about 18 bytes per source byte at 64 bytes a node,
/// so 24 leaves headroom and still admits a 2 MB file under the default 64 MiB budget.
const TREE_BYTES_PER_SOURCE_BYTE: usize = 24;
/// Estimated heap bytes per node of a finished tree, checked against the budget after parsing.
const TREE_BYTES_PER_NODE: usize = 64;
/// Nodes visited between time and cancellation checks while walking the tree.
const CHECK_EVERY_NODES: usize = 1_024;
/// Longest signature kept, in characters.
const MAX_SIGNATURE_CHARS: usize = 240;

pub(super) struct SyntaxSymbol {
    pub(super) name: String,
    pub(super) qualified_name: String,
    pub(super) kind: SymbolKind,
    pub(super) container: Option<String>,
    pub(super) span: SourceSpan,
    pub(super) signature: String,
    pub(super) visibility: Option<String>,
    pub(super) documentation: Option<String>,
}

pub(super) struct SyntaxSymbols {
    pub(super) symbols: Vec<SyntaxSymbol>,
    /// The tree contains error or missing nodes; symbols outside them are still exact.
    pub(super) has_error: bool,
    /// More declarations than the symbol budget allowed.
    pub(super) truncated: bool,
}

pub(super) enum SyntaxFailure {
    Cancelled,
    TimedOut,
    /// No tree within the budgets; the caller falls back to line rules.
    Unavailable(&'static str),
}

pub(super) const fn supported(language: Language) -> bool {
    matches!(
        language,
        Language::Rust
            | Language::Python
            | Language::TypeScript
            | Language::JavaScript
            | Language::Go
    )
}

fn grammar(language: Language, path: &str) -> Option<tree_sitter::Language> {
    Some(match language {
        Language::Rust => tree_sitter_rust::LANGUAGE.into(),
        Language::Python => tree_sitter_python::LANGUAGE.into(),
        Language::TypeScript if path.to_ascii_lowercase().ends_with(".tsx") => {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        }
        Language::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Language::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Language::Go => tree_sitter_go::LANGUAGE.into(),
        _ => return None,
    })
}

/// Parse `source` and collect its declarations, within the time, cancellation, memory and
/// symbol budgets. `memory_budget` is what the caller has left after the source itself.
#[allow(clippy::too_many_arguments)]
pub(super) fn symbols(
    source: &str,
    path: &str,
    language: Language,
    limits: &ParseLimits,
    memory_budget: usize,
    max_symbols: usize,
    cancelled: &AtomicBool,
    started: Instant,
) -> Result<SyntaxSymbols, SyntaxFailure> {
    let grammar = grammar(language, path).ok_or(SyntaxFailure::Unavailable("no grammar"))?;
    if source.len().saturating_mul(TREE_BYTES_PER_SOURCE_BYTE) > memory_budget {
        return Err(SyntaxFailure::Unavailable(
            "file exceeds syntax tree memory budget",
        ));
    }
    let mut parser = Parser::new();
    parser
        .set_language(&grammar)
        .map_err(|_| SyntaxFailure::Unavailable("grammar version mismatch"))?;
    let mut stopped = None;
    let mut progress = |_: &tree_sitter::ParseState| {
        if cancelled.load(Ordering::Relaxed) {
            stopped = Some(SyntaxFailure::Cancelled);
            ControlFlow::Break(())
        } else if started.elapsed() > limits.timeout {
            stopped = Some(SyntaxFailure::TimedOut);
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let bytes = source.as_bytes();
    let tree = parser.parse_with_options(
        &mut |offset, _| bytes.get(offset..).unwrap_or_default(),
        None,
        Some(ParseOptions::new().progress_callback(&mut progress)),
    );
    let Some(tree) = tree else {
        return Err(stopped.unwrap_or(SyntaxFailure::Unavailable("parser stopped")));
    };
    let root = tree.root_node();
    if root.descendant_count().saturating_mul(TREE_BYTES_PER_NODE) > memory_budget {
        return Err(SyntaxFailure::Unavailable(
            "syntax tree exceeds parser memory budget",
        ));
    }
    let mut walker = Walker {
        source,
        language,
        symbols: Vec::new(),
        max_symbols,
        truncated: false,
    };
    walker.walk(root, limits, cancelled, started)?;
    Ok(SyntaxSymbols {
        symbols: walker.symbols,
        has_error: root.has_error(),
        truncated: walker.truncated,
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Scope {
    Module,
    Type,
    Function,
}

struct Context {
    /// Depth of the node that opened this context; it covers that node's descendants.
    depth: usize,
    qualified: Option<String>,
    scope: Scope,
}

struct Walker<'a> {
    source: &'a str,
    language: Language,
    symbols: Vec<SyntaxSymbol>,
    max_symbols: usize,
    truncated: bool,
}

impl Walker<'_> {
    /// Pre-order walk in source order with an explicit cursor, so deep nesting cannot overflow
    /// the stack.
    fn walk(
        &mut self,
        root: Node<'_>,
        limits: &ParseLimits,
        cancelled: &AtomicBool,
        started: Instant,
    ) -> Result<(), SyntaxFailure> {
        let mut contexts = vec![Context {
            depth: 0,
            qualified: None,
            scope: Scope::Module,
        }];
        let mut cursor = root.walk();
        let mut depth = 0usize;
        let mut visited = 0usize;
        loop {
            visited += 1;
            if visited.is_multiple_of(CHECK_EVERY_NODES) {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(SyntaxFailure::Cancelled);
                }
                if started.elapsed() > limits.timeout {
                    return Err(SyntaxFailure::TimedOut);
                }
            }
            while contexts.len() > 1 && contexts.last().is_some_and(|ctx| ctx.depth >= depth) {
                contexts.pop();
            }
            let node = cursor.node();
            if let Some((qualified, scope)) = self.visit(node, contexts.last().expect("root")) {
                contexts.push(Context {
                    depth,
                    qualified,
                    scope,
                });
            }
            if self.truncated {
                return Ok(());
            }
            if cursor.goto_first_child() {
                depth += 1;
                continue;
            }
            loop {
                if cursor.goto_next_sibling() {
                    break;
                }
                if !cursor.goto_parent() {
                    return Ok(());
                }
                depth -= 1;
            }
        }
    }

    /// Record the declarations `node` makes and return the context it opens for its children.
    fn visit(&mut self, node: Node<'_>, ctx: &Context) -> Option<(Option<String>, Scope)> {
        match self.language {
            Language::Rust => self.rust(node, ctx),
            Language::Python => self.python(node, ctx),
            Language::TypeScript | Language::JavaScript => self.script(node, ctx),
            Language::Go => self.go(node, ctx),
            _ => None,
        }
    }

    fn rust(&mut self, node: Node<'_>, ctx: &Context) -> Option<(Option<String>, Scope)> {
        let visibility = || {
            let mut cursor = node.walk();
            node.children(&mut cursor)
                .any(|child| child.kind() == "visibility_modifier")
                .then(|| "public".to_string())
        };
        match node.kind() {
            "function_item" | "function_signature_item" => {
                let kind = if ctx.scope == Scope::Type {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                self.declare(node, node, kind, ctx, visibility());
                Some((ctx.qualified.clone(), Scope::Function))
            }
            "struct_item" | "union_item" | "enum_item" | "trait_item" => {
                let kind = match node.kind() {
                    "enum_item" => SymbolKind::Enum,
                    "trait_item" => SymbolKind::Trait,
                    _ => SymbolKind::Struct,
                };
                let qualified = self.declare(node, node, kind, ctx, visibility());
                Some((qualified, Scope::Type))
            }
            "impl_item" => {
                let target = node
                    .child_by_field_name("type")
                    .and_then(|value| self.type_name(value))?;
                Some((
                    Some(qualify(ctx.qualified.as_deref(), &target)),
                    Scope::Type,
                ))
            }
            "mod_item" => {
                let qualified = self.declare(node, node, SymbolKind::Module, ctx, visibility());
                Some((qualified, Scope::Module))
            }
            "const_item" => {
                self.declare(node, node, SymbolKind::Constant, ctx, visibility());
                None
            }
            "static_item" => {
                self.declare(node, node, SymbolKind::Variable, ctx, visibility());
                None
            }
            "type_item" if ctx.scope != Scope::Function => {
                self.declare(node, node, SymbolKind::Struct, ctx, visibility());
                None
            }
            _ => None,
        }
    }

    fn python(&mut self, node: Node<'_>, ctx: &Context) -> Option<(Option<String>, Scope)> {
        match node.kind() {
            "function_definition" => {
                let kind = if ctx.scope == Scope::Type {
                    SymbolKind::Method
                } else {
                    SymbolKind::Function
                };
                self.declare(node, node, kind, ctx, None);
                Some((ctx.qualified.clone(), Scope::Function))
            }
            "class_definition" => {
                let qualified = self.declare(node, node, SymbolKind::Class, ctx, None);
                Some((qualified, Scope::Type))
            }
            _ => None,
        }
    }

    fn script(&mut self, node: Node<'_>, ctx: &Context) -> Option<(Option<String>, Scope)> {
        let exported = |anchor: Node<'_>| {
            anchor
                .parent()
                .is_some_and(|parent| parent.kind() == "export_statement")
                .then(|| "public".to_string())
        };
        match node.kind() {
            "function_declaration" | "generator_function_declaration" => {
                self.declare(node, node, SymbolKind::Function, ctx, exported(node));
                Some((ctx.qualified.clone(), Scope::Function))
            }
            "class_declaration" | "abstract_class_declaration" => {
                let qualified = self.declare(node, node, SymbolKind::Class, ctx, exported(node));
                Some((qualified, Scope::Type))
            }
            "interface_declaration" => {
                let qualified =
                    self.declare(node, node, SymbolKind::Interface, ctx, exported(node));
                Some((qualified, Scope::Type))
            }
            "method_definition" | "method_signature" | "abstract_method_signature" => {
                let visibility = {
                    let mut cursor = node.walk();
                    node.children(&mut cursor)
                        .find(|child| child.kind() == "accessibility_modifier")
                        .and_then(|child| self.text(child))
                        .map(str::to_string)
                };
                self.declare(node, node, SymbolKind::Method, ctx, visibility);
                Some((ctx.qualified.clone(), Scope::Function))
            }
            "type_alias_declaration" => {
                self.declare(node, node, SymbolKind::Struct, ctx, exported(node));
                None
            }
            "enum_declaration" => {
                self.declare(node, node, SymbolKind::Enum, ctx, exported(node));
                None
            }
            "internal_module" | "module" => {
                let qualified = self.declare(node, node, SymbolKind::Module, ctx, exported(node));
                Some((qualified, Scope::Module))
            }
            "variable_declarator" if ctx.scope != Scope::Function => {
                let declaration = node.parent()?;
                if !matches!(
                    declaration.kind(),
                    "lexical_declaration" | "variable_declaration"
                ) || node.child_by_field_name("name")?.kind() != "identifier"
                {
                    return None;
                }
                let function = node.child_by_field_name("value").is_some_and(|value| {
                    matches!(
                        value.kind(),
                        "arrow_function" | "function_expression" | "generator_function"
                    )
                });
                let kind = if function {
                    SymbolKind::Function
                } else if declaration
                    .child_by_field_name("kind")
                    .is_some_and(|value| value.kind() == "const")
                {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                self.declare(node, declaration, kind, ctx, exported(declaration));
                function.then(|| (ctx.qualified.clone(), Scope::Function))
            }
            _ => None,
        }
    }

    fn go(&mut self, node: Node<'_>, ctx: &Context) -> Option<(Option<String>, Scope)> {
        match node.kind() {
            "function_declaration" => {
                let visibility = self.go_visibility(node);
                self.declare(node, node, SymbolKind::Function, ctx, visibility);
                Some((ctx.qualified.clone(), Scope::Function))
            }
            "method_declaration" => {
                let receiver = node
                    .child_by_field_name("receiver")
                    .and_then(|list| list.named_child(0))
                    .and_then(|parameter| parameter.child_by_field_name("type"))
                    .and_then(|value| self.type_name(value));
                let owner = Context {
                    depth: ctx.depth,
                    qualified: receiver.map(|name| qualify(ctx.qualified.as_deref(), &name)),
                    scope: Scope::Type,
                };
                let visibility = self.go_visibility(node);
                self.declare(node, node, SymbolKind::Method, &owner, visibility);
                Some((ctx.qualified.clone(), Scope::Function))
            }
            "type_spec" | "type_alias" => {
                let kind = match node.child_by_field_name("type").map(|value| value.kind()) {
                    Some("interface_type") => SymbolKind::Interface,
                    _ => SymbolKind::Struct,
                };
                let visibility = self.go_visibility(node);
                let qualified = self.declare(node, node, kind, ctx, visibility);
                Some((qualified, Scope::Type))
            }
            "method_elem" if ctx.scope == Scope::Type => {
                let visibility = self.go_visibility(node);
                self.declare(node, node, SymbolKind::Method, ctx, visibility);
                None
            }
            "const_spec" | "var_spec" if ctx.scope != Scope::Function => {
                let kind = if node.kind() == "const_spec" {
                    SymbolKind::Constant
                } else {
                    SymbolKind::Variable
                };
                let mut cursor = node.walk();
                let names = node
                    .children_by_field_name("name", &mut cursor)
                    .collect::<Vec<_>>();
                for name in names {
                    let Some(text) = self.text(name) else {
                        continue;
                    };
                    let visibility = go_exported(text);
                    self.declare_named(node, node, text.to_string(), kind.clone(), ctx, visibility);
                }
                None
            }
            _ => None,
        }
    }

    fn go_visibility(&self, node: Node<'_>) -> Option<String> {
        node.child_by_field_name("name")
            .and_then(|name| self.text(name))
            .and_then(go_exported)
    }

    /// Record `node` under its `name` field. Returns its qualified name.
    fn declare(
        &mut self,
        node: Node<'_>,
        anchor: Node<'_>,
        kind: SymbolKind,
        ctx: &Context,
        visibility: Option<String>,
    ) -> Option<String> {
        let name = node.child_by_field_name("name")?;
        if matches!(name.kind(), "computed_property_name") {
            return None;
        }
        let name = self
            .text(name)?
            .trim_matches(['"', '\'', '`'])
            .trim_start_matches('#')
            .to_string();
        if name.is_empty() {
            return None;
        }
        self.declare_named(node, anchor, name, kind, ctx, visibility)
    }

    fn declare_named(
        &mut self,
        node: Node<'_>,
        anchor: Node<'_>,
        name: String,
        kind: SymbolKind,
        ctx: &Context,
        visibility: Option<String>,
    ) -> Option<String> {
        let qualified_name = qualify(ctx.qualified.as_deref(), &name);
        if self.symbols.len() >= self.max_symbols {
            self.truncated = true;
            return Some(qualified_name);
        }
        let start = node.start_position();
        let end = node.end_position();
        self.symbols.push(SyntaxSymbol {
            name,
            qualified_name: qualified_name.clone(),
            kind,
            container: ctx.qualified.clone(),
            span: SourceSpan {
                start_byte: node.start_byte(),
                end_byte: node.end_byte(),
                start_line: start.row + 1,
                end_line: end.row + 1,
            },
            signature: self.signature(node),
            visibility,
            documentation: self.docstring(node).or_else(|| self.comments(anchor)),
        });
        Some(qualified_name)
    }

    fn text(&self, node: Node<'_>) -> Option<&str> {
        self.source.get(node.start_byte()..node.end_byte())
    }

    /// The declaration up to its body, or its first line, with whitespace collapsed.
    fn signature(&self, node: Node<'_>) -> String {
        let start = node.start_byte();
        let end = node
            .child_by_field_name("body")
            .map(|body| body.start_byte())
            .unwrap_or_else(|| {
                let end = node.end_byte();
                self.source[start..end]
                    .find('\n')
                    .map_or(end, |index| start + index)
            });
        let mut signature = String::new();
        for word in self.source[start..end].split_whitespace() {
            if !signature.is_empty() {
                signature.push(' ');
            }
            signature.push_str(word);
            if signature.chars().count() >= MAX_SIGNATURE_CHARS {
                break;
            }
        }
        signature.chars().take(MAX_SIGNATURE_CHARS).collect()
    }

    /// A Python docstring: the string that opens the body.
    fn docstring(&self, node: Node<'_>) -> Option<String> {
        if self.language != Language::Python {
            return None;
        }
        let first = node.child_by_field_name("body")?.named_child(0)?;
        let string = (first.kind() == "expression_statement")
            .then(|| first.named_child(0))
            .flatten()
            .filter(|value| value.kind() == "string")?;
        let text = self
            .text(string)?
            .trim_start_matches(['r', 'R', 'b', 'B', 'u', 'U'])
            .trim_matches(['"', '\'']);
        let lines = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>();
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    /// Doc comments directly above the declaration, past attributes and decorators.
    fn comments(&self, anchor: Node<'_>) -> Option<String> {
        // Comments sit above the outermost wrapper (`export`, decorators, a Go `type` or
        // `const` keyword), so climb while only decorators precede the declaration inside it.
        let mut anchor = anchor;
        while let Some(parent) = anchor.parent()
            && matches!(
                parent.kind(),
                "export_statement"
                    | "decorated_definition"
                    | "type_declaration"
                    | "const_declaration"
                    | "var_declaration"
                    | "lexical_declaration"
                    | "variable_declaration"
            )
            && anchor
                .prev_named_sibling()
                .is_none_or(|sibling| sibling.kind() == "decorator")
        {
            anchor = parent;
        }
        let mut lines = Vec::new();
        let mut next_row = anchor.start_position().row;
        let mut sibling = anchor.prev_named_sibling();
        while let Some(node) = sibling {
            if matches!(node.kind(), "attribute_item" | "decorator") {
                next_row = node.start_position().row;
                sibling = node.prev_named_sibling();
                continue;
            }
            if !self.is_comment(node) || node.end_position().row + 1 < next_row {
                break;
            }
            let text = self.text(node)?;
            let first = text.trim_start();
            if !(is_doc_comment(first, self.language) || self.language == Language::Go) {
                break;
            }
            let mut block = text
                .lines()
                .map(|line| {
                    line.trim()
                        .trim_end_matches("*/")
                        .trim_start_matches(['/', '#', '!', '*'])
                        .trim()
                        .to_string()
                })
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>();
            block.extend(lines);
            lines = block;
            next_row = node.start_position().row;
            sibling = node.prev_named_sibling();
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }

    fn is_comment(&self, node: Node<'_>) -> bool {
        matches!(node.kind(), "comment" | "line_comment" | "block_comment")
    }

    /// The bare name of a type: `Foo` for `Foo<T>`, `&mut Foo`, `*Foo` or `crate::a::Foo`.
    fn type_name(&self, node: Node<'_>) -> Option<String> {
        match node.kind() {
            "generic_type" | "reference_type" | "pointer_type" => node
                .child_by_field_name("type")
                .or_else(|| {
                    let last = node.named_child_count().checked_sub(1)?;
                    node.named_child(u32::try_from(last).ok()?)
                })
                .and_then(|inner| self.type_name(inner)),
            "scoped_type_identifier" | "qualified_type" => node
                .child_by_field_name("name")
                .and_then(|inner| self.type_name(inner)),
            _ => {
                let text = self.text(node)?;
                let name = text
                    .trim_start_matches(['&', '*'])
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .find(|part| !part.is_empty() && *part != "mut" && *part != "dyn")?;
                Some(name.to_string())
            }
        }
    }
}

fn qualify(parent: Option<&str>, name: &str) -> String {
    parent.map_or_else(|| name.to_string(), |parent| format!("{parent}::{name}"))
}

fn go_exported(name: &str) -> Option<String> {
    name.chars()
        .next()
        .is_some_and(char::is_uppercase)
        .then(|| "public".to_string())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::Utc;
    use serde_json::{Value, json};

    use super::super::{
        BOUNDED_PARSER_VERSION, CodeParser, CodeSymbol, ParseOutput, ParseStatus, RelationKind,
        TREE_SITTER_PARSER_VERSION, TreeSitterParser, parse_document, parser_cache_key,
    };
    use super::*;
    use crate::model::Document;

    fn document(path: &str, content: &str) -> Document {
        Document {
            source: "code".into(),
            source_id: path.into(),
            title: path.into(),
            content: content.into(),
            uri: None,
            updated_at: Utc::now(),
            project: "test".into(),
            acl: vec!["work".into()],
            metadata: json!({"code": {"repository_id": "repo-1", "revision": "abc:main:committed"}}),
        }
    }

    /// The default limits without the wall-clock budget: these tests are about what is
    /// parsed, and a busy machine can use up the budget. The time limit has its own test.
    fn unhurried() -> ParseLimits {
        ParseLimits {
            timeout: Duration::MAX,
            ..ParseLimits::default()
        }
    }

    fn tree(path: &str, content: &str) -> ParseOutput {
        TreeSitterParser.parse(
            &document(path, content),
            &unhurried(),
            &AtomicBool::new(false),
        )
    }

    fn lines(path: &str, content: &str) -> ParseOutput {
        parse_document(
            &document(path, content),
            &unhurried(),
            &AtomicBool::new(false),
        )
    }

    fn find<'a>(output: &'a ParseOutput, qualified: &str) -> &'a CodeSymbol {
        output
            .symbols
            .iter()
            .find(|symbol| symbol.qualified_name == qualified)
            .unwrap_or_else(|| {
                panic!(
                    "{qualified} missing from {:?}",
                    output
                        .symbols
                        .iter()
                        .map(|symbol| &symbol.qualified_name)
                        .collect::<Vec<_>>()
                )
            })
    }

    const RUST: &str = r#"use std::fmt;

/// A queued job.
#[derive(Debug, Clone)]
pub(crate) struct Job {
    id: u64,
}

pub trait Runner {
    /// Runs one job.
    fn run(&self, job: &Job) -> fmt::Result;
    fn name(&self) -> &str {
        "runner"
    }
}

impl<T: Clone> Runner for Worker<T> {
    fn run(&self, job: &Job) -> fmt::Result {
        self.step(job)
    }
}

impl Job {
    pub const fn new(
        id: u64,
    ) -> Self {
        Self { id }
    }

    pub(crate) async unsafe fn drain(&mut self) {}
}

pub mod queue {
    pub static LIMIT: usize = 8;
    pub type Slot = Option<super::Job>;
    pub enum State { Idle, Busy }
}
"#;

    #[test]
    fn rust_declarations_carry_containers_spans_and_docs() {
        let output = tree("src/jobs.rs", RUST);
        assert_eq!(output.status, ParseStatus::Complete);
        assert_eq!(output.parser_version, TREE_SITTER_PARSER_VERSION);
        let job = find(&output, "Job");
        assert_eq!(job.kind, SymbolKind::Struct);
        assert_eq!(job.visibility.as_deref(), Some("public"));
        // The doc comment sits above the derive attribute.
        assert_eq!(job.documentation.as_deref(), Some("A queued job."));
        assert!(RUST[job.span.start_byte..job.span.end_byte].starts_with("pub(crate) struct Job"));
        assert!(RUST[job.span.start_byte..job.span.end_byte].ends_with('}'));
        assert_eq!(job.signature, "pub(crate) struct Job");

        let declared = find(&output, "Runner::run");
        assert_eq!(declared.kind, SymbolKind::Method);
        assert_eq!(declared.documentation.as_deref(), Some("Runs one job."));
        assert_eq!(find(&output, "Runner::name").kind, SymbolKind::Method);
        // Trait impls qualify by the implementing type, generics stripped.
        assert_eq!(
            find(&output, "Worker::run").container.as_deref(),
            Some("Worker")
        );
        let new = find(&output, "Job::new");
        assert_eq!(new.signature, "pub const fn new( id: u64, ) -> Self");
        assert_eq!(new.span.end_line - new.span.start_line, 4);
        assert_eq!(find(&output, "Job::drain").kind, SymbolKind::Method);
        assert_eq!(find(&output, "queue").kind, SymbolKind::Module);
        assert_eq!(find(&output, "queue::LIMIT").kind, SymbolKind::Variable);
        assert_eq!(find(&output, "queue::Slot").kind, SymbolKind::Struct);
        assert_eq!(find(&output, "queue::State").kind, SymbolKind::Enum);
        // Methods resolve to their type through containment.
        let job_id = job.id.clone();
        assert!(output.relations.iter().any(|relation| {
            relation.kind == RelationKind::Containment
                && relation.from_name == "new"
                && relation.to_symbol_id.as_deref() == Some(job_id.as_str())
        }));
        assert!(
            output
                .relations
                .iter()
                .all(|relation| relation.parser_version == TREE_SITTER_PARSER_VERSION)
        );
        let starts = output
            .symbols
            .iter()
            .map(|symbol| symbol.span.start_byte)
            .collect::<Vec<_>>();
        assert!(starts.is_sorted());
        assert_eq!(output.symbols[0].kind, SymbolKind::Module);
    }

    #[test]
    fn python_script_and_go_declarations_line_rules_miss() {
        let python = "class Store:\n    \"\"\"Keeps rows.\"\"\"\n\n    @property\n    def size(self):\n        return 1\n\n    async def load(\n        self, path,\n    ):\n        pass\n\n@cache\ndef helper():\n    \"\"\"Help.\n\n    More.\n    \"\"\"\n";
        let output = tree("pkg/store.py", python);
        assert_eq!(
            find(&output, "Store").documentation.as_deref(),
            Some("Keeps rows.")
        );
        assert_eq!(find(&output, "Store::size").kind, SymbolKind::Method);
        assert_eq!(find(&output, "Store::load").kind, SymbolKind::Method);
        assert_eq!(
            find(&output, "helper").documentation.as_deref(),
            Some("Help.\nMore.")
        );

        let script = "/** Shapes. */\nexport class Shape {\n  private area(): number { return 0; }\n  static from(x: number) { return new Shape(); }\n}\nexport interface Named {\n  name(): string;\n}\nexport const build = (x: number) => x;\nconst LIMIT = 3;\nfunction outer() {\n  const local = 1;\n}\nnamespace Util {\n  export function id() {}\n}\n";
        let output = tree("src/shape.ts", script);
        let shape = find(&output, "Shape");
        assert_eq!(shape.visibility.as_deref(), Some("public"));
        assert_eq!(shape.documentation.as_deref(), Some("Shapes."));
        assert_eq!(
            find(&output, "Shape::area").visibility.as_deref(),
            Some("private")
        );
        assert_eq!(find(&output, "Shape::from").kind, SymbolKind::Method);
        assert_eq!(find(&output, "Named::name").kind, SymbolKind::Method);
        assert_eq!(find(&output, "build").kind, SymbolKind::Function);
        assert_eq!(find(&output, "LIMIT").kind, SymbolKind::Constant);
        assert_eq!(find(&output, "Util::id").kind, SymbolKind::Function);
        assert!(!output.symbols.iter().any(|symbol| symbol.name == "local"));

        let jsx = tree(
            "web/app.jsx",
            "export function App() {\n  return <div className=\"a\">{1}</div>;\n}\n",
        );
        assert_eq!(jsx.status, ParseStatus::Complete);
        assert_eq!(find(&jsx, "App").kind, SymbolKind::Function);
        let tsx = tree(
            "web/app.tsx",
            "export const App = (): JSX.Element => <div>{1}</div>;\n",
        );
        assert_eq!(tsx.status, ParseStatus::Complete);
        assert_eq!(find(&tsx, "App").kind, SymbolKind::Function);

        let go = "package jobs\n\n// Queue holds jobs.\ntype Queue struct {\n\titems []int\n}\n\ntype Runner interface {\n\tRun() error\n}\n\n// Push adds one.\nfunc (q *Queue) Push(item int) {\n\tq.items = append(q.items, item)\n}\n\nfunc (q Queue[T]) peek() int { return 0 }\n\nconst (\n\tMax = 8\n\tmin, mid = 1, 2\n)\n\nvar Default = Queue{}\n";
        let output = tree("jobs/queue.go", go);
        assert_eq!(output.status, ParseStatus::Complete);
        let queue = find(&output, "Queue");
        assert_eq!(queue.documentation.as_deref(), Some("Queue holds jobs."));
        assert_eq!(queue.visibility.as_deref(), Some("public"));
        assert_eq!(find(&output, "Runner").kind, SymbolKind::Interface);
        assert_eq!(find(&output, "Runner::Run").kind, SymbolKind::Method);
        let push = find(&output, "Queue::Push");
        assert_eq!(push.kind, SymbolKind::Method);
        assert_eq!(push.documentation.as_deref(), Some("Push adds one."));
        assert_eq!(find(&output, "Queue::peek").visibility, None);
        assert_eq!(find(&output, "Max").kind, SymbolKind::Constant);
        assert_eq!(find(&output, "mid").kind, SymbolKind::Constant);
        assert_eq!(find(&output, "Default").kind, SymbolKind::Variable);
    }

    /// Gold declarations for a small multi-language corpus, scored the way the symbol eval
    /// scores them: a hit is a symbol with the gold qualified name and kind.
    #[test]
    fn symbol_recall_improves_over_line_rules() {
        type Gold = (
            &'static str,
            &'static str,
            &'static [(&'static str, SymbolKind)],
        );
        let corpus: &[Gold] = &[
            (
                "src/jobs.rs",
                RUST,
                &[
                    ("Job", SymbolKind::Struct),
                    ("Runner", SymbolKind::Trait),
                    ("Runner::run", SymbolKind::Method),
                    ("Runner::name", SymbolKind::Method),
                    ("Worker::run", SymbolKind::Method),
                    ("Job::new", SymbolKind::Method),
                    ("Job::drain", SymbolKind::Method),
                    ("queue", SymbolKind::Module),
                    ("queue::LIMIT", SymbolKind::Variable),
                    ("queue::Slot", SymbolKind::Struct),
                    ("queue::State", SymbolKind::Enum),
                ],
            ),
            (
                "src/shape.ts",
                "export class Shape {\n  area(): number { return 0; }\n  get name() { return 'a'; }\n}\nexport default function draw() {}\nexport const build = () => 1;\n",
                &[
                    ("Shape", SymbolKind::Class),
                    ("Shape::area", SymbolKind::Method),
                    ("Shape::name", SymbolKind::Method),
                    ("draw", SymbolKind::Function),
                    ("build", SymbolKind::Function),
                ],
            ),
            (
                "pkg/store.py",
                "class Store:\n    def size(self):\n        return 1\n\n    async def load(self):\n        pass\n\ndef helper():\n    pass\n",
                &[
                    ("Store", SymbolKind::Class),
                    ("Store::size", SymbolKind::Method),
                    ("Store::load", SymbolKind::Method),
                    ("helper", SymbolKind::Function),
                ],
            ),
            (
                "jobs/queue.go",
                "package jobs\n\ntype Queue struct{}\n\nfunc (q *Queue) Push(item int) {}\n\nfunc New() *Queue { return &Queue{} }\n",
                &[
                    ("Queue", SymbolKind::Struct),
                    ("Queue::Push", SymbolKind::Method),
                    ("New", SymbolKind::Function),
                ],
            ),
        ];
        let recall = |parse: &dyn Fn(&str, &str) -> ParseOutput| {
            let (mut found, mut total) = (0usize, 0usize);
            for (path, source, gold) in corpus {
                let output = parse(path, source);
                for (qualified, kind) in *gold {
                    total += 1;
                    found +=
                        usize::from(output.symbols.iter().any(|symbol| {
                            symbol.qualified_name == *qualified && symbol.kind == *kind
                        }));
                }
            }
            found as f64 / total as f64
        };
        let tree_recall = recall(&tree);
        let line_recall = recall(&lines);
        assert!(
            (tree_recall - 1.0).abs() < f64::EPSILON,
            "tree recall {tree_recall}"
        );
        assert!(line_recall < 0.5, "line recall {line_recall}");
    }

    /// Every symbol the checked-in code retrieval eval asks for is found in the real file, with
    /// the expected declaration inside its span.
    #[test]
    fn code_retrieval_eval_symbols_are_found_in_their_files() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let eval: Value = serde_json::from_str(
            &std::fs::read_to_string(root.join("eval/code-retrieval-v1.json")).expect("eval"),
        )
        .expect("eval json");
        let entries = eval["documents"].as_array().expect("documents");
        assert!(!entries.is_empty());
        for entry in entries {
            let path = entry["path"].as_str().expect("path");
            let symbol = entry["symbol"].as_str().expect("symbol");
            let fragment = entry["expected_fragment"].as_str().expect("fragment");
            let Ok(source) = std::fs::read_to_string(root.join(path)) else {
                panic!("eval file {path} is missing");
            };
            let output = tree(path, &source);
            assert!(
                matches!(output.status, ParseStatus::Complete | ParseStatus::Partial),
                "{path}: {:?} {:?}",
                output.status,
                output.diagnostics
            );
            assert!(
                output.symbols.iter().any(|value| {
                    value.name == symbol
                        && source[value.span.start_byte..value.span.end_byte].contains(fragment)
                }),
                "{path}: {symbol} not found"
            );
        }
    }

    #[test]
    fn parsing_stops_at_the_time_budget_and_on_cancellation() {
        let source = "fn item() { let value = 1 + 2; }\n".repeat(10_000);
        let timed_out = TreeSitterParser.parse(
            &document("src/big.rs", &source),
            &ParseLimits {
                timeout: Duration::ZERO,
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(timed_out.status, ParseStatus::TimedOut);
        assert!(
            timed_out
                .diagnostics
                .iter()
                .any(|value| value.contains("time budget"))
        );
        // Cancellation seen by the tree-sitter progress callback, past the entry check.
        let cancelled = symbols(
            &source,
            "src/big.rs",
            Language::Rust,
            &ParseLimits::default(),
            usize::MAX,
            usize::MAX,
            &AtomicBool::new(true),
            Instant::now(),
        );
        assert!(matches!(cancelled, Err(SyntaxFailure::Cancelled)));
        let complete = TreeSitterParser.parse(
            &document("src/big.rs", &source),
            &ParseLimits {
                timeout: Duration::from_secs(30),
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(complete.status, ParseStatus::Complete);
        assert_eq!(complete.symbols.len(), 10_001);
    }

    #[test]
    fn budgets_fall_back_to_line_rules_or_stay_partial() {
        let padded = format!("fn one() {{}}\n// {}\nfn two() {{}}\n", "x".repeat(10_000));
        // Room for the source and its symbols, not for its tree: the line rules answer.
        let memory = TreeSitterParser.parse(
            &document("src/lib.rs", &padded),
            &ParseLimits {
                max_memory_bytes: padded.len() * 6,
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(memory.status, ParseStatus::Complete);
        assert!(
            memory
                .diagnostics
                .iter()
                .any(|value| value.contains("memory budget") && value.contains("line rules"))
        );
        assert!(memory.symbols.iter().any(|symbol| symbol.name == "two"));
        assert_eq!(memory.parser_version, TREE_SITTER_PARSER_VERSION);

        let limited = TreeSitterParser.parse(
            &document(
                "src/lib.rs",
                "fn one() {}\nfn two() {}\nimpl A { fn three() {} }\n",
            ),
            &ParseLimits {
                max_symbols: 2,
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(limited.status, ParseStatus::Partial);
        assert_eq!(limited.symbols.len(), 2);

        // A syntax error keeps the symbols outside it.
        let broken = tree("src/lib.rs", "fn good() {}\nfn broken( {\n");
        assert_eq!(broken.status, ParseStatus::Partial);
        assert!(broken.symbols.iter().any(|symbol| symbol.name == "good"));

        // Languages without a grammar keep the line rules under the new version.
        let java = tree("src/Main.java", "class Main {}\n");
        assert_eq!(java.parser_version, TREE_SITTER_PARSER_VERSION);
        assert!(java.symbols.iter().any(|symbol| symbol.name == "Main"));
    }

    #[test]
    fn cache_keys_follow_the_parser_version() {
        let document = document("src/lib.rs", "pub fn greet() {}");
        let limits = ParseLimits::default();
        let line = parse_document(&document, &limits, &AtomicBool::new(false));
        let syntax = TreeSitterParser.parse(&document, &limits, &AtomicBool::new(false));
        assert_eq!(line.parser_version, BOUNDED_PARSER_VERSION);
        assert_eq!(line.cache_key, parser_cache_key(&document, &limits));
        assert_eq!(
            syntax.cache_key,
            TreeSitterParser.cache_key(&document, &limits)
        );
        assert_ne!(line.cache_key, syntax.cache_key);
    }
}
