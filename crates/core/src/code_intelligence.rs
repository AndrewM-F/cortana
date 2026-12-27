//! Revision-aware, bounded code indexing primitives.
//!
//! Canonical authority remains the source [`Document`](crate::model::Document). Parser, symbol,
//! relation, and chunk records are derived, versioned, rebuildable projections.

use std::{
    collections::{BTreeSet, HashMap},
    io::Read,
    path::{Component, Path},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::model::Document;

mod syntax;

pub const CODE_INDEX_CONTRACT_VERSION: &str = "cortana.code-index.v1";
pub const BOUNDED_PARSER_VERSION: &str = "cortana.bounded-parser.v2";
/// Symbols from tree-sitter syntax trees for Rust, Python, TypeScript, JavaScript and Go, with
/// the bounded line rules for other languages and for files no tree fits the budgets of.
pub const TREE_SITTER_PARSER_VERSION: &str = "cortana.tree-sitter-parser.v2";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct RepositoryIdentity {
    pub repository_id: String,
    pub display_name: String,
    pub canonical_remote: Option<String>,
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    pub commit_sha: Option<String>,
    pub dirty: bool,
    pub detached: bool,
    pub shallow: bool,
    pub worktree: bool,
    pub submodule: bool,
    pub git_available: bool,
    pub observed_at: DateTime<Utc>,
}

impl RepositoryIdentity {
    pub fn revision_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.commit_sha.as_deref().unwrap_or("no-git"),
            self.branch.as_deref().unwrap_or("detached"),
            if self.dirty { "dirty" } else { "committed" }
        )
    }

    pub fn metadata(&self) -> Value {
        json!({
            "contract_version": CODE_INDEX_CONTRACT_VERSION,
            "repository_id": self.repository_id,
            "repository": self.display_name,
            "canonical_remote": self.canonical_remote,
            "branch": self.branch,
            "default_branch": self.default_branch,
            "commit_sha": self.commit_sha,
            "revision": self.revision_key(),
            "dirty": self.dirty,
            "detached": self.detached,
            "shallow": self.shallow,
            "worktree": self.worktree,
            "submodule": self.submodule,
            "git_available": self.git_available,
            "observed_at": self.observed_at,
        })
    }
}

/// Inspect a repository without leaking an absolute local path. Git failures produce an explicit
/// no-Git identity so plain source trees remain indexable.
pub fn inspect_repository(root: &Path) -> Result<RepositoryIdentity> {
    let canonical = root
        .canonicalize()
        .with_context(|| format!("source root does not exist: {}", root.display()))?;
    let repo_root = if canonical.is_file() {
        canonical.parent().unwrap_or(&canonical)
    } else {
        canonical.as_path()
    };
    let display_name = repo_root
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("repository")
        .to_string();
    // One rev-parse answers four questions; it fails outright outside Git.
    let probe = git(
        repo_root,
        &[
            "rev-parse",
            "--is-inside-work-tree",
            "--is-shallow-repository",
            "--git-dir",
            "--git-common-dir",
        ],
    );
    let probe_lines = probe
        .as_deref()
        .map(|value| value.lines().map(str::to_string).collect::<Vec<_>>())
        .unwrap_or_default();
    let inside = probe_lines.len() == 4 && probe_lines[0] == "true";
    if !inside {
        return Ok(RepositoryIdentity {
            // The absolute path is hashed, never emitted. This distinguishes
            // same-named local roots while keeping host paths private.
            repository_id: stable_hash(&format!("local:{}", repo_root.display())),
            display_name,
            canonical_remote: None,
            branch: None,
            default_branch: None,
            commit_sha: None,
            dirty: false,
            detached: false,
            shallow: false,
            worktree: false,
            submodule: false,
            git_available: false,
            observed_at: Utc::now(),
        });
    }
    let remote =
        git(repo_root, &["remote", "get-url", "origin"]).and_then(|value| sanitize_remote(&value));
    let branch = git(repo_root, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    let commit_sha = git(repo_root, &["rev-parse", "--verify", "--quiet", "HEAD"]);
    let shallow = probe_lines[1] == "true";
    // Git may print one of the two as absolute and the other as relative.
    let resolved = |line: &str| {
        repo_root
            .join(line)
            .canonicalize()
            .unwrap_or_else(|_| repo_root.join(line))
    };
    let worktree = resolved(&probe_lines[2]) != resolved(&probe_lines[3]);
    let default_branch = default_branch(repo_root);
    let local_identity = repo_root
        .canonicalize()
        .unwrap_or_else(|_| repo_root.to_path_buf())
        .to_string_lossy()
        .into_owned();
    let identity_seed = remote.as_deref().unwrap_or(&local_identity);
    Ok(RepositoryIdentity {
        repository_id: stable_hash(identity_seed),
        display_name,
        canonical_remote: remote,
        branch: branch.clone(),
        default_branch,
        commit_sha,
        dirty: git(
            repo_root,
            &["status", "--porcelain", "--untracked-files=normal"],
        )
        .is_some_and(|value| !value.is_empty()),
        detached: branch.is_none(),
        shallow,
        worktree,
        // A linked worktree has a `.git` file too.
        submodule: !worktree && repo_root.join(".git").is_file(),
        git_available: true,
        observed_at: Utc::now(),
    })
}

/// The remote default branch (`origin/HEAD`), else a local `main`, else a
/// local `master`, resolved with one `for-each-ref` instead of up to three
/// probes.
fn default_branch(repo_root: &Path) -> Option<String> {
    let refs = git(
        repo_root,
        &[
            "for-each-ref",
            "--format=%(refname) %(symref:short)",
            "refs/remotes/origin/HEAD",
            "refs/heads/main",
            "refs/heads/master",
        ],
    )?;
    let mut remote_head = None;
    let mut has_main = false;
    let mut has_master = false;
    for line in refs.lines() {
        let (name, target) = line.split_once(' ').unwrap_or((line, ""));
        match name {
            "refs/remotes/origin/HEAD" => {
                remote_head = target.strip_prefix("origin/").map(str::to_string);
            }
            "refs/heads/main" => has_main = true,
            "refs/heads/master" => has_master = true,
            _ => {}
        }
    }
    remote_head
        .or_else(|| has_main.then(|| "main".to_string()))
        .or_else(|| has_master.then(|| "master".to_string()))
}

/// Wall-clock budget for one Git subprocess against an untrusted repository.
/// Generous because `git status` on a large or cold repository (network
/// drives, antivirus scanning) can take many seconds; a timeout reads as
/// "not a repository" and would change the code index identity.
const GIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Output beyond this is never needed (identity values are one line; a
/// dirty check only needs to know the status is non-empty).
const MAX_GIT_OUTPUT_BYTES: u64 = 64 * 1024;

/// Run read-only Git against an untrusted repository. Repository config can
/// name programs that Git would execute (`core.fsmonitor`, hooks), so those
/// are disabled on the command line, which overrides repository config.
/// The process gets no stdin, no terminal prompts, a bounded output read,
/// and is killed at [`GIT_TIMEOUT`].
fn git(root: &Path, arguments: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    command
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "--no-optional-locks",
            "-C",
        ])
        .arg(root)
        .args(arguments)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    run_bounded(command, GIT_TIMEOUT)
}

/// Run `command`, returning its trimmed stdout on success. Output larger than
/// [`MAX_GIT_OUTPUT_BYTES`] is truncated and returned even though the child
/// then dies of a closed pipe, so "non-empty" checks stay correct. Returns
/// `None` on spawn failure, non-zero exit, or timeout (the child is killed).
fn run_bounded(mut command: Command, timeout: Duration) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = stdout
            .take(MAX_GIT_OUTPUT_BYTES + 1)
            .read_to_end(&mut output);
        output
    });
    let deadline = Instant::now() + timeout;
    let mut pause = Duration::from_millis(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let output = reader.join().ok()?;
    let status = status?;
    let truncated = output.len() as u64 > MAX_GIT_OUTPUT_BYTES;
    (status.success() || truncated).then(|| {
        let end = output.len().min(MAX_GIT_OUTPUT_BYTES as usize);
        String::from_utf8_lossy(&output[..end]).trim().to_string()
    })
}

fn sanitize_remote(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.starts_with('/') || value.starts_with("file:") {
        return None;
    }
    if !value.contains("://")
        && let Some((_, host_path)) = value.split_once('@')
    {
        let (host, path) = host_path.split_once(':')?;
        return Some(format!("https://{host}/{}", path.trim_end_matches(".git")));
    }
    let scheme = value.find("://")?;
    let prefix = &value[..scheme + 3];
    let rest = &value[scheme + 3..];
    let authority_end = rest.find('/').unwrap_or(rest.len());
    let authority = rest[..authority_end].rsplit('@').next()?;
    let path = rest[authority_end..]
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(".git");
    Some(format!("{prefix}{authority}{path}"))
}

pub fn is_generated_or_vendor(path: &Path) -> (bool, bool) {
    let parts = path.components().filter_map(|part| match part {
        Component::Normal(value) => value.to_str(),
        _ => None,
    });
    let mut generated = false;
    let mut vendor = false;
    for part in parts {
        generated |= matches!(
            part,
            "dist" | "build" | "coverage" | "target" | ".next" | ".worktrees"
        ) || part.ends_with(".generated.rs")
            || part.ends_with(".generated.ts");
        vendor |= matches!(part, "vendor" | "node_modules" | ".venv");
    }
    (generated, vendor)
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Rust,
    Python,
    TypeScript,
    JavaScript,
    Go,
    Java,
    Cpp,
    Swift,
    Ruby,
    Unknown,
}

impl Language {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::TypeScript => "typescript",
            Self::JavaScript => "javascript",
            Self::Go => "go",
            Self::Java => "java",
            Self::Cpp => "cpp",
            Self::Swift => "swift",
            Self::Ruby => "ruby",
            Self::Unknown => "unknown",
        }
    }

    pub fn from_filter(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "rust" => Some(Self::Rust),
            "python" => Some(Self::Python),
            "typescript" => Some(Self::TypeScript),
            "javascript" => Some(Self::JavaScript),
            "go" => Some(Self::Go),
            "java" => Some(Self::Java),
            "cpp" => Some(Self::Cpp),
            "swift" => Some(Self::Swift),
            "ruby" => Some(Self::Ruby),
            _ => None,
        }
    }
}

pub fn detect_language(path: &str) -> Language {
    match Path::new(path)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "rs" => Language::Rust,
        "py" => Language::Python,
        "ts" | "tsx" => Language::TypeScript,
        "js" | "jsx" | "mjs" | "cjs" => Language::JavaScript,
        "go" => Language::Go,
        "java" | "kt" => Language::Java,
        "c" | "cc" | "cpp" | "h" | "hpp" => Language::Cpp,
        "swift" => Language::Swift,
        "rb" => Language::Ruby,
        _ => Language::Unknown,
    }
}

#[derive(Clone, Debug)]
pub struct ParseLimits {
    pub max_bytes: usize,
    pub max_memory_bytes: usize,
    pub max_symbols: usize,
    pub max_relations: usize,
    pub timeout: Duration,
}

impl Default for ParseLimits {
    fn default() -> Self {
        Self {
            max_bytes: 2_000_000,
            max_memory_bytes: 64 * 1024 * 1024,
            max_symbols: 20_000,
            max_relations: 40_000,
            timeout: Duration::from_millis(250),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ParseStatus {
    Complete,
    Partial,
    Unsupported,
    Oversized,
    Cancelled,
    TimedOut,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct SourceSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SymbolKind {
    Module,
    Class,
    Interface,
    Struct,
    Enum,
    Trait,
    Function,
    Method,
    Constant,
    Variable,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SymbolRole {
    Definition,
    Declaration,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct CodeSymbol {
    pub id: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: SymbolKind,
    pub role: SymbolRole,
    pub language: Language,
    pub repository_id: Option<String>,
    pub revision: Option<String>,
    pub file: String,
    pub span: SourceSpan,
    pub signature: String,
    pub visibility: Option<String>,
    pub container: Option<String>,
    pub documentation: Option<String>,
    pub aliases: Vec<String>,
    pub generated: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelationKind {
    Import,
    Dependency,
    Inheritance,
    Implementation,
    Call,
    Containment,
    Reference,
    Export,
    Override,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RelationOrigin {
    DirectSyntax,
    Resolved,
    Inferred,
    Dynamic,
    Unresolved,
    Ambiguous,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct CodeRelation {
    pub id: String,
    pub kind: RelationKind,
    pub from_symbol_id: Option<String>,
    pub from_name: String,
    pub to_symbol_id: Option<String>,
    pub to_name: String,
    pub repository_id: Option<String>,
    pub revision: Option<String>,
    pub file: String,
    pub span: SourceSpan,
    pub parser_version: String,
    pub confidence: f32,
    pub origin: RelationOrigin,
    pub resolved: bool,
    pub dynamic: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct ParseOutput {
    pub contract_version: String,
    pub parser_version: String,
    pub language: Language,
    pub status: ParseStatus,
    pub content_hash: String,
    pub cache_key: String,
    pub diagnostics: Vec<String>,
    pub symbols: Vec<CodeSymbol>,
    pub relations: Vec<CodeRelation>,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct SymbolSearchHit {
    pub symbol: CodeSymbol,
    pub exact: bool,
    pub ambiguous: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, schemars::JsonSchema)]
pub struct CodeSymbolFilters {
    pub repository_id: Option<String>,
    pub revision: Option<String>,
    pub language: Option<Language>,
    pub file: Option<String>,
    pub qualified_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, schemars::JsonSchema)]
pub struct RelationPage {
    pub relations: Vec<CodeRelation>,
    pub next_cursor: Option<String>,
    pub truncated: bool,
}

#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, schemars::JsonSchema, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RelationQuery {
    #[default]
    Neighborhood,
    Callers,
    Callees,
    Dependencies,
    Impact,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
struct RelationCursor {
    /// Keyset anchor: pagination resumes after this relation id, so a
    /// concurrent re-derivation between pages shifts positions without
    /// skipping or repeating entries.
    after_id: Option<String>,
    corpus_revision: u64,
    scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
}

fn relation_cursor_scope(
    symbol_id: &str,
    project: Option<&str>,
    acl: &[String],
    query: RelationQuery,
    depth: usize,
) -> String {
    let mut acl = acl.to_vec();
    acl.sort();
    acl.dedup();
    stable_hash(&format!(
        "{symbol_id}:{}:{acl:?}:{query:?}:{}",
        project.unwrap_or("*"),
        depth.clamp(1, 3)
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn encode_relation_cursor(
    after_id: Option<String>,
    corpus_revision: u64,
    symbol_id: &str,
    project: Option<&str>,
    acl: &[String],
    query: RelationQuery,
    depth: usize,
    branch: Option<&str>,
) -> Result<String> {
    let cursor = RelationCursor {
        after_id,
        corpus_revision,
        scope: relation_cursor_scope(symbol_id, project, acl, query, depth),
        branch: branch.map(str::to_owned),
    };
    Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor)?))
}

#[allow(clippy::too_many_arguments)]
pub fn decode_relation_cursor(
    cursor: &str,
    corpus_revision: u64,
    symbol_id: &str,
    project: Option<&str>,
    acl: &[String],
    query: RelationQuery,
    depth: usize,
    branch: Option<&str>,
) -> Result<Option<String>> {
    anyhow::ensure!(cursor.len() <= 2_048, "relation cursor is too large");
    let decoded = URL_SAFE_NO_PAD
        .decode(cursor)
        .context("relation cursor is not base64url")?;
    let decoded: RelationCursor =
        serde_json::from_slice(&decoded).context("relation cursor is invalid")?;
    anyhow::ensure!(
        decoded.corpus_revision == corpus_revision,
        "relation cursor is stale"
    );
    anyhow::ensure!(
        decoded.scope == relation_cursor_scope(symbol_id, project, acl, query, depth)
            && decoded.branch.as_deref() == branch,
        "relation cursor scope does not match"
    );
    Ok(decoded.after_id)
}

/// Replaceable parser boundary. Implementations return derived data and never mutate Documents.
pub trait CodeParser: Send + Sync {
    fn version(&self) -> &'static str;
    fn parse(
        &self,
        document: &Document,
        limits: &ParseLimits,
        cancelled: &AtomicBool,
    ) -> ParseOutput;

    /// Cache key of this parser's output for `document`; a stored projection with another key
    /// is stale.
    fn cache_key(&self, document: &Document, limits: &ParseLimits) -> String {
        cache_key_for_hash(
            &stable_hash(&document.content),
            self.version(),
            document,
            limits,
        )
    }
}

#[derive(Default)]
pub struct BoundedSyntaxParser;

impl CodeParser for BoundedSyntaxParser {
    fn version(&self) -> &'static str {
        BOUNDED_PARSER_VERSION
    }

    fn parse(
        &self,
        document: &Document,
        limits: &ParseLimits,
        cancelled: &AtomicBool,
    ) -> ParseOutput {
        parse_document(document, limits, cancelled)
    }
}

/// Tree-sitter declarations with the bounded line rules for imports and relations. Parsing is
/// bounded by the same limits: the progress callback stops tree-sitter at the time budget or on
/// cancellation, and a tree whose estimated size exceeds the memory budget is dropped in favour
/// of the line rules.
#[derive(Default)]
pub struct TreeSitterParser;

impl CodeParser for TreeSitterParser {
    fn version(&self) -> &'static str {
        TREE_SITTER_PARSER_VERSION
    }

    fn parse(
        &self,
        document: &Document,
        limits: &ParseLimits,
        cancelled: &AtomicBool,
    ) -> ParseOutput {
        parse_with(document, limits, cancelled, true)
    }
}

/// Cache key of the bounded line parser ([`parse_document`]).
pub fn parser_cache_key(document: &Document, limits: &ParseLimits) -> String {
    BoundedSyntaxParser.cache_key(document, limits)
}

/// Cache key from an already computed content hash, so parsing hashes the
/// (up to 2 MB) content once instead of twice.
fn cache_key_for_hash(
    hash: &str,
    parser_version: &str,
    document: &Document,
    limits: &ParseLimits,
) -> String {
    let language = detect_language(&document.source_id);
    let repo = code_value(document, "repository_id");
    let revision = code_value(document, "revision");
    stable_hash(&format!(
        "{hash}:{}:{parser_version}:{}:{}:{}:{}:{}:{}:{}",
        language.as_str(),
        limits.max_bytes,
        limits.max_memory_bytes,
        limits.max_symbols,
        limits.max_relations,
        limits.timeout.as_millis(),
        repo.as_deref().unwrap_or("none"),
        revision.as_deref().unwrap_or("none")
    ))
}

/// Bounded line parser. Chunking uses it, so chunk boundaries and embeddings do not move when
/// the code index parser changes.
pub fn parse_document(
    document: &Document,
    limits: &ParseLimits,
    cancelled: &AtomicBool,
) -> ParseOutput {
    parse_with(document, limits, cancelled, false)
}

fn parse_with(
    document: &Document,
    limits: &ParseLimits,
    cancelled: &AtomicBool,
    use_syntax_tree: bool,
) -> ParseOutput {
    let parser_version = if use_syntax_tree {
        TREE_SITTER_PARSER_VERSION
    } else {
        BOUNDED_PARSER_VERSION
    };
    let language = detect_language(&document.source_id);
    let hash = stable_hash(&document.content);
    let repo = code_value(document, "repository_id");
    let revision = code_value(document, "revision");
    let cache_key = cache_key_for_hash(&hash, parser_version, document, limits);
    let mut output = ParseOutput {
        contract_version: CODE_INDEX_CONTRACT_VERSION.into(),
        parser_version: parser_version.into(),
        language,
        status: ParseStatus::Complete,
        content_hash: hash,
        cache_key,
        diagnostics: Vec::new(),
        symbols: Vec::new(),
        relations: Vec::new(),
    };
    if cancelled.load(Ordering::Relaxed) {
        output.status = ParseStatus::Cancelled;
        return output;
    }
    if document.content.len() > limits.max_bytes {
        output.status = ParseStatus::Oversized;
        output
            .diagnostics
            .push("file exceeds parser byte budget".into());
        return output;
    }
    if document.content.len() > limits.max_memory_bytes {
        output.status = ParseStatus::Oversized;
        output
            .diagnostics
            .push("file exceeds parser memory budget".into());
        return output;
    }
    let available_memory = limits
        .max_memory_bytes
        .saturating_sub(document.content.len());
    let max_symbols = limits.max_symbols.min(available_memory / 1_024);
    let relation_memory = available_memory.saturating_sub(max_symbols.saturating_mul(1_024));
    let max_relations = limits.max_relations.min(relation_memory / 512);
    if language == Language::Unknown {
        output.status = ParseStatus::Unsupported;
        return output;
    }
    if !delimiters_balanced(&document.content, language) {
        output.status = ParseStatus::Partial;
        output
            .diagnostics
            .push("source contains unbalanced delimiters".into());
    }
    let started = Instant::now();
    let tree_symbols = if use_syntax_tree && syntax::supported(language) {
        match syntax::symbols(
            &document.content,
            &document.source_id,
            language,
            limits,
            available_memory,
            max_symbols.saturating_sub(1),
            cancelled,
            started,
        ) {
            Ok(tree) => {
                if tree.has_error {
                    output.status = ParseStatus::Partial;
                    output
                        .diagnostics
                        .push("syntax tree contains errors".into());
                }
                if tree.truncated {
                    output.status = ParseStatus::Partial;
                    output.diagnostics.push("symbol budget exhausted".into());
                }
                Some(tree.symbols)
            }
            Err(syntax::SyntaxFailure::Cancelled) => {
                output.status = ParseStatus::Cancelled;
                return output;
            }
            Err(syntax::SyntaxFailure::TimedOut) => {
                output.status = ParseStatus::TimedOut;
                output
                    .diagnostics
                    .push("parser time budget exceeded".into());
                return output;
            }
            Err(syntax::SyntaxFailure::Unavailable(reason)) => {
                output
                    .diagnostics
                    .push(format!("{reason}; declarations come from line rules"));
                None
            }
        }
    } else {
        None
    };
    let generated = document
        .metadata
        .get("code")
        .and_then(|v| v.get("generated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let module_name = Path::new(&document.source_id)
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(&document.source_id)
        .to_string();
    let module_span = SourceSpan {
        start_byte: 0,
        end_byte: document.content.len(),
        start_line: 1,
        end_line: document.content.lines().count().max(1),
    };
    let module_id = symbol_id(
        repo.as_deref(),
        revision.as_deref(),
        &document.source_id,
        &document.source_id,
        &SymbolKind::Module,
        &module_span,
    );
    if max_symbols == 0 {
        output.status = ParseStatus::Partial;
        output.diagnostics.push("symbol budget exhausted".into());
        return output;
    }
    output.symbols.push(CodeSymbol {
        id: module_id.clone(),
        name: module_name,
        qualified_name: document.source_id.clone(),
        kind: SymbolKind::Module,
        role: SymbolRole::Definition,
        language,
        repository_id: repo.clone(),
        revision: revision.clone(),
        file: document.source_id.clone(),
        span: module_span,
        signature: format!("module {}", document.source_id),
        visibility: None,
        container: None,
        documentation: None,
        aliases: Vec::new(),
        generated,
    });
    let mut containers: Vec<(usize, String)> = Vec::new();
    let mut imports = Vec::<(String, SourceSpan)>::new();
    let mut exports = Vec::<(String, SourceSpan)>::new();
    let mut overrides = Vec::<(String, SourceSpan)>::new();
    let mut offset = 0usize;
    let mut pending_docs = Vec::<String>::new();
    for (line_index, line) in document.content.split_inclusive('\n').enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            output.status = ParseStatus::Cancelled;
            break;
        }
        if started.elapsed() > limits.timeout {
            output.status = ParseStatus::TimedOut;
            output
                .diagnostics
                .push("parser time budget exceeded".into());
            break;
        }
        let bare = line.trim_end_matches(['\r', '\n']);
        let trimmed = bare.trim_start();
        let indent = bare.len() - trimmed.len();
        while !trimmed.is_empty() && containers.last().is_some_and(|(level, _)| *level >= indent) {
            containers.pop();
        }
        if is_doc_comment(trimmed, language) {
            pending_docs.push(
                trimmed
                    .trim_start_matches(['/', '#', '!', '*'])
                    .trim()
                    .to_string(),
            );
            offset += line.len();
            continue;
        }
        let span = SourceSpan {
            start_byte: offset + indent,
            end_byte: offset + bare.len(),
            start_line: line_index + 1,
            end_line: line_index + 1,
        };
        if let Some(target) = import_target(trimmed, language) {
            imports.push((target, span.clone()));
        }
        if (trimmed.starts_with("export ") || trimmed.starts_with("pub use "))
            && let Some(name) = exported_name(trimmed, language)
        {
            exports.push((name, span.clone()));
        }
        if trimmed.split_whitespace().any(|value| value == "override")
            && let Some((name, _, _, _)) = declaration(trimmed, language)
        {
            overrides.push((name, span.clone()));
        }
        let line_declaration = if tree_symbols.is_none() {
            declaration(trimmed, language)
        } else {
            None
        };
        if let Some((name, kind, signature, visibility)) = line_declaration {
            if output.symbols.len() >= max_symbols {
                output.status = ParseStatus::Partial;
                output.diagnostics.push("symbol budget exhausted".into());
                break;
            }
            let container = containers.last().map(|(_, name)| name.clone());
            let qualified_name = container
                .as_ref()
                .map_or_else(|| name.clone(), |parent| format!("{parent}::{name}"));
            let id = symbol_id(
                repo.as_deref(),
                revision.as_deref(),
                &document.source_id,
                &qualified_name,
                &kind,
                &span,
            );
            output.symbols.push(CodeSymbol {
                id,
                name,
                qualified_name: qualified_name.clone(),
                kind: kind.clone(),
                role: if matches!(kind, SymbolKind::Interface | SymbolKind::Trait) {
                    SymbolRole::Declaration
                } else {
                    SymbolRole::Definition
                },
                language,
                repository_id: repo.clone(),
                revision: revision.clone(),
                file: document.source_id.clone(),
                span,
                signature,
                visibility,
                container,
                documentation: (!pending_docs.is_empty()).then(|| pending_docs.join("\n")),
                aliases: Vec::new(),
                generated,
            });
            pending_docs.clear();
            if matches!(
                kind,
                SymbolKind::Class
                    | SymbolKind::Interface
                    | SymbolKind::Struct
                    | SymbolKind::Enum
                    | SymbolKind::Trait
                    | SymbolKind::Module
            ) {
                containers.push((indent, qualified_name));
            }
        } else if let Some((original, alias)) = alias_declaration(trimmed, language) {
            if output.symbols.len() >= max_symbols {
                output.status = ParseStatus::Partial;
                output.diagnostics.push("symbol budget exhausted".into());
                break;
            }
            let id = symbol_id(
                repo.as_deref(),
                revision.as_deref(),
                &document.source_id,
                &alias,
                &SymbolKind::Module,
                &span,
            );
            output.symbols.push(CodeSymbol {
                id,
                name: alias.clone(),
                qualified_name: alias,
                kind: SymbolKind::Module,
                role: SymbolRole::Declaration,
                language,
                repository_id: repo.clone(),
                revision: revision.clone(),
                file: document.source_id.clone(),
                span,
                signature: trimmed.to_string(),
                visibility: None,
                container: None,
                documentation: (!pending_docs.is_empty()).then(|| pending_docs.join("\n")),
                aliases: vec![original],
                generated,
            });
            pending_docs.clear();
        } else if !trimmed.is_empty() {
            pending_docs.clear();
        }
        offset += line.len();
    }
    let exact_spans = tree_symbols.is_some();
    if let Some(tree_symbols) = tree_symbols {
        for symbol in tree_symbols {
            if output.symbols.len() >= max_symbols {
                if output.status != ParseStatus::Partial {
                    output.status = ParseStatus::Partial;
                    output.diagnostics.push("symbol budget exhausted".into());
                }
                break;
            }
            let id = symbol_id(
                repo.as_deref(),
                revision.as_deref(),
                &document.source_id,
                &symbol.qualified_name,
                &symbol.kind,
                &symbol.span,
            );
            output.symbols.push(CodeSymbol {
                id,
                role: if matches!(symbol.kind, SymbolKind::Interface | SymbolKind::Trait) {
                    SymbolRole::Declaration
                } else {
                    SymbolRole::Definition
                },
                name: symbol.name,
                qualified_name: symbol.qualified_name,
                kind: symbol.kind,
                language,
                repository_id: repo.clone(),
                revision: revision.clone(),
                file: document.source_id.clone(),
                span: symbol.span,
                signature: symbol.signature,
                visibility: symbol.visibility,
                container: symbol.container,
                documentation: symbol.documentation,
                aliases: Vec::new(),
                generated,
            });
        }
        // Aliases came from the line pass; keep source order for the owner search below.
        // The stable sort keeps the module symbol first.
        output.symbols.sort_by_key(|symbol| symbol.span.start_byte);
    }
    // First symbol per qualified name, matching the previous linear `find`,
    // built once instead of scanning every symbol for every symbol.
    let mut by_qualified_name = HashMap::<&str, &str>::new();
    // Only unique names resolve. Keep a duplicate name as an explicit ambiguity
    // and borrow the final symbols so implementation owners need no second scan.
    let mut declarations =
        HashMap::<&str, Option<&CodeSymbol>>::with_capacity(output.symbols.len());
    for symbol in &output.symbols {
        declarations
            .entry(&symbol.name)
            .and_modify(|entry| *entry = None)
            .or_insert(Some(symbol));
        by_qualified_name
            .entry(symbol.qualified_name.as_str())
            .or_insert(symbol.id.as_str());
    }
    for symbol in &output.symbols {
        if output.relations.len() >= max_relations {
            output.status = ParseStatus::Partial;
            output.diagnostics.push("relation budget exhausted".into());
            break;
        }
        let Some(container) = symbol.container.as_deref() else {
            continue;
        };
        let parent = by_qualified_name.get(container).copied();
        output.relations.push(relation(
            document,
            repo.clone(),
            revision.clone(),
            RelationKind::Containment,
            Some(symbol.id.clone()),
            &symbol.name,
            parent.map(str::to_string),
            container.to_string(),
            symbol.span.clone(),
            1.0,
            RelationOrigin::Resolved,
            false,
        ));
    }
    let resolve = |name: &str| match declarations.get(name) {
        Some(Some(symbol)) => (Some(symbol.id.clone()), false),
        Some(None) => (None, true),
        None => (None, false),
    };
    for (kind, entries) in [
        (RelationKind::Export, exports),
        (RelationKind::Override, overrides),
    ] {
        for (name, span) in entries {
            if output.relations.len() >= max_relations {
                output.status = ParseStatus::Partial;
                output.diagnostics.push("relation budget exhausted".into());
                break;
            }
            let (target, _) = resolve(name.as_str());
            let destination = (kind != RelationKind::Override)
                .then(|| target.clone())
                .flatten();
            output.relations.push(relation(
                document,
                repo.clone(),
                revision.clone(),
                kind.clone(),
                target.clone(),
                &name,
                destination,
                name.clone(),
                span,
                0.9,
                if target.is_some() {
                    RelationOrigin::Resolved
                } else {
                    RelationOrigin::Unresolved
                },
                false,
            ));
        }
    }
    for (target, span) in imports {
        if output.relations.len() >= max_relations {
            output.status = ParseStatus::Partial;
            output.diagnostics.push("relation budget exhausted".into());
            break;
        }
        let (resolved_target, ambiguous) = resolve(target.as_str());
        let resolved = resolved_target.is_some();
        output.relations.push(relation(
            document,
            repo.clone(),
            revision.clone(),
            RelationKind::Import,
            Some(module_id.clone()),
            &document.source_id,
            resolved_target,
            target.clone(),
            span.clone(),
            if ambiguous { 0.5 } else { 1.0 },
            if ambiguous {
                RelationOrigin::Ambiguous
            } else if resolved {
                RelationOrigin::Resolved
            } else {
                RelationOrigin::DirectSyntax
            },
            false,
        ));
        if output.relations.len() < max_relations {
            output.relations.push(relation(
                document,
                repo.clone(),
                revision.clone(),
                RelationKind::Dependency,
                Some(module_id.clone()),
                &document.source_id,
                None,
                target,
                span,
                0.75,
                RelationOrigin::Inferred,
                false,
            ));
        }
    }
    // Resolve only exact, unique identifier calls. Unknown and duplicate targets stay explicit.
    // Symbols are emitted in source order, so the owner of a position (the innermost symbol
    // around it) is found by binary search and a climb through the enclosing symbols. Line rules
    // know only where a symbol starts, so there the last one started owns the position.
    let symbol_starts = output
        .symbols
        .iter()
        .map(|symbol| symbol.span.start_byte)
        .collect::<Vec<_>>();
    debug_assert!(symbol_starts.is_sorted());
    let enclosing = exact_spans.then(|| {
        let mut parents = Vec::with_capacity(output.symbols.len());
        let mut open = Vec::<usize>::new();
        for (index, symbol) in output.symbols.iter().enumerate() {
            while open
                .last()
                .is_some_and(|last| output.symbols[*last].span.end_byte <= symbol.span.start_byte)
            {
                open.pop();
            }
            parents.push((open.last().copied().unwrap_or(0), symbol.span.end_byte));
            open.push(index);
        }
        parents
    });
    let owner_at = |position: usize| {
        let mut index = symbol_starts
            .partition_point(|start| *start <= position)
            .saturating_sub(1);
        if let Some(enclosing) = &enclosing {
            while index != 0 && enclosing[index].1 <= position {
                index = enclosing[index].0;
            }
        }
        index
    };
    let mut line_offset = 0usize;
    'relation_lines: for (line_index, line) in document.content.split_inclusive('\n').enumerate() {
        if output.relations.len() >= max_relations {
            output.status = ParseStatus::Partial;
            output.diagnostics.push("relation budget exhausted".into());
            break 'relation_lines;
        }
        if cancelled.load(Ordering::Relaxed) {
            output.status = ParseStatus::Cancelled;
            break 'relation_lines;
        }
        if started.elapsed() > limits.timeout {
            if output.status != ParseStatus::TimedOut {
                output.status = ParseStatus::TimedOut;
                output
                    .diagnostics
                    .push("parser time budget exceeded".into());
            }
            break 'relation_lines;
        }
        let mut declared = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let calls = call_sites(line, language);
        // Generated code can place thousands of calls on one line. Rule out
        // bracket references once before formatting and searching for each name.
        let has_brackets = !calls.is_empty() && line.contains('[');
        for (name_offset, token) in calls {
            if output.relations.len() >= max_relations {
                output.status = ParseStatus::Partial;
                output.diagnostics.push("relation budget exhausted".into());
                break 'relation_lines;
            }
            let owner_index = owner_at(line_offset + name_offset);
            let owner = &output.symbols[owner_index];
            // The name in a declaration is followed by its parameters, not called.
            if owner_index != 0
                && owner.name == token
                && owner.span.start_line == line_index + 1
                && declared.insert(owner_index)
            {
                continue;
            }
            if !seen.insert((owner_index, token)) {
                continue;
            }
            let (target, ambiguous) = resolve(token);
            let span = SourceSpan {
                start_byte: line_offset,
                end_byte: line_offset + line.trim_end_matches(['\r', '\n']).len(),
                start_line: line_index + 1,
                end_line: line_index + 1,
            };
            let dynamic = is_dynamic_call(line, token, has_brackets);
            output.relations.push(relation(
                document,
                repo.clone(),
                revision.clone(),
                RelationKind::Call,
                Some(owner.id.clone()),
                &owner.name,
                target.clone(),
                token.to_string(),
                span,
                if target.is_some() { 0.95 } else { 0.5 },
                if dynamic {
                    RelationOrigin::Dynamic
                } else if ambiguous {
                    RelationOrigin::Ambiguous
                } else if target.is_some() {
                    RelationOrigin::Resolved
                } else {
                    RelationOrigin::Unresolved
                },
                dynamic,
            ));
        }
        for InheritanceTarget {
            kind,
            name: target_name,
            offset,
            subject,
        } in inheritance_targets(line, language)
        {
            if output.relations.len() >= max_relations {
                output.status = ParseStatus::Partial;
                output.diagnostics.push("relation budget exhausted".into());
                break 'relation_lines;
            }
            let (target, _) = resolve(target_name.as_str());
            let resolved = target.is_some();
            let owner = subject
                .and_then(|name| declarations.get(name.as_str()))
                .copied()
                .flatten()
                .unwrap_or_else(|| &output.symbols[owner_at(line_offset + offset)]);
            let span = SourceSpan {
                start_byte: line_offset,
                end_byte: line_offset + line.trim_end_matches(['\r', '\n']).len(),
                start_line: line_index + 1,
                end_line: line_index + 1,
            };
            output.relations.push(relation(
                document,
                repo.clone(),
                revision.clone(),
                kind,
                Some(owner.id.clone()),
                &owner.name,
                target,
                target_name,
                span,
                0.9,
                if resolved {
                    RelationOrigin::Resolved
                } else {
                    RelationOrigin::Unresolved
                },
                false,
            ));
        }
        line_offset += line.len();
    }
    if use_syntax_tree {
        for relation in &mut output.relations {
            relation.parser_version = parser_version.into();
        }
    }
    output
}

fn code_value(document: &Document, key: &str) -> Option<String> {
    document
        .metadata
        .get("code")
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn declaration(
    line: &str,
    language: Language,
) -> Option<(String, SymbolKind, String, Option<String>)> {
    let mut normalized = line;
    loop {
        let previous = normalized;
        for modifier in [
            "export ",
            "async ",
            "public ",
            "private ",
            "protected ",
            "static ",
            "override ",
        ] {
            normalized = normalized.trim_start_matches(modifier);
        }
        if normalized == previous {
            break;
        }
    }
    let patterns: &[(&str, SymbolKind)] = match language {
        Language::Rust => &[
            ("pub fn ", SymbolKind::Function),
            ("fn ", SymbolKind::Function),
            ("pub struct ", SymbolKind::Struct),
            ("struct ", SymbolKind::Struct),
            ("pub enum ", SymbolKind::Enum),
            ("enum ", SymbolKind::Enum),
            ("pub trait ", SymbolKind::Trait),
            ("trait ", SymbolKind::Trait),
            ("mod ", SymbolKind::Module),
            ("const ", SymbolKind::Constant),
        ],
        Language::Python => &[
            ("def ", SymbolKind::Function),
            ("class ", SymbolKind::Class),
        ],
        Language::TypeScript | Language::JavaScript => &[
            ("function ", SymbolKind::Function),
            ("class ", SymbolKind::Class),
            ("interface ", SymbolKind::Interface),
            ("type ", SymbolKind::Struct),
            ("const ", SymbolKind::Constant),
            ("let ", SymbolKind::Variable),
        ],
        Language::Go => &[
            ("func ", SymbolKind::Function),
            ("type ", SymbolKind::Struct),
            ("const ", SymbolKind::Constant),
            ("var ", SymbolKind::Variable),
        ],
        Language::Java | Language::Cpp | Language::Swift | Language::Ruby => &[
            ("class ", SymbolKind::Class),
            ("interface ", SymbolKind::Interface),
            ("struct ", SymbolKind::Struct),
            ("func ", SymbolKind::Function),
            ("def ", SymbolKind::Function),
        ],
        Language::Unknown => &[],
    };
    for (prefix, kind) in patterns {
        if let Some(rest) = normalized.strip_prefix(prefix) {
            let name = rest
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .next()?
                .to_string();
            if name.is_empty() {
                continue;
            }
            let visibility =
                (line.starts_with("pub ") || line.starts_with("export ")).then(|| "public".into());
            return Some((name, kind.clone(), line.trim().to_string(), visibility));
        }
    }
    None
}

fn import_target(line: &str, language: Language) -> Option<String> {
    let target = match language {
        Language::Rust => line
            .strip_prefix("use ")
            .or_else(|| line.strip_prefix("mod "))?,
        Language::Python => line
            .strip_prefix("import ")
            .or_else(|| line.strip_prefix("from "))?,
        Language::TypeScript | Language::JavaScript => line.strip_prefix("import ")?,
        Language::Go | Language::Java | Language::Cpp | Language::Swift | Language::Ruby => {
            line.strip_prefix("import ")?
        }
        Language::Unknown => return None,
    };
    target
        .trim_matches([';', '\'', '"'])
        .split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .rfind(|part| {
            !part.is_empty()
                && !matches!(
                    *part,
                    "as" | "crate" | "from" | "import" | "mod" | "pub" | "self" | "super" | "use"
                )
        })
        .map(str::to_string)
}

fn is_doc_comment(line: &str, language: Language) -> bool {
    line.starts_with("///")
        || line.starts_with("/**")
        || (language == Language::Python && line.starts_with("#"))
}

fn alias_declaration(line: &str, language: Language) -> Option<(String, String)> {
    let eligible = match language {
        Language::Rust => line.starts_with("use ") || line.starts_with("pub use "),
        Language::Python => line.starts_with("import ") || line.starts_with("from "),
        Language::TypeScript | Language::JavaScript => {
            line.starts_with("import ") || line.starts_with("export ")
        }
        _ => false,
    };
    if !eligible {
        return None;
    }
    let (left, right) = line.split_once(" as ")?;
    let original = left
        .trim_matches(['{', '}', ';'])
        .rsplit(|value: char| !(value.is_alphanumeric() || value == '_'))
        .find(|value| !value.is_empty())?;
    let alias = right
        .trim_matches(['{', '}', ';'])
        .split(|value: char| !(value.is_alphanumeric() || value == '_'))
        .find(|value| !value.is_empty())?;
    Some((original.to_string(), alias.to_string()))
}

fn exported_name(line: &str, language: Language) -> Option<String> {
    alias_declaration(line, language)
        .map(|(_, alias)| alias)
        .or_else(|| declaration(line, language).map(|(name, _, _, _)| name))
}

/// Lexical rules the delimiter check needs for one language.
#[derive(Clone, Copy)]
struct LexRules {
    /// `//` line and `/* */` block comments.
    c_comments: bool,
    /// Block comments nest (Rust, Swift).
    nested_block_comments: bool,
    /// `#` starts a line comment (Python, Ruby).
    hash_comments: bool,
    /// `'` delimits a string (Python, Ruby, JavaScript, TypeScript).
    single_quote_string: bool,
    /// `'` starts a character literal only when one closes within a short
    /// char-literal form; otherwise it is a Rust lifetime/label or a C++
    /// digit separator and is ignored.
    char_literals: bool,
    /// `` ` `` delimits a template or raw string (JS/TS, Go).
    backtick_string: bool,
    /// `"""` (and `'''` where `'` is a string quote) triple-quoted strings.
    triple_quotes: bool,
    /// Rust raw strings `r"…"`, `r#"…"#`, `br"…"`.
    rust_raw_strings: bool,
}

impl LexRules {
    fn for_language(language: Language) -> Self {
        let mut rules = Self {
            c_comments: true,
            nested_block_comments: false,
            hash_comments: false,
            single_quote_string: false,
            char_literals: false,
            backtick_string: false,
            triple_quotes: false,
            rust_raw_strings: false,
        };
        match language {
            Language::Rust => {
                rules.nested_block_comments = true;
                rules.char_literals = true;
                rules.rust_raw_strings = true;
            }
            Language::Python => {
                rules.c_comments = false;
                rules.hash_comments = true;
                rules.single_quote_string = true;
                rules.triple_quotes = true;
            }
            Language::Ruby => {
                rules.c_comments = false;
                rules.hash_comments = true;
                rules.single_quote_string = true;
            }
            Language::TypeScript | Language::JavaScript => {
                rules.single_quote_string = true;
                rules.backtick_string = true;
            }
            Language::Go => {
                rules.char_literals = true;
                rules.backtick_string = true;
            }
            Language::Java => {
                rules.char_literals = true;
                rules.triple_quotes = true;
            }
            Language::Cpp => {
                rules.char_literals = true;
            }
            Language::Swift => {
                rules.nested_block_comments = true;
                rules.triple_quotes = true;
            }
            Language::Unknown => {
                rules.c_comments = false;
                rules.single_quote_string = true;
                rules.backtick_string = true;
            }
        }
        rules
    }
}

/// Byte length of a quoted literal starting at `start` (the opening quote),
/// including both quotes, or `None` when it never closes. Backslash escapes
/// apply unless `raw`.
fn quoted_len(bytes: &[u8], start: usize, quote: &[u8], raw: bool) -> Option<usize> {
    let mut index = start + quote.len();
    while index < bytes.len() {
        if !raw && bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index..].starts_with(quote) {
            return Some(index + quote.len() - start);
        }
        index += 1;
    }
    None
}

/// Length of a char literal at `start` (`'x'`, `'\n'`, `'\u{1F600}'`,
/// `'é'`), or `None` when the quote is a lifetime, label, or separator.
fn char_literal_len(bytes: &[u8], start: usize) -> Option<usize> {
    let next = *bytes.get(start + 1)?;
    if next == b'\\' {
        // The longest escape is `\u{10FFFF}`: at most 10 bytes after the quote.
        let window = bytes.get(start + 3..bytes.len().min(start + 13))?;
        return window
            .iter()
            .position(|byte| *byte == b'\'')
            .map(|offset| offset + 4);
    }
    if next == b'\'' || next == b'\n' {
        return None;
    }
    let width = match next {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    (bytes.get(start + 1 + width) == Some(&b'\'')).then_some(width + 2)
}

/// Whether brackets balance once the comments, strings, and char literals of
/// `language` are skipped. Apostrophes in comments, Rust lifetimes and
/// labels, and C++ digit separators must not read as unterminated quotes.
fn delimiters_balanced(content: &str, language: Language) -> bool {
    let rules = LexRules::for_language(language);
    let bytes = content.as_bytes();
    let mut stack = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        let rest = &bytes[index..];
        if (rules.c_comments && rest.starts_with(b"//")) || (rules.hash_comments && byte == b'#') {
            index = rest
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(bytes.len(), |offset| index + offset);
            continue;
        }
        if rules.c_comments && rest.starts_with(b"/*") {
            let mut depth = 1usize;
            index += 2;
            while index < bytes.len() && depth > 0 {
                if bytes[index..].starts_with(b"*/") {
                    depth -= 1;
                    index += 2;
                } else if rules.nested_block_comments && bytes[index..].starts_with(b"/*") {
                    depth += 1;
                    index += 2;
                } else {
                    index += 1;
                }
            }
            if depth > 0 {
                return false;
            }
            continue;
        }
        if rules.rust_raw_strings
            && (byte == b'r' || rest.starts_with(b"br"))
            && (index == 0
                || !(bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_'))
        {
            let open = index + if byte == b'b' { 2 } else { 1 };
            let hashes = bytes[open..]
                .iter()
                .take_while(|byte| **byte == b'#')
                .count();
            if bytes.get(open + hashes) == Some(&b'"') {
                let mut closing = vec![b'"'];
                closing.extend(std::iter::repeat_n(b'#', hashes));
                let body_start = open + hashes + 1;
                let Some(body) = bytes[body_start..]
                    .windows(closing.len())
                    .position(|window| window == closing.as_slice())
                else {
                    return false;
                };
                index = body_start + body + closing.len();
                continue;
            }
        }
        if rules.triple_quotes {
            let triple: &[u8] = if rest.starts_with(b"\"\"\"") {
                b"\"\"\""
            } else if rules.single_quote_string && rest.starts_with(b"'''") {
                b"'''"
            } else {
                b""
            };
            if !triple.is_empty() {
                let Some(length) = quoted_len(bytes, index, triple, false) else {
                    return false;
                };
                index += length;
                continue;
            }
        }
        let string_quote = byte == b'"'
            || (byte == b'\'' && rules.single_quote_string)
            || (byte == b'`' && rules.backtick_string);
        if string_quote {
            let raw = byte == b'`' && language == Language::Go;
            let Some(length) = quoted_len(bytes, index, &[byte], raw) else {
                return false;
            };
            index += length;
            continue;
        }
        if byte == b'\'' && rules.char_literals {
            index += char_literal_len(bytes, index).unwrap_or(1);
            continue;
        }
        match byte {
            b'(' | b'[' | b'{' => stack.push(byte),
            b')' if stack.pop() != Some(b'(') => return false,
            b']' if stack.pop() != Some(b'[') => return false,
            b'}' if stack.pop() != Some(b'{') => return false,
            _ => {}
        }
        index += 1;
    }
    stack.is_empty()
}

/// Keywords that can stand directly before an opening parenthesis.
fn is_call_like_keyword(name: &str, language: Language) -> bool {
    if matches!(name, "if" | "for" | "while" | "return" | "else" | "in") {
        return true;
    }
    match language {
        Language::Rust => matches!(
            name,
            "as" | "async"
                | "break"
                | "dyn"
                | "fn"
                | "impl"
                | "let"
                | "match"
                | "move"
                | "mut"
                | "pub"
                | "ref"
                | "where"
        ),
        Language::Python => matches!(
            name,
            "and"
                | "as"
                | "assert"
                | "await"
                | "case"
                | "def"
                | "del"
                | "elif"
                | "except"
                | "from"
                | "import"
                | "is"
                | "lambda"
                | "match"
                | "not"
                | "or"
                | "raise"
                | "with"
                | "yield"
        ),
        Language::TypeScript | Language::JavaScript => matches!(
            name,
            "async"
                | "await"
                | "case"
                | "catch"
                | "delete"
                | "do"
                | "function"
                | "keyof"
                | "new"
                | "of"
                | "switch"
                | "throw"
                | "typeof"
                | "void"
                | "with"
                | "yield"
        ),
        Language::Go => matches!(
            name,
            "case"
                | "chan"
                | "const"
                | "defer"
                | "func"
                | "go"
                | "import"
                | "range"
                | "switch"
                | "type"
                | "var"
        ),
        Language::Java | Language::Cpp | Language::Swift | Language::Ruby => matches!(
            name,
            "and"
                | "case"
                | "catch"
                | "def"
                | "elsif"
                | "fun"
                | "func"
                | "guard"
                | "let"
                | "not"
                | "or"
                | "switch"
                | "synchronized"
                | "throw"
                | "try"
                | "unless"
                | "until"
                | "var"
                | "when"
        ),
        Language::Unknown => false,
    }
}

/// Every `name(` of a line, as the byte offset of the name and the name.
fn call_sites(line: &str, language: Language) -> Vec<(usize, &str)> {
    let mut calls = Vec::new();
    let comment = match language {
        Language::Python | Language::Ruby => "#",
        _ => "//",
    };
    if line.trim_start().starts_with(comment) {
        return calls;
    }
    for (offset, character) in line.char_indices() {
        if character != '(' {
            continue;
        }
        let prefix = line[..offset].trim_end();
        let Some((start, _)) = prefix
            .char_indices()
            .rev()
            .take_while(|(_, value)| value.is_alphanumeric() || *value == '_')
            .last()
        else {
            continue;
        };
        let name = &prefix[start..];
        // `work.catch(` calls a method; `catch (` is syntax.
        let method = prefix[..start].ends_with('.');
        if method || !is_call_like_keyword(name, language) {
            calls.push((start, name));
        }
    }
    calls
}

fn is_dynamic_call(line: &str, token: &str, has_brackets: bool) -> bool {
    matches!(
        token,
        "eval" | "exec" | "getattr" | "send" | "apply" | "invoke"
    ) || (has_brackets && line.contains(&format!("[{token}]")))
}

struct InheritanceTarget {
    kind: RelationKind,
    name: String,
    /// Where in the line the relation is stated; the symbol there inherits.
    offset: usize,
    /// The implementing type when the line names it (`impl Trait for Type`).
    subject: Option<String>,
}

fn inheritance_targets(line: &str, language: Language) -> Vec<InheritanceTarget> {
    let mut targets = Vec::new();
    for (keyword, kind) in [
        (" extends ", RelationKind::Inheritance),
        (" implements ", RelationKind::Implementation),
    ] {
        if let Some((before, rest)) = line.split_once(keyword) {
            for target in rest
                .split([',', '{', ':'])
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                let name = target.split_whitespace().next().unwrap_or_default();
                if !name.is_empty() {
                    targets.push(InheritanceTarget {
                        kind: kind.clone(),
                        name: name.to_string(),
                        offset: before.len(),
                        subject: None,
                    });
                }
            }
        }
    }
    if language == Language::Rust && line.trim_start().starts_with("impl ") {
        let rest = line.trim_start().trim_start_matches("impl ");
        if let Some((interface, target)) = rest.split_once(" for ") {
            let target = target
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .trim_matches('{');
            targets.push(InheritanceTarget {
                kind: RelationKind::Implementation,
                name: interface.trim().to_string(),
                offset: 0,
                subject: target
                    .split(|value: char| !(value.is_alphanumeric() || value == '_'))
                    .next()
                    .map(str::to_string),
            });
            if !target.is_empty() {
                targets.push(InheritanceTarget {
                    kind: RelationKind::Reference,
                    name: target.to_string(),
                    offset: 0,
                    subject: None,
                });
            }
        }
    }
    targets
}

#[allow(clippy::too_many_arguments)]
fn relation(
    document: &Document,
    repository_id: Option<String>,
    revision: Option<String>,
    kind: RelationKind,
    from_symbol_id: Option<String>,
    from_name: &str,
    to_symbol_id: Option<String>,
    to_name: String,
    span: SourceSpan,
    confidence: f32,
    origin: RelationOrigin,
    dynamic: bool,
) -> CodeRelation {
    let resolved = to_symbol_id.is_some();
    let id = stable_hash(&format!(
        "{:?}:{}:{}:{}:{from_name}:{to_name}:{}:{}",
        kind,
        repository_id.as_deref().unwrap_or("none"),
        document.source_id,
        from_symbol_id.as_deref().unwrap_or("none"),
        span.start_byte,
        revision.as_deref().unwrap_or("none")
    ));
    CodeRelation {
        id,
        kind,
        from_symbol_id,
        from_name: from_name.into(),
        to_symbol_id,
        to_name,
        repository_id,
        revision,
        file: document.source_id.clone(),
        span,
        parser_version: BOUNDED_PARSER_VERSION.into(),
        confidence,
        origin,
        resolved,
        dynamic,
    }
}

fn symbol_id(
    repository: Option<&str>,
    revision: Option<&str>,
    file: &str,
    qualified: &str,
    kind: &SymbolKind,
    span: &SourceSpan,
) -> String {
    stable_hash(&format!(
        "{}:{}:{file}:{qualified}:{kind:?}:{}",
        repository.unwrap_or("local"),
        revision.unwrap_or("unknown"),
        span.start_byte
    ))
}

fn stable_hash(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(value.as_bytes());
    let mut output = String::with_capacity(71);
    output.push_str("sha256:");
    for byte in digest {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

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

    #[test]
    fn parser_emits_exact_revision_aware_symbol_spans() {
        let source = "/// Greets somebody.\npub fn greet(name: &str) {\n    println!(\"hello {name}\");\n}\n";
        let result = parse_document(
            &document("src/lib.rs", source),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(result.status, ParseStatus::Complete);
        let symbol = result
            .symbols
            .iter()
            .find(|value| value.name == "greet")
            .expect("greet symbol");
        assert_eq!(
            &source[symbol.span.start_byte..symbol.span.end_byte],
            "pub fn greet(name: &str) {"
        );
        assert_eq!(symbol.revision.as_deref(), Some("abc:main:committed"));
        assert_eq!(symbol.documentation.as_deref(), Some("Greets somebody."));
    }

    #[test]
    fn unsupported_oversized_and_cancelled_inputs_fail_safe() {
        let unknown = parse_document(
            &document("asset.bin", "value"),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(unknown.status, ParseStatus::Unsupported);
        let oversized = parse_document(
            &document("lib.rs", "12345"),
            &ParseLimits {
                max_bytes: 4,
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(oversized.status, ParseStatus::Oversized);
        let memory_limited = parse_document(
            &document("lib.rs", "fn value() {}"),
            &ParseLimits {
                max_bytes: 1_000,
                max_memory_bytes: 4,
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(memory_limited.status, ParseStatus::Oversized);
        assert!(
            memory_limited
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.contains("memory"))
        );
        let cancelled = parse_document(
            &document("lib.rs", "fn value() {}"),
            &ParseLimits::default(),
            &AtomicBool::new(true),
        );
        assert_eq!(cancelled.status, ParseStatus::Cancelled);
    }

    #[test]
    fn relation_cursors_bind_scope_and_corpus_revision() {
        let cursor = encode_relation_cursor(
            Some("relation-50".into()),
            7,
            "symbol",
            Some("work"),
            &["work".into()],
            RelationQuery::Impact,
            3,
            Some("feature"),
        )
        .expect("cursor");
        assert_eq!(
            decode_relation_cursor(
                &cursor,
                7,
                "symbol",
                Some("work"),
                &["work".into()],
                RelationQuery::Impact,
                3,
                Some("feature"),
            )
            .expect("decode"),
            Some("relation-50".into())
        );
        assert!(
            decode_relation_cursor(
                &cursor,
                8,
                "symbol",
                Some("work"),
                &["work".into()],
                RelationQuery::Impact,
                3,
                Some("feature"),
            )
            .expect_err("stale cursor")
            .to_string()
            .contains("stale")
        );
        assert!(
            decode_relation_cursor(
                &cursor,
                7,
                "symbol",
                Some("work"),
                &["personal".into()],
                RelationQuery::Impact,
                3,
                Some("feature"),
            )
            .expect_err("ACL-changed cursor")
            .to_string()
            .contains("scope")
        );
        assert!(
            decode_relation_cursor(
                &cursor,
                7,
                "symbol",
                Some("work"),
                &["work".into()],
                RelationQuery::Impact,
                3,
                None,
            )
            .expect_err("branch-changed cursor")
            .to_string()
            .contains("scope")
        );
    }

    #[test]
    fn remote_sanitization_removes_credentials_and_local_paths() {
        assert_eq!(
            sanitize_remote("https://token@example.com/org/repo.git?secret=1"),
            Some("https://example.com/org/repo".into())
        );
        assert_eq!(
            sanitize_remote("git@example.com:org/repo.git"),
            Some("https://example.com/org/repo".into())
        );
        assert_eq!(sanitize_remote("/Users/person/private/repo"), None);
    }

    #[test]
    fn revision_changes_derived_identity_and_cache_key() {
        let first = document("src/lib.rs", "pub fn greet() {}");
        let mut second = first.clone();
        second.metadata["code"]["revision"] = json!("def:feature:dirty");
        let cancel = AtomicBool::new(false);
        let first = parse_document(&first, &ParseLimits::default(), &cancel);
        let second = parse_document(&second, &ParseLimits::default(), &cancel);
        assert_ne!(first.symbols[0].id, second.symbols[0].id);
        assert_ne!(first.cache_key, second.cache_key);
    }

    #[test]
    fn relations_mark_duplicate_targets_ambiguous_and_capture_implementation() {
        let source = "trait Runner {}\nstruct Job {}\nimpl Runner for Job {}\nfn run() {}\nfn run() {}\nfn caller() { run(); }\n";
        let result = parse_document(
            &document("src/lib.rs", source),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        let ambiguous = result
            .relations
            .iter()
            .find(|relation| relation.kind == RelationKind::Call && relation.to_name == "run")
            .expect("ambiguous call");
        assert!(!ambiguous.resolved);
        assert_eq!(ambiguous.origin, RelationOrigin::Ambiguous);
        assert!(result.relations.iter().any(|relation| {
            relation.kind == RelationKind::Implementation && relation.to_name == "Runner"
        }));
    }

    #[test]
    fn top_level_declarations_leave_containers_and_imports_keep_terminal_symbols() {
        let result = parse_document(
            &document(
                "src/lib.rs",
                "use crate::foo::Bar;\nstruct A {}\nfn top_level() { Bar(); }\n",
            ),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        let function = result
            .symbols
            .iter()
            .find(|symbol| symbol.name == "top_level")
            .expect("top-level function");
        assert_eq!(function.qualified_name, "top_level");
        assert_eq!(function.container, None);
        assert!(result.relations.iter().any(|relation| {
            relation.kind == RelationKind::Import && relation.to_name == "Bar"
        }));
    }

    #[test]
    fn symbol_budget_returns_a_partial_rebuildable_projection() {
        let result = parse_document(
            &document("src/lib.rs", "fn one() {}\nfn two() {}\n"),
            &ParseLimits {
                max_symbols: 2,
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(result.status, ParseStatus::Partial);
        assert_eq!(result.symbols.len(), 2);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|value| value.contains("symbol budget"))
        );
        let relation_limited = parse_document(
            &document("src/lib.rs", "fn one() { two(); }\nfn two() {}\n"),
            &ParseLimits {
                max_relations: 0,
                ..ParseLimits::default()
            },
            &AtomicBool::new(false),
        );
        assert_eq!(relation_limited.status, ParseStatus::Partial);
        assert!(relation_limited.relations.is_empty());
    }

    #[test]
    fn repository_identity_tracks_branch_detached_and_dirty_without_leaking_paths() {
        let directory = tempdir().expect("repository");
        let run = |arguments: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(directory.path())
                .args(arguments)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("git command");
            assert!(status.success(), "git {arguments:?}");
        };
        run(&["init", "-b", "main"]);
        std::fs::write(directory.path().join("lib.rs"), "fn one() {}\n").expect("source");
        run(&["add", "lib.rs"]);
        run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ]);
        run(&[
            "remote",
            "add",
            "origin",
            "https://token@example.com/org/repo.git",
        ]);
        let clean = inspect_repository(directory.path()).expect("clean identity");
        assert_eq!(clean.branch.as_deref(), Some("main"));
        assert!(!clean.dirty);
        assert_eq!(
            clean.canonical_remote.as_deref(),
            Some("https://example.com/org/repo")
        );
        assert!(
            !serde_json::to_string(&clean)
                .expect("identity JSON")
                .contains(directory.path().to_string_lossy().as_ref())
        );

        std::fs::write(directory.path().join("lib.rs"), "fn changed() {}\n").expect("change");
        assert!(
            inspect_repository(directory.path())
                .expect("dirty identity")
                .dirty
        );
        run(&["checkout", "--detach"]);
        let detached = inspect_repository(directory.path()).expect("detached identity");
        assert!(detached.detached);
        assert_eq!(detached.branch, None);
    }

    #[cfg(unix)]
    #[test]
    fn repository_inspection_never_runs_repository_configured_programs() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempdir().expect("repository");
        let marker = directory.path().join("fsmonitor-ran");
        let script = directory.path().join("monitor.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let repository = directory.path().join("repo");
        std::fs::create_dir(&repository).expect("repo dir");
        let run = |arguments: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&repository)
                .args(arguments)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("git command");
            assert!(status.success(), "git {arguments:?}");
        };
        run(&["init", "-b", "main"]);
        std::fs::write(repository.join("lib.rs"), "fn one() {}\n").expect("source");
        run(&[
            "config",
            "core.fsmonitor",
            script.to_str().expect("utf8 path"),
        ]);

        let identity = inspect_repository(&repository).expect("identity");
        assert!(identity.git_available);
        assert!(identity.dirty, "the untracked file is still reported");
        assert!(
            !marker.exists(),
            "core.fsmonitor from an untrusted repository must never execute"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hung_subprocesses_are_killed_at_the_deadline() {
        let started = Instant::now();
        let mut command = Command::new("sleep");
        command.arg("10");
        assert_eq!(run_bounded(command, Duration::from_millis(100)), None);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn oversized_output_is_truncated_but_still_reported_non_empty() {
        let mut command = Command::new("sh");
        command.args(["-c", "yes dirty | head -c 1000000"]);
        let output = run_bounded(command, Duration::from_secs(5)).expect("output");
        assert!(!output.is_empty());
        assert!(output.len() as u64 <= MAX_GIT_OUTPUT_BYTES);
    }

    #[test]
    fn default_branch_prefers_origin_head_then_main_then_master() {
        let directory = tempdir().expect("repository");
        let run = |arguments: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(directory.path())
                .args(arguments)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("git command");
            assert!(status.success(), "git {arguments:?}");
        };
        run(&["init", "-b", "master"]);
        assert_eq!(default_branch(directory.path()), None, "unborn branch");
        std::fs::write(directory.path().join("lib.rs"), "fn one() {}\n").expect("source");
        run(&["add", "lib.rs"]);
        run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "fixture",
        ]);
        assert_eq!(default_branch(directory.path()).as_deref(), Some("master"));
        run(&["branch", "main"]);
        assert_eq!(default_branch(directory.path()).as_deref(), Some("main"));
        run(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        run(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ]);
        assert_eq!(default_branch(directory.path()).as_deref(), Some("trunk"));
        let identity = inspect_repository(directory.path()).expect("identity");
        assert_eq!(identity.default_branch.as_deref(), Some("trunk"));
        assert!(!identity.shallow);
        assert!(!identity.worktree);
    }

    #[test]
    fn plain_directories_receive_distinct_explicit_no_git_identities() {
        let first = tempdir().expect("first root");
        let second = tempdir().expect("second root");
        let first = inspect_repository(first.path()).expect("first identity");
        let second = inspect_repository(second.path()).expect("second identity");
        assert!(!first.git_available);
        assert_ne!(first.repository_id, second.repository_id);
        assert_eq!(first.commit_sha, None);
    }

    #[test]
    fn same_named_local_git_repositories_without_remotes_do_not_collapse() {
        let parent = tempdir().expect("parent");
        let first = parent.path().join("one/repo");
        let second = parent.path().join("two/repo");
        for repository in [&first, &second] {
            std::fs::create_dir_all(repository).expect("repository directory");
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(repository)
                    .args(["init", "-b", "main"])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .expect("git init")
                    .success()
            );
        }
        let first = inspect_repository(&first).expect("first identity");
        let second = inspect_repository(&second).expect("second identity");
        assert_eq!(first.display_name, second.display_name);
        assert_ne!(first.repository_id, second.repository_id);
    }

    #[test]
    fn generated_vendor_and_worktree_paths_are_classified_without_becoming_authority() {
        assert_eq!(
            is_generated_or_vendor(Path::new("src/lib.rs")),
            (false, false)
        );
        assert_eq!(
            is_generated_or_vendor(Path::new("dist/app.js")),
            (true, false)
        );
        assert_eq!(
            is_generated_or_vendor(Path::new("vendor/lib.rs")),
            (false, true)
        );
        assert_eq!(
            is_generated_or_vendor(Path::new("node_modules/pkg/index.js")),
            (false, true)
        );
        assert_eq!(
            is_generated_or_vendor(Path::new(".worktrees/topic/src/lib.rs")),
            (true, false)
        );
    }

    #[test]
    fn delimiter_check_ignores_lifetimes_char_literals_and_comment_apostrophes() {
        let balanced = [
            (Language::Rust, "fn f<'a>(x: &'a str) -> &'a str { x }"),
            (
                Language::Rust,
                "// don't panic\nfn f() { let c = '{'; let q = '\\''; }",
            ),
            (Language::Rust, "fn f() { 'outer: loop { break 'outer; } }"),
            (
                Language::Rust,
                "fn f() { let e = '\\u{1F600}'; let b = b'('; let u = 'é'; }",
            ),
            (Language::Rust, "/* it's /* nested */ ( */ fn f() {}"),
            (Language::Rust, "fn f() { let s = r#\"a \" ( { \"#; }"),
            (Language::Rust, "fn f() { let s = \"(\"; }"),
            (
                Language::Python,
                "# it's fine\ndef f():\n    return {'a': (1, 2)}\n",
            ),
            (
                Language::Python,
                "def f():\n    \"\"\"Don't ( parse \"quotes\".\"\"\"\n    return []\n",
            ),
            (Language::Ruby, "# it's ok\ndef f\n  [1, 2]\nend\n"),
            (
                Language::Cpp,
                "int x = 1'000'000; // can't\nint f() { return '}'; }",
            ),
            (Language::Go, "// it's\nfunc f() { r := '{'; s := `(` }"),
            (
                Language::TypeScript,
                "// don't\nconst f = () => { return `${a}(`; };",
            ),
            (
                Language::Java,
                "// it's\nclass A { char c = '('; String s = \"\"\"\n ) \"quoted\" \n\"\"\"; }",
            ),
            (Language::Swift, "// it's\nfunc f() { let s = \"(\" }"),
        ];
        for (language, source) in balanced {
            assert!(
                delimiters_balanced(source, language),
                "{language:?} must be balanced: {source}"
            );
        }
        let unbalanced = [
            (Language::Rust, "fn broken() {\n"),
            (Language::Rust, "fn f() { let s = \"unterminated; }"),
            (Language::Rust, "/* unterminated ( */ /* "),
            (Language::Python, "def f(:\n    pass)\n]"),
            (Language::Cpp, "int f() { return ']'; ]"),
        ];
        for (language, source) in unbalanced {
            assert!(
                !delimiters_balanced(source, language),
                "{language:?} must be unbalanced: {source}"
            );
        }
    }

    #[test]
    fn rust_files_with_lifetimes_parse_completely_and_chunk_by_symbol() {
        let source = "// Don't split me.\npub fn first<'a>(value: &'a str) -> &'a str {\n    value\n}\n\npub fn second() -> char {\n    '{'\n}\n";
        let parsed = parse_document(
            &document("src/lib.rs", source),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(
            parsed.status,
            ParseStatus::Complete,
            "{:?}",
            parsed.diagnostics
        );
        assert!(parsed.symbols.iter().any(|symbol| symbol.name == "second"));
    }

    #[test]
    fn stable_hash_is_lowercase_hex_sha256() {
        assert_eq!(
            stable_hash(""),
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let document = document("src/lib.rs", "fn one() {}\n");
        let parsed = parse_document(&document, &ParseLimits::default(), &AtomicBool::new(false));
        assert_eq!(parsed.content_hash, stable_hash(&document.content));
        assert_eq!(
            parsed.cache_key,
            parser_cache_key(&document, &ParseLimits::default())
        );
    }

    #[test]
    fn call_owners_and_containers_resolve_by_source_order() {
        let source = "struct Outer {}\nstruct Outer {}\nfn first() {\n    helper();\n}\nfn helper() {}\nfn second() {\n    first();\n}\n";
        let parsed = parse_document(
            &document("src/lib.rs", source),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(parsed.status, ParseStatus::Complete);
        let id_of = |name: &str| {
            parsed
                .symbols
                .iter()
                .find(|symbol| symbol.name == name)
                .map(|symbol| symbol.id.clone())
        };
        let calls = parsed
            .relations
            .iter()
            .filter(|relation| relation.kind == RelationKind::Call)
            .collect::<Vec<_>>();
        let helper_call = calls
            .iter()
            .find(|relation| relation.to_name == "helper")
            .expect("helper call");
        assert_eq!(helper_call.from_symbol_id, id_of("first"));
        let first_call = calls
            .iter()
            .find(|relation| relation.to_name == "first")
            .expect("first call");
        assert_eq!(first_call.from_symbol_id, id_of("second"));
    }

    #[test]
    fn the_relation_pass_honours_the_time_budget() {
        let limits = ParseLimits {
            timeout: Duration::ZERO,
            ..ParseLimits::default()
        };
        let parsed = parse_document(
            &document("src/lib.rs", "fn one() { two(); }\nfn two() { one(); }\n"),
            &limits,
            &AtomicBool::new(false),
        );
        assert_eq!(parsed.status, ParseStatus::TimedOut);
        assert!(
            !parsed
                .relations
                .iter()
                .any(|relation| relation.kind == RelationKind::Call),
            "a timed-out parse must not keep scanning for calls"
        );
        assert_eq!(
            parsed
                .diagnostics
                .iter()
                .filter(|value| value.contains("time budget"))
                .count(),
            1
        );
    }

    #[test]
    fn malformed_sources_are_partial_and_alias_exports_dependencies_and_overrides_are_explicit() {
        let malformed = parse_document(
            &document("src/lib.rs", "fn broken() {\n"),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        assert_eq!(malformed.status, ParseStatus::Partial);
        assert!(
            malformed
                .diagnostics
                .iter()
                .any(|value| value.contains("unbalanced"))
        );

        let source = "import { original as alias } from './module';\nexport function visible() {}\nclass Child extends Base {\n  override function run() {}\n}\n";
        let parsed = parse_document(
            &document("src/example.ts", source),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        let alias = parsed
            .symbols
            .iter()
            .find(|symbol| symbol.name == "alias")
            .expect("alias declaration");
        assert_eq!(alias.aliases, ["original"]);
        for kind in [
            RelationKind::Import,
            RelationKind::Dependency,
            RelationKind::Export,
            RelationKind::Inheritance,
            RelationKind::Override,
        ] {
            assert!(
                parsed
                    .relations
                    .iter()
                    .any(|relation| relation.kind == kind),
                "missing {kind:?} relation"
            );
        }
        assert!(
            parsed
                .relations
                .iter()
                .any(|relation| { relation.kind == RelationKind::Override && !relation.resolved })
        );
        let module = parsed
            .symbols
            .iter()
            .find(|symbol| symbol.kind == SymbolKind::Module)
            .expect("file module symbol");
        assert!(parsed.relations.iter().any(|relation| {
            relation.kind == RelationKind::Import
                && relation.from_symbol_id.as_deref() == Some(module.id.as_str())
                && relation.origin == RelationOrigin::DirectSyntax
        }));

        let dynamic = parse_document(
            &document(
                "src/dynamic.py",
                "def caller():\n    getattr(target, name)()\n",
            ),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        );
        assert!(dynamic.relations.iter().any(|relation| {
            relation.kind == RelationKind::Call
                && relation.to_name == "getattr"
                && relation.dynamic
                && relation.origin == RelationOrigin::Dynamic
                && !relation.resolved
        }));
    }

    fn tree(path: &str, content: &str) -> ParseOutput {
        TreeSitterParser.parse(
            &document(path, content),
            &ParseLimits::default(),
            &AtomicBool::new(false),
        )
    }

    /// `(caller, callee)` names of every call relation.
    fn calls(output: &ParseOutput) -> Vec<(&str, &str)> {
        output
            .relations
            .iter()
            .filter(|relation| relation.kind == RelationKind::Call)
            .map(|relation| (relation.from_name.as_str(), relation.to_name.as_str()))
            .collect()
    }

    #[test]
    fn a_declaration_is_not_a_call_from_the_symbol_above_it() {
        let output = tree(
            "src/job.rs",
            "struct Job;\nimpl Job {\n    fn first(&self) {}\n    pub fn second(&self) {\n        self.first();\n    }\n}\n",
        );
        assert_eq!(calls(&output), [("second", "first")]);
        let output = tree(
            "src/job.ts",
            "export function first() {}\nexport function second() { first(); }\n",
        );
        assert_eq!(calls(&output), [("second", "first")]);
        let output = tree(
            "src/Job.swift",
            "class Job {\n  func first() {}\n  func second() {\n    first()\n  }\n}\n",
        );
        assert_eq!(calls(&output), [("second", "first")]);
        // A one-line recursion is still a call.
        let output = tree("src/lib.rs", "fn spin() { spin(); }\n");
        assert_eq!(calls(&output), [("spin", "spin")]);
    }

    #[test]
    fn calls_belong_to_the_symbol_that_encloses_them() {
        let output = tree(
            "app/run.py",
            "def main():\n    pass\n\nif __name__ == \"__main__\":\n    main()\n",
        );
        assert_eq!(calls(&output), [("run", "main")]);
        let output = tree(
            "src/lib.rs",
            "fn helper() {}\nfn caller() {\n    const LIMIT: usize = 3;\n    helper();\n}\n",
        );
        assert_eq!(calls(&output), [("caller", "helper")]);
    }

    #[test]
    fn inheritance_starts_at_the_declared_type() {
        let output = tree(
            "src/shape.ts",
            "class Base {}\nfunction other() {}\nexport class Child extends Base {}\n",
        );
        let relation = output
            .relations
            .iter()
            .find(|relation| relation.kind == RelationKind::Inheritance)
            .expect("inheritance");
        assert_eq!(relation.from_name, "Child");
        let output = tree(
            "src/lib.rs",
            "trait Runner {}\nstruct Job;\nfn other() {}\nimpl Runner for Job {}\n",
        );
        let relation = output
            .relations
            .iter()
            .find(|relation| relation.kind == RelationKind::Implementation)
            .expect("implementation");
        assert_eq!(relation.from_name, "Job");
    }

    #[test]
    fn ambiguous_implementation_subjects_fall_back_to_the_enclosing_owner() {
        let source =
            "trait Runner {}\nstruct Job;\nstruct Job;\nstruct Job;\nimpl Runner for Job {}\n";
        let output = tree("src/lib.rs", source);
        let implementation = output
            .relations
            .iter()
            .find(|relation| relation.kind == RelationKind::Implementation)
            .expect("implementation");
        assert_eq!(
            implementation.from_symbol_id.as_ref(),
            Some(&output.symbols[0].id)
        );
        assert_eq!(implementation.to_name, "Runner");
        assert!(implementation.resolved);
    }

    #[test]
    fn alias_collisions_stay_ambiguous_and_missing_calls_stay_unresolved() {
        let source = "use crate::other as work;\nfn work() {}\nfn f() { work(); absent(); }\n";
        for output in [
            tree("src/lib.rs", source),
            parse_document(
                &document("src/lib.rs", source),
                &ParseLimits::default(),
                &AtomicBool::new(false),
            ),
        ] {
            let calls = output
                .relations
                .iter()
                .filter(|relation| relation.kind == RelationKind::Call)
                .map(|relation| {
                    (
                        relation.to_name.as_str(),
                        &relation.origin,
                        relation.to_symbol_id.as_ref(),
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                calls,
                [
                    ("work", &RelationOrigin::Ambiguous, None),
                    ("absent", &RelationOrigin::Unresolved, None),
                ]
            );
        }
    }

    #[test]
    fn dynamic_calls_keep_whole_line_bracket_matches_and_builtin_names() {
        let output = tree(
            "src/run.js",
            "a(); b(); c(); arr[b]; arr[ab];\ninvoke(); b();\n",
        );
        let calls = output
            .relations
            .iter()
            .filter(|relation| relation.kind == RelationKind::Call)
            .map(|relation| (relation.to_name.as_str(), relation.dynamic))
            .collect::<Vec<_>>();
        assert_eq!(
            calls,
            [
                ("a", false),
                ("b", true),
                ("c", false),
                ("invoke", true),
                ("b", false)
            ]
        );
    }

    #[test]
    fn keywords_and_comments_are_not_calls() {
        let output = tree(
            "src/view.tsx",
            "function step() {}\nfunction view() {\n  // step() runs later\n  if (ready) return (\n    step()\n  )\n  try { work.catch(step) } catch (error) {}\n}\n",
        );
        assert_eq!(calls(&output), [("view", "step"), ("view", "catch")]);
        let output = tree(
            "src/lib.rs",
            "pub(crate) struct Job;\npub(super) fn pair() {\n    let (a, b) = (1, 2);\n    return (a);\n}\n",
        );
        assert_eq!(calls(&output), []);
        let output = tree(
            "main.go",
            "package main\n\nimport (\n\t\"fmt\"\n)\n\nfunc (q *Queue) Push() {\n\tfmt.Println(1)\n}\n",
        );
        assert_eq!(calls(&output), [("Push", "Println")]);
        let output = tree(
            "app/match.py",
            "def find(value):\n    # find(value) is slow\n    return re.match(value) and (value)\n",
        );
        assert_eq!(calls(&output), [("find", "match")]);
    }

    #[test]
    fn a_blank_line_does_not_end_a_line_rule_container() {
        for newline in ["\n", "\r\n"] {
            let source = [
                "class Job",
                "  def first",
                "  end",
                "",
                "  def second",
                "  end",
                "end",
                "",
            ]
            .join(newline);
            let output = tree("lib/job.rb", &source);
            let names = output
                .symbols
                .iter()
                .skip(1)
                .map(|symbol| symbol.qualified_name.as_str())
                .collect::<Vec<_>>();
            assert_eq!(names, ["Job", "Job::first", "Job::second"]);
        }
    }

    #[test]
    fn linked_worktrees_and_subdirectories_are_told_apart() {
        let directory = tempdir().expect("repository");
        let root = directory.path().join("main");
        std::fs::create_dir_all(root.join("crates/core")).expect("directories");
        std::fs::write(root.join("crates/core/lib.rs"), "fn one() {}\n").expect("source");
        let run = |arguments: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(["-c", "user.name=Fixture"])
                .args(["-c", "user.email=fixture@example.invalid"])
                .args(arguments)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("git command");
            assert!(status.success(), "git {arguments:?}");
        };
        run(&["init", "-b", "main"]);
        run(&["add", "."]);
        run(&["commit", "-m", "fixture"]);
        run(&["worktree", "add", "../linked"]);
        let nested = inspect_repository(&root.join("crates/core")).expect("subdirectory");
        assert!(!nested.worktree, "a subdirectory is not a linked worktree");
        let linked = inspect_repository(&directory.path().join("linked")).expect("worktree");
        assert!(linked.worktree);
        assert!(!linked.submodule, "a linked worktree is not a submodule");
    }
}
