//! Deterministic, ACL-scoped Obsidian-compatible Markdown vault exports.
//!
//! Vaults are derived read-only projections. Canonical documents remain in the
//! Cortana store; the private manifest is sufficient to rebuild or remove the
//! projection without treating Markdown edits as ingestion authority.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::store::{DocumentCursor, DocumentDetail, Store};
use crate::util::{hex_lower, sha256_hex};

const MANIFEST_NAME: &str = ".cortana-vault.json";
const MANIFEST_VERSION: u32 = 1;
const MAX_EXPORT_DOCUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAX_OBSIDIAN_STATE_FILES: usize = 1_000;
const MAX_OBSIDIAN_STATE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REPORT_FILES: usize = 100;

pub type VaultProgressCallback = Arc<dyn Fn(VaultExportProgress) + Send + Sync>;

#[derive(Clone)]
pub struct VaultExportOptions {
    pub output: PathBuf,
    pub workspaces: BTreeSet<String>,
    pub principal_acl: Vec<String>,
    pub dry_run: bool,
    pub cancel: Arc<AtomicBool>,
    pub progress: Option<VaultProgressCallback>,
}

#[derive(Clone, Debug, Serialize)]
pub struct VaultExportProgress {
    pub phase: &'static str,
    pub documents_completed: usize,
    pub files_written: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct VaultExportReport {
    pub output: PathBuf,
    pub workspaces: Vec<String>,
    pub documents: usize,
    pub content_rewrites: usize,
    pub unchanged_documents: usize,
    pub deleted_documents: usize,
    pub dry_run: bool,
    pub files: Vec<PathBuf>,
    pub files_truncated: bool,
    pub previous_vault: Option<PathBuf>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VaultManifest {
    format_version: u32,
    derived_read_only: bool,
    workspaces: Vec<String>,
    documents: BTreeMap<String, VaultManifestEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct VaultManifestEntry {
    path: String,
    content_sha256: String,
    canonical_revision: String,
}

struct RenderedDocument {
    id: String,
    relative_path: PathBuf,
    markdown: Vec<u8>,
    content_sha256: String,
    canonical_revision: String,
}

pub fn export_vault(store: &Store, options: &VaultExportOptions) -> Result<VaultExportReport> {
    if options.workspaces.is_empty() {
        bail!("vault export requires at least one explicitly selected workspace");
    }
    if options.cancel.load(Ordering::SeqCst) {
        bail!("vault export cancelled before it started");
    }
    emit_progress(options, "scanning", 0, 0);
    let output = absolute_output_path(&options.output)?;
    let parent = output
        .parent()
        .context("vault export destination must have a parent directory")?;
    reject_symlink(&output)?;
    let old_manifest = read_existing_manifest(&output)?;
    if let Some(manifest) = &old_manifest {
        validate_managed_files(&output, manifest, &options.cancel, true)?;
    }
    let added_files = match &old_manifest {
        Some(manifest) => added_files(&output, manifest, &options.cancel)?,
        None => BTreeMap::new(),
    };
    let rendered = render_documents(store, options, &added_files)?;
    let new_ids = rendered
        .iter()
        .map(|document| document.id.as_str())
        .collect::<BTreeSet<_>>();
    let old_entries = old_manifest.as_ref().map(|manifest| &manifest.documents);
    let mut unchanged_documents = 0;
    for document in &rendered {
        let unchanged = old_entries
            .and_then(|entries| entries.get(&document.id))
            .is_some_and(|entry| {
                entry.content_sha256 == document.content_sha256
                    && entry.path == path_string(&document.relative_path)
            });
        if unchanged && regular_file(&output.join(&document.relative_path))? {
            unchanged_documents += 1;
        }
    }
    let content_rewrites = rendered.len().saturating_sub(unchanged_documents);
    let deleted_documents = old_entries
        .map(|entries| {
            entries
                .keys()
                .filter(|id| !new_ids.contains(id.as_str()))
                .count()
        })
        .unwrap_or_default();
    let backup = backup_path(&output)?;
    let report = VaultExportReport {
        output: output.clone(),
        workspaces: options.workspaces.iter().cloned().collect(),
        documents: rendered.len(),
        content_rewrites,
        unchanged_documents,
        deleted_documents,
        dry_run: options.dry_run,
        files: rendered
            .iter()
            .take(MAX_REPORT_FILES)
            .map(|document| output.join(&document.relative_path))
            .collect(),
        files_truncated: rendered.len() > MAX_REPORT_FILES,
        previous_vault: backup.is_dir().then_some(backup.clone()),
    };
    if content_rewrites == 0 && deleted_documents == 0 && old_manifest.is_some() {
        return Ok(report);
    }
    if options.dry_run {
        return Ok(report);
    }
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create vault parent {}", parent.display()))?;

    let stage = staging_path(&output)?;
    fs::create_dir(&stage).with_context(|| {
        format!(
            "failed to create vault staging directory {}",
            stage.display()
        )
    })?;
    let stage_result = (|| -> Result<()> {
        preserve_obsidian_state(&output, &stage)?;
        for (index, document) in rendered.iter().enumerate() {
            if options.cancel.load(Ordering::SeqCst) {
                bail!("vault export cancelled before publication");
            }
            let destination = stage.join(&document.relative_path);
            let destination_parent = destination
                .parent()
                .context("vault document must have a parent directory")?;
            fs::create_dir_all(destination_parent)?;
            let unchanged_source = old_entries
                .and_then(|entries| entries.get(&document.id))
                .filter(|entry| {
                    entry.content_sha256 == document.content_sha256
                        && entry.path == path_string(&document.relative_path)
                })
                .map(|_| output.join(&document.relative_path));
            let unchanged_source = match unchanged_source {
                Some(source) if regular_file(&source)? => Some(source),
                _ => None,
            };
            if let Some(source) = unchanged_source {
                fs::copy(&source, &destination).with_context(|| {
                    format!("failed to retain unchanged vault file {}", source.display())
                })?;
            } else {
                write_new_file(&destination, &document.markdown, false)?;
            }
            emit_progress(options, "writing", rendered.len(), index.saturating_add(1));
        }
        // After the documents, so a link among these files cannot redirect one.
        carry_added_files(&output, &stage, &added_files, &options.cancel)?;
        let manifest = VaultManifest {
            format_version: MANIFEST_VERSION,
            derived_read_only: true,
            workspaces: options.workspaces.iter().cloned().collect(),
            documents: rendered
                .iter()
                .map(|document| {
                    (
                        document.id.clone(),
                        VaultManifestEntry {
                            path: path_string(&document.relative_path),
                            content_sha256: document.content_sha256.clone(),
                            canonical_revision: document.canonical_revision.clone(),
                        },
                    )
                })
                .collect(),
        };
        let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
        manifest_bytes.push(b'\n');
        write_new_file(&stage.join(MANIFEST_NAME), &manifest_bytes, true)?;
        if options.cancel.load(Ordering::SeqCst) {
            bail!("vault export cancelled before publication");
        }
        // The live source can change and be restored while a copy is in
        // progress; validate the actual bytes that would be published too.
        validate_managed_files(&stage, &manifest, &options.cancel, false)?;
        if let Some(manifest) = &old_manifest {
            validate_managed_files(&output, manifest, &options.cancel, true)?;
            anyhow::ensure!(
                self::added_files(&output, manifest, &options.cancel)? == added_files,
                "a file you added to the vault changed while it was exported; run the export again"
            );
        }
        publish_stage(&output, &stage, &backup)?;
        emit_progress(options, "complete", rendered.len(), rendered.len());
        Ok(())
    })();
    if stage_result.is_err() && stage.exists() {
        let _ = fs::remove_dir_all(&stage);
    }
    stage_result?;

    Ok(VaultExportReport {
        previous_vault: backup.is_dir().then_some(backup),
        ..report
    })
}

fn render_documents(
    store: &Store,
    options: &VaultExportOptions,
    added_files: &AddedFiles,
) -> Result<Vec<RenderedDocument>> {
    let mut rendered = Vec::new();
    let mut seen = BTreeSet::new();
    for workspace in &options.workspaces {
        // Pages are newest first and read apart from each other, so a document
        // updated meanwhile can move past the scan position without being
        // read. Read the list again until a pass finds nothing new. One page
        // is one snapshot and needs no second pass.
        loop {
            let before = rendered.len();
            let pages = render_workspace(store, options, workspace, &mut seen, &mut rendered)?;
            if pages == 1 || rendered.len() == before {
                break;
            }
        }
    }
    rendered.sort_by(|left, right| {
        left.relative_path
            .cmp(&right.relative_path)
            .then_with(|| left.id.cmp(&right.id))
    });
    disambiguate_paths(&mut rendered, added_files);
    Ok(rendered)
}

/// Render the documents of `workspace` that are not in `seen` yet, and return
/// the number of list pages read.
fn render_workspace(
    store: &Store,
    options: &VaultExportOptions,
    workspace: &str,
    seen: &mut BTreeSet<String>,
    rendered: &mut Vec<RenderedDocument>,
) -> Result<usize> {
    let mut cursor: Option<DocumentCursor> = None;
    let mut pages = 0;
    loop {
        if options.cancel.load(Ordering::SeqCst) {
            bail!("vault export cancelled while reading canonical documents");
        }
        let page = store.list_documents_scoped(
            Some(workspace),
            None,
            None,
            cursor.as_ref(),
            100,
            &options.principal_acl,
        )?;
        pages += 1;
        for summary in &page.documents {
            if seen.contains(&summary.id) {
                continue;
            }
            // Deleted since the page was read: it no longer belongs in the vault.
            let Some(detail) = store.document_scoped(
                &summary.id,
                &options.principal_acl,
                MAX_EXPORT_DOCUMENT_BYTES,
            )?
            else {
                continue;
            };
            if detail.truncated {
                bail!(
                    "document {} exceeds the {} byte vault export limit",
                    summary.id,
                    MAX_EXPORT_DOCUMENT_BYTES
                );
            }
            seen.insert(summary.id.clone());
            rendered.push(render_document(&detail));
            emit_progress(options, "scanning", rendered.len(), 0);
        }
        if !page.has_more {
            return Ok(pages);
        }
        cursor = page.documents.last().map(|document| DocumentCursor {
            updated_at: document.updated_at.clone(),
            id: document.id.clone(),
        });
    }
}

/// Give every document a path that is unique even on case-insensitive file
/// systems. The first document (in sorted order) keeps its natural name;
/// later collisions get a stable suffix derived from the document id, so one
/// colliding pair never fails the whole export. Files the owner added keep
/// their names too.
fn disambiguate_paths(rendered: &mut [RenderedDocument], added_files: &AddedFiles) {
    let mut taken = added_files
        .keys()
        .map(|path| path_string(path).to_lowercase())
        .collect::<std::collections::HashSet<_>>();
    for document in rendered.iter_mut() {
        if taken.insert(path_string(&document.relative_path).to_lowercase()) {
            continue;
        }
        let stem = document
            .relative_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let digest = sha256_hex(document.id.as_bytes());
        let mut attempt = 0usize;
        loop {
            let suffix = if attempt == 0 {
                digest[..12].to_string()
            } else {
                format!("{}-{attempt}", &digest[..12])
            };
            let candidate = document
                .relative_path
                .with_file_name(format!("{stem}-{suffix}.md"));
            if taken.insert(path_string(&candidate).to_lowercase()) {
                document.relative_path = candidate;
                break;
            }
            attempt += 1;
        }
    }
    rendered.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
}

fn render_document(detail: &DocumentDetail) -> RenderedDocument {
    let summary = &detail.summary;
    let content = &detail.content;
    let workspace = path_component(&summary.project);
    let source = path_component(&summary.source);
    let folder = detail
        .metadata
        .get("folder")
        .and_then(serde_json::Value::as_str)
        .filter(|value| safe_folder(value))
        .map(path_component);
    let mut relative_path = PathBuf::from(workspace).join(source);
    if let Some(folder) = folder {
        relative_path = relative_path.join(folder);
    }
    let relative_path = relative_path.join(format!("{}.md", path_component(&summary.source_id)));
    let mut markdown = Vec::with_capacity(256);
    markdown.extend_from_slice(b"---\n");
    push_yaml_line(&mut markdown, "cortana_document_id: ", &summary.id);
    markdown.extend_from_slice(b"cortana_derived_read_only: true\n");
    push_yaml_line(&mut markdown, "title: ", &summary.title);
    push_yaml_line(&mut markdown, "workspace: ", &summary.project);
    push_yaml_line(&mut markdown, "source: ", &summary.source);
    push_yaml_line(&mut markdown, "source_id: ", &summary.source_id);
    push_yaml_line(&mut markdown, "updated_at: ", &summary.updated_at);
    push_yaml_line(
        &mut markdown,
        "canonical_revision: ",
        &summary.content_revision,
    );
    if let Some(uri) = &summary.uri {
        push_yaml_line(&mut markdown, "source_uri: ", uri);
    }
    let attachments = supported_attachment_uris(&detail.metadata);
    if !attachments.is_empty() {
        markdown.extend_from_slice(b"attachments:\n");
        for uri in attachments {
            push_yaml_line(&mut markdown, "  - ", uri);
        }
    }
    if summary.acl.is_empty() {
        markdown.extend_from_slice(b"acl: []\n");
    } else {
        markdown.extend_from_slice(b"acl:\n");
        for label in &summary.acl {
            push_yaml_line(&mut markdown, "  - ", label);
        }
    }
    markdown.extend_from_slice(b"---\n\n");
    let needs_newline = !content.ends_with('\n');
    markdown.reserve_exact(content.len() + usize::from(needs_newline));
    markdown.extend_from_slice(content.as_bytes());
    if needs_newline {
        markdown.push(b'\n');
    }
    // The export keeps every rendered document until the full scan completes.
    markdown.shrink_to_fit();
    let content_sha256 = sha256_hex(&markdown);
    RenderedDocument {
        id: summary.id.clone(),
        relative_path,
        markdown,
        content_sha256,
        canonical_revision: summary.content_revision.clone(),
    }
}

fn supported_attachment_uris(metadata: &serde_json::Value) -> BTreeSet<&str> {
    const LIMIT: usize = 64;
    let mut uris = BTreeSet::new();
    for uri in metadata
        .get("attachments")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .filter(|uri| {
            uri.len() <= 4_096
                && !uri.chars().any(char::is_control)
                && matches!(uri.split_once(':'), Some(("https" | "http", _)))
        })
    {
        // Keep the first 64 distinct URIs in lexical order, even for unsorted input.
        if uris.len() == LIMIT && uris.last().is_some_and(|last| uri >= *last) {
            continue;
        }
        uris.insert(uri);
        if uris.len() > LIMIT {
            uris.pop_last();
        }
    }
    uris
}

fn read_existing_manifest(output: &Path) -> Result<Option<VaultManifest>> {
    if !output.exists() {
        return Ok(None);
    }
    if !output.is_dir() {
        bail!(
            "vault export destination is not a directory: {}",
            output.display()
        );
    }
    let manifest_path = output.join(MANIFEST_NAME);
    if !manifest_path.is_file() {
        if directory_is_empty(output)? {
            return Ok(None);
        }
        bail!(
            "refusing to replace an unmanaged directory without {MANIFEST_NAME}: {}",
            output.display()
        );
    }
    reject_symlink(&manifest_path)?;
    let bytes = fs::read(&manifest_path)
        .with_context(|| format!("failed to read vault manifest {}", manifest_path.display()))?;
    let manifest: VaultManifest = serde_json::from_slice(&bytes)?;
    if manifest.format_version != MANIFEST_VERSION || !manifest.derived_read_only {
        bail!("unsupported or non-derived Cortana vault manifest");
    }
    Ok(Some(manifest))
}

// A manifest describes what was generated, not what is currently on disk.
// Refuse to carry forward or rotate away user edits to managed documents.
fn validate_managed_files(
    output: &Path,
    manifest: &VaultManifest,
    cancel: &AtomicBool,
    allow_missing: bool,
) -> Result<()> {
    for entry in manifest.documents.values() {
        let relative = Path::new(&entry.path);
        anyhow::ensure!(
            relative.components().next().is_some()
                && relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "vault manifest contains an invalid document path"
        );
        let mut path = output.to_path_buf();
        let mut missing = false;
        for component in relative.components() {
            path.push(component.as_os_str());
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    bail!(
                        "vault document path cannot contain symbolic links: {}",
                        path.display()
                    );
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    missing = true;
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
        if missing {
            anyhow::ensure!(
                allow_missing,
                "staged vault document is missing: {}",
                path.display()
            );
            continue;
        }
        anyhow::ensure!(
            regular_file(&path)?,
            "vault document is not a regular file: {}",
            path.display()
        );
        let mut file = fs::File::open(&path)
            .with_context(|| format!("read vault document {}", path.display()))?;
        let mut hasher = Sha256::new();
        let mut buffer = [0_u8; 64 * 1024];
        loop {
            anyhow::ensure!(
                !cancel.load(Ordering::SeqCst),
                "vault export cancelled while checking existing files"
            );
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        let digest = hex_lower(&hasher.finalize());
        if digest != entry.content_sha256 {
            if allow_missing {
                bail!(
                    "vault document has local edits; preserve them outside the generated vault before retrying: {}",
                    path.display()
                );
            }
            bail!(
                "staged vault document does not match its manifest: {}",
                path.display()
            );
        }
    }
    Ok(())
}

/// Files in the vault that the export did not write, such as a note the owner
/// created there, with the size and time that show a later change.
type AddedFiles = BTreeMap<PathBuf, (u64, Option<std::time::SystemTime>)>;

/// Find the files the owner added. An export replaces the whole folder, and
/// the one after it deletes the replaced copy, so these must move along.
/// `.obsidian` has its own rules, and system files are not worth keeping.
fn added_files(output: &Path, manifest: &VaultManifest, cancel: &AtomicBool) -> Result<AddedFiles> {
    let managed = manifest
        .documents
        .values()
        .map(|entry| entry.path.as_str())
        .collect::<BTreeSet<_>>();
    let mut added = AddedFiles::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(folder) = pending.pop() {
        anyhow::ensure!(
            !cancel.load(Ordering::SeqCst),
            "vault export cancelled while checking existing files"
        );
        let directory = output.join(&folder);
        for entry in fs::read_dir(&directory)
            .with_context(|| format!("read vault directory {}", directory.display()))?
        {
            let entry = entry?;
            let relative = folder.join(entry.file_name());
            let name = path_string(&relative);
            if matches!(name.as_str(), MANIFEST_NAME | ".obsidian")
                || managed.contains(name.as_str())
                || matches!(
                    entry.file_name().to_str(),
                    Some(".DS_Store" | "Thumbs.db" | "desktop.ini")
                )
            {
                continue;
            }
            // Describes a link itself, not what it points at.
            let metadata = entry.metadata()?;
            if metadata.is_dir() {
                pending.push(relative);
            } else {
                added.insert(relative, (metadata.len(), metadata.modified().ok()));
            }
        }
    }
    Ok(added)
}

/// Copy the owner's own files to the same places in the new vault.
fn carry_added_files(
    output: &Path,
    stage: &Path,
    added_files: &AddedFiles,
    cancel: &AtomicBool,
) -> Result<()> {
    for relative in added_files.keys() {
        anyhow::ensure!(
            !cancel.load(Ordering::SeqCst),
            "vault export cancelled before publication"
        );
        let source = output.join(relative);
        carry_added_file(&source, &stage.join(relative)).with_context(|| {
            format!(
                "vault contains a file Cortana did not create and cannot keep in place; move it \
                 outside the generated vault before retrying: {}",
                source.display()
            )
        })?;
    }
    Ok(())
}

fn carry_added_file(source: &Path, target: &Path) -> Result<()> {
    if let Some(folder) = target.parent() {
        fs::create_dir_all(folder)?;
    }
    anyhow::ensure!(
        fs::symlink_metadata(target).is_err(),
        "its place is taken by an exported document"
    );
    let kind = fs::symlink_metadata(source)?.file_type();
    #[cfg(unix)]
    if kind.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(source)?, target)?;
        return Ok(());
    }
    anyhow::ensure!(kind.is_file(), "it is not a regular file");
    fs::copy(source, target)?;
    Ok(())
}

fn publish_stage(output: &Path, stage: &Path, backup: &Path) -> Result<()> {
    if output.exists() {
        if directory_is_empty(output)? {
            fs::remove_dir(output).with_context(|| {
                format!(
                    "failed to prepare empty vault directory {}",
                    output.display()
                )
            })?;
            fs::rename(stage, output).context("failed to publish staged vault")?;
            return Ok(());
        }
        remove_managed_backup(backup)?;
        fs::rename(output, backup).with_context(|| {
            format!(
                "failed to retain previous complete vault {}",
                output.display()
            )
        })?;
        if let Err(error) = fs::rename(stage, output) {
            let _ = fs::rename(backup, output);
            return Err(error).context("failed to publish staged vault");
        }
    } else {
        fs::rename(stage, output).context("failed to publish staged vault")?;
    }
    Ok(())
}

fn directory_is_empty(path: &Path) -> Result<bool> {
    Ok(path.is_dir() && fs::read_dir(path)?.next().is_none())
}

fn remove_managed_backup(backup: &Path) -> Result<()> {
    if !backup.exists() {
        return Ok(());
    }
    reject_symlink(backup)?;
    if !backup.join(MANIFEST_NAME).is_file() {
        bail!(
            "refusing to replace unmanaged previous-vault path {}",
            backup.display()
        );
    }
    fs::remove_dir_all(backup)
        .with_context(|| format!("failed to rotate previous vault {}", backup.display()))
}

fn preserve_obsidian_state(output: &Path, stage: &Path) -> Result<()> {
    let source = output.join(".obsidian");
    if !source.exists() {
        return Ok(());
    }
    reject_symlink(&source)?;
    if !source.is_dir() {
        bail!("vault .obsidian state is not a directory");
    }
    let destination = stage.join(".obsidian");
    let mut pending = vec![(source, destination)];
    let mut files = 0_usize;
    let mut bytes = 0_u64;
    while let Some((from, to)) = pending.pop() {
        fs::create_dir_all(&to)?;
        for entry in fs::read_dir(&from)? {
            let entry = entry?;
            let metadata = entry.file_type()?;
            if metadata.is_symlink() {
                bail!("vault .obsidian state cannot contain symbolic links");
            }
            let target = to.join(entry.file_name());
            if metadata.is_dir() {
                pending.push((entry.path(), target));
                continue;
            }
            if !metadata.is_file() {
                bail!("vault .obsidian state contains an unsupported file type");
            }
            files += 1;
            bytes = bytes.saturating_add(entry.metadata()?.len());
            if files > MAX_OBSIDIAN_STATE_FILES || bytes > MAX_OBSIDIAN_STATE_BYTES {
                bail!("vault .obsidian state exceeds the preservation budget");
            }
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn write_new_file(path: &Path, contents: &[u8], private: bool) -> Result<()> {
    #[cfg(not(unix))]
    let _ = private;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if private { 0o600 } else { 0o644 });
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("failed to create vault file {}", path.display()))?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

fn absolute_output_path(path: &Path) -> Result<PathBuf> {
    if path.as_os_str().is_empty() || path.file_name().is_none() {
        bail!("vault export destination must be a named directory");
    }
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn staging_path(output: &Path) -> Result<PathBuf> {
    let name = output
        .file_name()
        .context("vault export destination must have a directory name")?
        .to_string_lossy();
    Ok(output.with_file_name(format!(".{name}.cortana-staging-{}", Uuid::new_v4())))
}

fn backup_path(output: &Path) -> Result<PathBuf> {
    let name = output
        .file_name()
        .context("vault export destination must have a directory name")?
        .to_string_lossy();
    Ok(output.with_file_name(format!(".{name}.cortana-previous")))
}

fn reject_symlink(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!(
                "vault export path cannot be a symbolic link: {}",
                path.display()
            )
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn regular_file(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.is_file() && !metadata.file_type().is_symlink()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn path_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            encoded.push(char::from(*byte));
        } else {
            encoded.push_str(&format!("_{byte:02X}"));
        }
    }
    if encoded.is_empty() {
        encoded.push_str("unnamed");
    }
    if encoded.bytes().all(|byte| byte == b'.') {
        // "." and ".." would escape or alias the directory structure.
        encoded = encoded.replace('.', "_2E");
    }
    if encoded.len() > 96 {
        let digest = sha256_hex(value.as_bytes());
        encoded.truncate(80);
        encoded.push('-');
        encoded.push_str(&digest[..15]);
    }
    encoded
}

fn push_yaml_line(markdown: &mut Vec<u8>, prefix: &str, value: &str) {
    markdown.extend_from_slice(prefix.as_bytes());
    serde_json::to_writer(&mut *markdown, value).expect("serializing a string cannot fail");
    markdown.push(b'\n');
}

fn path_string(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn safe_folder(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && !value.chars().any(char::is_control)
        && !Path::new(value).is_absolute()
        && !Path::new(value).components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::RootDir
            )
        })
}

fn emit_progress(
    options: &VaultExportOptions,
    phase: &'static str,
    documents_completed: usize,
    files_written: usize,
) {
    if let Some(progress) = &options.progress {
        progress(VaultExportProgress {
            phase,
            documents_completed,
            files_written,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_limit_keeps_the_lexical_prefix_after_filtering_and_deduplication() {
        let mut attachments = (0..100)
            .rev()
            .map(|i| format!("https://example.test/{i:03}"))
            .flat_map(|uri| [uri.clone(), uri])
            .collect::<Vec<_>>();
        let boundary = format!("http:{}", "a".repeat(4091));
        attachments.extend([
            "http:line\nbreak".into(),
            "file:local".into(),
            "HTTPS:uppercase".into(),
            format!("http:{}", "a".repeat(4092)),
            boundary.clone(),
        ]);
        let metadata = serde_json::json!({"attachments": attachments});
        let uris = supported_attachment_uris(&metadata);
        let expected = std::iter::once(boundary)
            .chain((0..63).map(|i| format!("https://example.test/{i:03}")))
            .collect::<Vec<_>>();
        assert_eq!(uris.into_iter().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn markdown_preserves_escaped_metadata_and_body_terminators() {
        let mut detail = DocumentDetail {
            summary: crate::store::DocumentSummary {
                id: "id".into(),
                source: "notes".into(),
                source_id: "one".into(),
                title: "Résumé \"one\"\n---\n\\path".into(),
                uri: None,
                updated_at: "time".into(),
                project: "work".into(),
                chunk_count: 0,
                content_chars: 0,
                acl: vec!["z".into(), "a\t界".into()],
                content_revision: "rev".into(),
            },
            content: String::new(),
            metadata: serde_json::json!({"attachments": [false, null, "http:bad\r"]}),
            acl: Vec::new(),
            backlinks: Vec::new(),
            surrounding: Vec::new(),
            truncated: false,
        };
        let header = concat!(
            "---\ncortana_document_id: \"id\"\ncortana_derived_read_only: true\n",
            "title: \"Résumé \\\"one\\\"\\n---\\n\\\\path\"\n",
            "workspace: \"work\"\nsource: \"notes\"\nsource_id: \"one\"\n",
            "updated_at: \"time\"\ncanonical_revision: \"rev\"\n",
            "acl:\n  - \"z\"\n  - \"a\\t界\"\n---\n\n",
        );
        for (body, expected) in [("", "\n"), ("界", "界\n"), ("one\r\n\n", "one\r\n\n")] {
            detail.content = body.into();
            let rendered = render_document(&detail);
            let bytes = format!("{header}{expected}").into_bytes();
            assert_eq!(rendered.markdown, bytes);
            assert_eq!(rendered.content_sha256, sha256_hex(&bytes));
        }
    }

    #[test]
    fn dot_components_cannot_escape_the_vault() {
        assert_eq!(path_component("."), "_2E");
        assert_eq!(path_component(".."), "_2E_2E");
        assert_eq!(path_component("a.b"), "a.b");
        assert_eq!(path_component(""), "unnamed");
    }

    #[test]
    fn case_insensitive_collisions_are_disambiguated() {
        let document = |id: &str, path: &str| RenderedDocument {
            id: id.into(),
            relative_path: PathBuf::from(path),
            markdown: Vec::new(),
            content_sha256: String::new(),
            canonical_revision: String::new(),
        };
        let mut rendered = vec![
            document("doc-a", "work/notes/Readme.md"),
            document("doc-b", "work/notes/README.md"),
            document("doc-c", "Work/notes/readme.md"),
            document("doc-d", "work/notes/other.md"),
        ];
        rendered.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        disambiguate_paths(&mut rendered, &AddedFiles::new());
        let lowered = rendered
            .iter()
            .map(|document| path_string(&document.relative_path).to_lowercase())
            .collect::<BTreeSet<_>>();
        assert_eq!(lowered.len(), rendered.len(), "paths: {lowered:?}");
        let other = rendered
            .iter()
            .find(|document| document.id == "doc-d")
            .expect("doc-d");
        assert_eq!(other.relative_path, PathBuf::from("work/notes/other.md"));
        // Exactly one of the colliding documents keeps its natural name.
        let natural = rendered
            .iter()
            .filter(|document| {
                document
                    .relative_path
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("readme.md"))
            })
            .count();
        assert_eq!(natural, 1);
    }
}
