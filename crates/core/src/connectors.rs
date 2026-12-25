use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use ignore::WalkBuilder;
use reqwest::Url;
use serde_json::json;

use crate::code_intelligence::{inspect_repository, is_generated_or_vendor};
use crate::model::Document;

mod office_documents;
mod starlight;

const TEXT_EXTENSIONS: &[&str] = &[
    "c", "cc", "cpp", "cs", "css", "go", "h", "hpp", "html", "java", "js", "jsx", "json", "kt",
    "md", "mdx", "mjs", "py", "rb", "rs", "rst", "sh", "sol", "sql", "swift", "toml", "ts", "tsx",
    "txt", "xml", "yaml", "yml", "zsh",
];

/// Why a source run stopped before it was finished. A run's recorded status is
/// taken from this type, never from the text of an error: source names and
/// paths are part of that text, and one can well be called "budget".
#[derive(Debug)]
pub enum SourceStop {
    Cancelled(String),
    BudgetExceeded(String),
}

impl std::fmt::Display for SourceStop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Cancelled(message) | Self::BudgetExceeded(message)) = self;
        formatter.write_str(message)
    }
}

impl std::error::Error for SourceStop {}

#[derive(Clone, Debug, serde::Serialize)]
pub struct FilesystemPlan {
    pub documents: usize,
    pub bytes: u64,
    /// Number of credential-shaped paths excluded before the walker reads
    /// their contents. A pruned credential directory counts as one path.
    pub secret_paths_skipped: usize,
    /// Whether the walk covered the entire source within the requested
    /// budgets. `false` means the walk stopped at a budget, so the plan is a
    /// bounded sample of a larger corpus and must never authorize a
    /// full-corpus (reconciling) sync.
    pub complete: bool,
}

/// Walk a filesystem source and report its scope.
///
/// When `sample` is false (the default, fail-closed mode) the walk errors as
/// soon as the document or byte budget is exceeded. When `sample` is true the
/// walk instead stops at the requested budgets and reports the bounded prefix
/// with `complete: false`, so an explicitly sampled validation can authorize
/// an equally bounded non-reconciling run without ever blessing a full
/// corpus. The wall-clock budget stays a hard error in both modes: a walk
/// that cannot finish within its time budget must never be blessed.
pub fn filesystem_plan(
    root: &Path,
    excludes: &[String],
    max_documents: usize,
    max_bytes: u64,
    max_duration: Duration,
    sample: bool,
) -> Result<FilesystemPlan> {
    filesystem_plan_with_options(
        root,
        excludes,
        true,
        max_documents,
        max_bytes,
        max_duration,
        sample,
    )
}

pub fn filesystem_plan_with_options(
    root: &Path,
    excludes: &[String],
    exclude_sensitive_files: bool,
    max_documents: usize,
    max_bytes: u64,
    max_duration: Duration,
    sample: bool,
) -> Result<FilesystemPlan> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("source root does not exist: {}", root.display()))?;
    if exclude_sensitive_files && is_sensitive_path(&canonical_root) {
        return Ok(FilesystemPlan {
            documents: 0,
            bytes: 0,
            secret_paths_skipped: 1,
            complete: true,
        });
    }
    let filter_root = canonical_root.clone();
    let filter_excludes = excludes.to_vec();
    let skipped_paths = Arc::new(AtomicUsize::new(0));
    let filter_skipped_paths = Arc::clone(&skipped_paths);
    let started = Instant::now();
    let mut plan = FilesystemPlan {
        documents: 0,
        bytes: 0,
        secret_paths_skipped: 0,
        complete: true,
    };
    for entry in WalkBuilder::new(&canonical_root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(move |entry| {
            if is_generated(entry.path(), &filter_root)
                || is_excluded(entry.path(), &filter_root, &filter_excludes)
            {
                return false;
            }
            if exclude_sensitive_files && is_sensitive_path(entry.path()) {
                filter_skipped_paths.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            true
        })
        .build()
    {
        anyhow::ensure!(
            started.elapsed() <= max_duration,
            SourceStop::BudgetExceeded(format!(
                "filesystem planning exceeded the {} second source budget",
                max_duration.as_secs()
            ))
        );
        let entry = entry?;
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        let Some(limit) = file_size_limit(entry.path()) else {
            continue;
        };
        let bytes = match entry.path().metadata() {
            Ok(metadata) => metadata.len(),
            Err(error) if file_was_removed(entry.path(), &error) => continue,
            Err(error) => return Err(error.into()),
        };
        if bytes == 0 || bytes > limit {
            continue;
        }
        if sample {
            // Stop at the requested budgets instead of failing; the reported
            // scope never exceeds them and the plan is marked partial. The
            // time budget is still enforced above as a hard error.
            if plan.documents >= max_documents || plan.bytes.saturating_add(bytes) > max_bytes {
                plan.complete = false;
                plan.secret_paths_skipped = skipped_paths.load(Ordering::Relaxed);
                return Ok(plan);
            }
        } else {
            anyhow::ensure!(
                plan.documents < max_documents,
                SourceStop::BudgetExceeded(format!(
                    "filesystem source exceeds the {max_documents} document budget"
                ))
            );
            anyhow::ensure!(
                plan.bytes.saturating_add(bytes) <= max_bytes,
                SourceStop::BudgetExceeded(format!(
                    "filesystem source exceeds the {max_bytes} byte budget"
                ))
            );
        }
        plan.documents = plan.documents.saturating_add(1);
        plan.bytes = plan.bytes.saturating_add(bytes);
    }
    plan.secret_paths_skipped = skipped_paths.load(Ordering::Relaxed);
    Ok(plan)
}

pub fn filesystem_documents(root: &Path, source: &str, project: &str) -> Result<Vec<Document>> {
    filesystem_documents_with_excludes(root, source, project, &[])
}

pub fn filesystem_documents_with_excludes(
    root: &Path,
    source: &str,
    project: &str,
    excludes: &[String],
) -> Result<Vec<Document>> {
    filesystem_documents_with_options(root, source, project, excludes, true)
}

pub fn filesystem_documents_with_options(
    root: &Path,
    source: &str,
    project: &str,
    excludes: &[String],
    exclude_sensitive_files: bool,
) -> Result<Vec<Document>> {
    filesystem_document_iter_with_options(root, source, project, excludes, exclude_sensitive_files)?
        .collect()
}

pub fn filesystem_document_iter_with_options(
    root: &Path,
    source: &str,
    project: &str,
    excludes: &[String],
    exclude_sensitive_files: bool,
) -> Result<Box<dyn Iterator<Item = Result<Document>>>> {
    let canonical_root = root
        .canonicalize()
        .with_context(|| format!("source root does not exist: {}", root.display()))?;
    if exclude_sensitive_files && is_sensitive_path(&canonical_root) {
        return Ok(Box::new(std::iter::empty()));
    }
    let filter_root = canonical_root.clone();
    let filter_excludes = excludes.to_vec();
    let document_root = canonical_root.clone();
    let repository = inspect_repository(&canonical_root)?;
    let starlight = starlight::StarlightSite::detect(&canonical_root);
    let source = source.to_string();
    let project = project.to_string();
    let iterator = WalkBuilder::new(&canonical_root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(move |entry| {
            if is_generated(entry.path(), &filter_root)
                || is_excluded(entry.path(), &filter_root, &filter_excludes)
            {
                return false;
            }
            if exclude_sensitive_files && is_sensitive_path(entry.path()) {
                return false;
            }
            true
        })
        .build()
        .filter_map(move |entry| match entry {
            Err(error) => Some(Err(error.into())),
            Ok(entry) => {
                match filesystem_document(
                    &entry,
                    &document_root,
                    &source,
                    &project,
                    &repository,
                    starlight.as_ref(),
                ) {
                    Ok(Some(document)) => Some(Ok(document)),
                    Ok(None) => None,
                    Err(error) => Some(Err(error)),
                }
            }
        });
    Ok(Box::new(iterator))
}

fn filesystem_document(
    entry: &ignore::DirEntry,
    canonical_root: &Path,
    source: &str,
    project: &str,
    repository: &crate::code_intelligence::RepositoryIdentity,
    starlight: Option<&starlight::StarlightSite>,
) -> Result<Option<Document>> {
    let path = entry.path();
    if !entry.file_type().is_some_and(|kind| kind.is_file()) {
        return Ok(None);
    }
    let Some(limit) = file_size_limit(path) else {
        return Ok(None);
    };
    let metadata = match path.metadata() {
        Ok(metadata) => metadata,
        Err(error) if file_was_removed(path, &error) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if metadata.len() > limit {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    match std::fs::File::open(path).and_then(|file| file.take(limit + 1).read_to_end(&mut bytes)) {
        Ok(_) => {}
        Err(error) if file_was_removed(path, &error) => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to read filesystem document {}", path.display()));
        }
    }
    if bytes.len() as u64 > limit {
        return Ok(None);
    }
    // `sync-files` also accepts a single file as its root. In that case the
    // walker yields the root itself, so stripping the root produces an empty
    // path and would collapse every one-file import onto the same source ID.
    // Use the filename as the stable relative identity for that shape while
    // preserving directory-root identities.
    let relative = if path == canonical_root {
        path.file_name().map(Path::new).unwrap_or(path)
    } else {
        path.strip_prefix(canonical_root).unwrap_or(path)
    };
    let updated_at = metadata
        .modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now);
    let relative_text = relative.to_string_lossy().into_owned();
    let (content, extraction) = match office_documents::Format::for_path(path) {
        Some(format) => match format.extract(&bytes) {
            Ok(extracted) => {
                let content = if extracted.content.is_empty() {
                    // Make a scan discoverable by filename without inventing
                    // source text. The metadata carries the no-text marker.
                    relative_text.clone()
                } else {
                    extracted.content
                };
                (content, Some(extracted.metadata))
            }
            Err(_) => {
                tracing::debug!(source, "skipping an unreadable or over-limit PDF or DOCX");
                return Ok(None);
            }
        },
        None => match String::from_utf8(bytes) {
            Ok(content) if !content.trim().is_empty() => (content, None),
            _ => return Ok(None),
        },
    };
    let is_code = crate::code_intelligence::detect_language(&relative_text)
        != crate::code_intelligence::Language::Unknown;
    // Code evidence uses repository-qualified identities; ordinary filesystem
    // documents retain their existing relative source IDs. Neither URI shape
    // discloses the private absolute host path.
    let mut uri = Url::parse(if is_code {
        "code://repository"
    } else {
        "cortana://filesystem"
    })
    .context("filesystem identity cannot be represented as a safe URI")?;
    {
        let mut segments = uri
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("filesystem URI cannot accept relative path segments"))?;
        if is_code {
            segments.push(&repository.repository_id);
        }
        for component in relative.components() {
            if let Some(component) = component.as_os_str().to_str() {
                segments.push(component);
            }
        }
    }
    let mut document_metadata = json!({
        "root": canonical_root.file_name().and_then(|name| name.to_str()),
        "extension": path.extension().and_then(|extension| extension.to_str()),
        "bytes": metadata.len(),
    });
    if let Some(extraction) = extraction {
        document_metadata["extraction"] = extraction;
    }
    if is_code {
        let (generated, vendor) = is_generated_or_vendor(relative);
        let mut code = repository.metadata();
        code["generated"] = json!(generated);
        code["vendor"] = json!(vendor);
        document_metadata["code"] = code;
    }
    let title = if let Some(page) = starlight.and_then(|site| site.page(relative, &content)) {
        uri = page.url;
        document_metadata["starlight"] = page.metadata;
        page.title
    } else {
        relative_text.clone()
    };
    Ok(Some(Document {
        source: source.to_string(),
        source_id: if is_code {
            format!("{}:{relative_text}", repository.repository_id)
        } else {
            relative_text.clone()
        },
        title,
        content,
        uri: Some(uri.to_string()),
        updated_at,
        project: project.to_string(),
        acl: Vec::new(),
        metadata: document_metadata,
    }))
}

/// Whether a file listed by the walk was deleted or renamed before it was
/// read. When its folder is gone as well the source itself may be out of
/// reach, and that stays an error.
fn file_was_removed(path: &Path, error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound && path.parent().is_some_and(Path::is_dir)
}

fn is_excluded(path: &Path, root: &Path, excludes: &[String]) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    excludes
        .iter()
        .map(Path::new)
        .any(|excluded| !excluded.as_os_str().is_empty() && relative.starts_with(excluded))
}

fn is_sensitive_path(path: &Path) -> bool {
    path.components()
        .filter_map(|component| component.as_os_str().to_str())
        .map(str::to_ascii_lowercase)
        .any(|component| {
            matches!(component.as_str(), ".aws" | ".ssh" | ".gnupg")
                || is_sensitive_name(&component)
        })
}

fn is_sensitive_name(name: &str) -> bool {
    name.starts_with(".env")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.contains("credentials")
        || name.contains("secret")
        || matches!(name, ".npmrc" | ".netrc")
}

/// Check a stored filesystem document identity without reading source files.
/// Code documents prefix the relative path with their repository identity;
/// ordinary filesystem documents store the relative path directly.
pub fn source_id_has_sensitive_path(source_id: &str, metadata: &serde_json::Value) -> bool {
    let code_repository_id = metadata
        .get("code")
        .and_then(|code| code.get("repository_id"))
        .and_then(serde_json::Value::as_str);
    let relative_path = code_repository_id
        .and_then(|repository_id| {
            let prefix = format!("{repository_id}:");
            source_id.strip_prefix(&prefix)
        })
        .unwrap_or(source_id);

    relative_path
        .split(['/', '\\'])
        .map(str::to_ascii_lowercase)
        .any(|component| {
            matches!(component.as_str(), ".aws" | ".ssh" | ".gnupg")
                || is_sensitive_name(&component)
        })
}

pub fn metadata_has_sensitive_filesystem_root(metadata: &serde_json::Value) -> bool {
    metadata
        .get("root")
        .and_then(serde_json::Value::as_str)
        .map(str::to_ascii_lowercase)
        .is_some_and(|root| {
            matches!(root.as_str(), ".aws" | ".ssh" | ".gnupg") || is_sensitive_name(&root)
        })
}

fn is_text(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| TEXT_EXTENSIONS.contains(&extension.to_lowercase().as_str()))
}

fn file_size_limit(path: &Path) -> Option<u64> {
    if office_documents::Format::for_path(path).is_some() {
        Some(office_documents::MAX_FILE_BYTES)
    } else {
        is_text(path).then_some(2_000_000)
    }
}

fn is_generated(path: &Path, root: &Path) -> bool {
    const SKIP: &[&str] = &[
        ".git",
        ".worktrees",
        ".venv",
        "Library",
        "build",
        "coverage",
        "dist",
        ".next",
        "node_modules",
        "target",
        "vendor",
    ];
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .filter_map(|component| component.as_os_str().to_str())
        .any(|component| SKIP.contains(&component))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filesystem_source_applies_relative_excludes_and_generated_defaults() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("keep.rs"), "fn keep() {}").expect("keep file");
        std::fs::create_dir_all(directory.path().join("second-brain")).expect("excluded directory");
        std::fs::write(
            directory.path().join("second-brain/private.md"),
            "separate source",
        )
        .expect("excluded file");
        std::fs::create_dir_all(directory.path().join("node_modules"))
            .expect("generated directory");
        std::fs::write(
            directory.path().join("node_modules/generated.js"),
            "generated",
        )
        .expect("generated file");
        std::fs::create_dir_all(directory.path().join(".worktrees/feature"))
            .expect("worktree directory");
        std::fs::write(
            directory.path().join(".worktrees/feature/duplicate.rs"),
            "fn duplicate() {}",
        )
        .expect("worktree file");
        for directory_name in ["vendor", ".next"] {
            std::fs::create_dir_all(directory.path().join(directory_name))
                .expect("excluded generated directory");
            std::fs::write(
                directory.path().join(directory_name).join("duplicate.rs"),
                "fn duplicate() {}",
            )
            .expect("excluded generated file");
        }

        let documents = filesystem_documents_with_excludes(
            directory.path(),
            "code",
            "work",
            &["second-brain".into()],
        )
        .expect("documents");

        assert_eq!(documents.len(), 1);
        assert!(documents[0].source_id.ends_with(":keep.rs"));
        assert!(documents[0].metadata["code"]["repository_id"].is_string());
        let repeated = filesystem_documents_with_excludes(
            directory.path(),
            "code",
            "work",
            &["second-brain".into()],
        )
        .expect("repeated documents");
        assert_eq!(documents[0].source_id, repeated[0].source_id);

        let other = tempfile::tempdir().expect("other source root");
        std::fs::write(other.path().join("keep.rs"), "fn keep() {}").expect("other file");
        let other_documents =
            filesystem_documents(other.path(), "code", "work").expect("other repository documents");
        assert_ne!(documents[0].source_id, other_documents[0].source_id);
    }

    #[test]
    fn filesystem_source_skips_sensitive_paths_by_default_and_allows_source_override() {
        let directory = tempfile::tempdir().expect("temporary directory");
        for (name, content) in [
            ("keep.md", "ordinary notes"),
            (".env", "NAME=value"),
            (".env.local", "NAME=value"),
            ("credentials.json", "{\"safe\":false}"),
            ("deploy-secret.md", "deployment notes"),
            ("tls.pem", "private-key fixture"),
            ("signing.key", "private-key fixture"),
            ("archive.p12", "certificate fixture"),
            ("id_rsa", "private-key fixture"),
            ("id_ed25519.pub", "public-key fixture"),
            (".npmrc", "registry fixture"),
            (".netrc", "machine fixture"),
        ] {
            std::fs::write(directory.path().join(name), content).expect("fixture file");
        }
        for (directory_name, filename) in [
            (".aws", "config.md"),
            (".ssh", "config.md"),
            (".gnupg", "notes.md"),
        ] {
            std::fs::create_dir_all(directory.path().join(directory_name))
                .expect("credential directory");
            std::fs::write(
                directory.path().join(directory_name).join(filename),
                "must not be read",
            )
            .expect("credential file");
        }

        let plan = filesystem_plan_with_options(
            directory.path(),
            &[],
            true,
            100,
            1_000_000,
            Duration::from_secs(5),
            false,
        )
        .expect("default secure plan");
        assert_eq!(plan.documents, 1);
        assert_eq!(plan.secret_paths_skipped, 14);

        let documents =
            filesystem_documents_with_options(directory.path(), "code", "work", &[], true)
                .expect("default secure documents");
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].title, "keep.md");

        let overridden =
            filesystem_documents_with_options(directory.path(), "code", "work", &[], false)
                .expect("source override documents");
        assert!(
            overridden
                .iter()
                .any(|document| document.title == "credentials.json")
        );
        assert!(
            overridden
                .iter()
                .any(|document| document.title == "deploy-secret.md")
        );
    }

    #[test]
    fn filesystem_source_excludes_a_sensitive_single_file_root() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().join("credentials.md");
        std::fs::write(&root, "synthetic fixture value").expect("credential file");

        let plan = filesystem_plan_with_options(
            &root,
            &[],
            true,
            10,
            10_000,
            Duration::from_secs(5),
            false,
        )
        .expect("single-file plan");
        let documents = filesystem_documents_with_options(&root, "notes", "work", &[], true)
            .expect("single-file documents");

        assert_eq!(plan.documents, 0);
        assert_eq!(plan.secret_paths_skipped, 1);
        assert!(documents.is_empty());
    }

    #[test]
    fn filesystem_plan_stops_before_an_unsafe_scan() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("one.rs"), "fn one() {}").expect("first file");
        std::fs::write(directory.path().join("two.rs"), "fn two() {}").expect("second file");

        let error = filesystem_plan(
            directory.path(),
            &[],
            1,
            1_000,
            Duration::from_secs(5),
            false,
        )
        .expect_err("document budget");
        assert!(error.to_string().contains("1 document budget"));
    }

    #[test]
    fn sampled_filesystem_plan_truncates_instead_of_failing() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("one.rs"), "fn one() {}").expect("first file");
        std::fs::write(directory.path().join("two.rs"), "fn two() {}").expect("second file");

        let plan = filesystem_plan(
            directory.path(),
            &[],
            1,
            1_000,
            Duration::from_secs(5),
            true,
        )
        .expect("sampled plan");
        assert_eq!(plan.documents, 1);
        assert!(!plan.complete, "a walk truncated by its budget is partial");

        let plan = filesystem_plan(
            directory.path(),
            &[],
            2,
            1_000,
            Duration::from_secs(5),
            true,
        )
        .expect("complete sampled plan");
        assert_eq!(plan.documents, 2);
        assert!(
            plan.complete,
            "a sample covering the whole corpus is complete"
        );
    }

    #[test]
    fn sampled_filesystem_plan_never_reports_scope_beyond_its_budgets() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("one.rs"), "aa").expect("first file");
        std::fs::write(directory.path().join("two.rs"), "bb").expect("second file");

        let plan = filesystem_plan(directory.path(), &[], 10, 3, Duration::from_secs(5), true)
            .expect("sampled plan");
        assert_eq!(plan.documents, 1);
        assert!(plan.bytes <= 3, "byte scope must stay within the budget");
        assert!(!plan.complete);
    }

    #[test]
    fn filesystem_source_skips_non_utf8_and_blank_content() {
        let directory = tempfile::tempdir().expect("temporary directory");
        std::fs::write(directory.path().join("binary.txt"), [0xff, 0xfe]).unwrap();
        std::fs::write(directory.path().join("blank.txt"), "  \n").unwrap();
        std::fs::write(directory.path().join("text.txt"), "valid text").unwrap();

        let documents = filesystem_documents(directory.path(), "local", "demo").unwrap();
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].content, "valid text");
    }

    #[test]
    fn filesystem_source_allows_a_root_named_after_a_generated_directory() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().join("target").join("project");
        std::fs::create_dir_all(&root).expect("source root");
        std::fs::write(root.join("keep.rs"), "fn keep() {}").expect("source file");

        let documents = filesystem_documents(&root, "code", "work").expect("documents");

        assert_eq!(documents.len(), 1);
        assert!(documents[0].source_id.ends_with(":keep.rs"));
    }

    #[test]
    fn filesystem_source_uses_filename_for_a_single_file_root() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let file = directory.path().join("single.rs");
        std::fs::write(&file, "fn single() {}").expect("source file");

        let documents = filesystem_documents(&file, "code", "work").expect("documents");
        assert_eq!(documents.len(), 1);
        assert!(documents[0].source_id.ends_with(":single.rs"));
        assert_eq!(documents[0].title, "single.rs");

        let plan = filesystem_plan(&file, &[], 1, 1_000, Duration::from_secs(5), false)
            .expect("single-file plan");
        assert_eq!(plan.documents, 1);
        assert!(plan.complete);
    }

    #[test]
    fn filesystem_directory_roots_keep_relative_identifiers_for_nested_files() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().join("src");
        std::fs::create_dir_all(root.join("nested")).expect("nested directory");
        std::fs::write(root.join("nested/mod.rs"), "mod source").expect("source file");

        let documents = filesystem_documents(&root, "code", "work").expect("documents");

        assert_eq!(documents.len(), 1);
        let relative = Path::new("nested").join("mod.rs");
        let relative = relative.to_string_lossy();
        assert!(documents[0].source_id.ends_with(&format!(":{relative}")));
        assert_eq!(documents[0].title, relative);
    }

    #[test]
    fn non_code_files_keep_relative_ids_and_use_private_path_free_uris() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let root = directory.path().join("project with #hash");
        std::fs::create_dir_all(&root).expect("source root");
        let file = root.join("notes # draft.md");
        std::fs::write(&file, "encoded source link").expect("source file");

        let documents = filesystem_documents(&root, "code", "work").expect("documents");
        assert_eq!(documents[0].source_id, "notes # draft.md");
        assert!(documents[0].metadata.get("code").is_none());
        let uri = documents[0].uri.as_deref().expect("filesystem URI");
        assert!(uri.starts_with("cortana://filesystem/"));
        assert!(uri.ends_with("/notes%20%23%20draft.md"));
        assert!(!uri.contains(directory.path().to_string_lossy().as_ref()));
    }

    #[test]
    fn a_file_removed_during_the_walk_does_not_fail_the_source() {
        let root = tempfile::tempdir().expect("temporary directory");
        let folder = root.path().join("notes");
        std::fs::create_dir(&folder).expect("folder");
        for name in ["a.md", "b.md", "c.md"] {
            std::fs::write(folder.join(name), "ordinary note").expect("note");
        }
        let walk = || {
            filesystem_document_iter_with_options(root.path(), "notes", "work", &[], true)
                .expect("documents")
        };
        let mut documents = walk();
        let first = documents.next().expect("first note").expect("readable");
        for name in ["a.md", "b.md", "c.md"] {
            if !first.source_id.ends_with(name) {
                std::fs::remove_file(folder.join(name)).expect("remove");
            }
        }
        assert_eq!(
            documents.collect::<Result<Vec<_>>>().expect("walk").len(),
            0
        );

        std::fs::write(folder.join("d.md"), "ordinary note").expect("note");
        let mut documents = walk();
        documents.next().expect("first note").expect("readable");
        std::fs::remove_dir_all(&folder).expect("remove folder");
        assert!(
            documents.any(|document| document.is_err()),
            "a source that became unreachable must not look empty"
        );
    }
}
