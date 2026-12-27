//! Deterministic, source-aware chunk generation.
//!
//! Documents are canonical records. Chunks are derived records and may be
//! regenerated whenever this contract changes. The chunker deliberately uses
//! only document content and non-secret metadata, so equal inputs always
//! produce equal output without contacting a provider.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::model::Document;

pub const CHUNKING_CONTRACT_VERSION: &str = "cortana.chunking.v2";
pub const DEFAULT_TARGET_BYTES: usize = 1_600;
pub const DEFAULT_OVERLAP_BYTES: usize = 200;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChunkStrategy {
    Generic,
    MarkdownSection,
    HtmlSection,
    MessageThread,
    CalendarEvent,
    StructuredRecord,
    CodeSymbol,
}

impl ChunkStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::MarkdownSection => "markdown_section",
            Self::HtmlSection => "html_section",
            Self::MessageThread => "message_thread",
            Self::CalendarEvent => "calendar_event",
            Self::StructuredRecord => "structured_record",
            Self::CodeSymbol => "code_symbol",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChunkingPolicy {
    /// A single UTF-8 character wider than the target stays whole.
    pub target_bytes: usize,
    pub overlap_bytes: usize,
}

impl Default for ChunkingPolicy {
    fn default() -> Self {
        Self {
            target_bytes: DEFAULT_TARGET_BYTES,
            overlap_bytes: DEFAULT_OVERLAP_BYTES,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ChunkSpec {
    /// Stable within a document and policy. Storage prefixes it with the
    /// stable document ID to produce the externally visible chunk ID.
    pub key: String,
    pub content: String,
    pub ordinal: usize,
    pub strategy: ChunkStrategy,
    pub parent_key: String,
    pub previous_key: Option<String>,
    pub next_key: Option<String>,
    pub start_byte: usize,
    pub end_byte: usize,
    pub policy_version: &'static str,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct ChunkingStats {
    pub strategy: String,
    pub chunks: usize,
    pub source_bytes: usize,
    pub chunk_bytes: usize,
    pub overlap_bytes: usize,
}

/// Generate chunks using source metadata when it is explicit and safe to do
/// so. Unknown sources always use the legacy-compatible generic chunker.
pub fn chunk_document(document: &Document) -> Vec<ChunkSpec> {
    chunk_document_with_policy(document, ChunkingPolicy::default())
}

pub fn chunk_document_with_policy(document: &Document, policy: ChunkingPolicy) -> Vec<ChunkSpec> {
    let strategy = strategy_for(document);
    let mut chunks = match strategy {
        ChunkStrategy::MarkdownSection => {
            section_chunks(&document.content, strategy, policy, is_markdown_heading)
        }
        ChunkStrategy::HtmlSection => {
            section_chunks(&document.content, strategy, policy, is_html_heading)
        }
        ChunkStrategy::MessageThread => message_chunks(&document.content, policy),
        ChunkStrategy::CalendarEvent | ChunkStrategy::StructuredRecord => {
            structured_chunks(&document.content, strategy, policy)
        }
        ChunkStrategy::CodeSymbol => code_chunks(document, policy),
        ChunkStrategy::Generic => generic_chunks(&document.content, policy),
    };
    // Section strategies produce relative keys before placing each chunk at
    // its document offset. Identical sections can therefore share a key.
    // Keep the first key and disambiguate repeats before creating links.
    let mut keys = HashSet::with_capacity(chunks.len());
    for chunk in &mut chunks {
        if !keys.insert(chunk.key.clone()) {
            chunk.key = stable_hash(&format!("{}:at:{}", chunk.key, chunk.start_byte));
        }
    }
    link_chunks(&mut chunks);
    chunks
}

pub fn stats(document: &Document) -> ChunkingStats {
    let chunks = chunk_document(document);
    let chunk_bytes: usize = chunks.iter().map(|chunk| chunk.content.len()).sum();
    let overlap_bytes = chunk_bytes.saturating_sub(document.content.len());
    ChunkingStats {
        strategy: chunks.first().map_or_else(
            || strategy_for(document).as_str().to_string(),
            |chunk| chunk.strategy.as_str().to_string(),
        ),
        chunks: chunks.len(),
        source_bytes: document.content.len(),
        chunk_bytes,
        overlap_bytes,
    }
}

fn strategy_for(document: &Document) -> ChunkStrategy {
    let metadata = document.metadata.as_object();
    let value = |key: &str| {
        metadata
            .and_then(|map| map.get(key))
            .and_then(serde_json::Value::as_str)
    };
    let kind = value("mime_type")
        .or_else(|| value("mimeType"))
        .or_else(|| value("content_type"))
        .or_else(|| value("format"))
        .or_else(|| value("extension"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if document.metadata.get("code").is_some()
        && crate::code_intelligence::detect_language(&document.source_id)
            != crate::code_intelligence::Language::Unknown
    {
        return ChunkStrategy::CodeSymbol;
    }
    if kind.contains("markdown")
        || kind.contains("google-apps.document")
        || kind.contains("wordprocessingml")
        || kind.contains("opendocument.text")
        || matches!(kind.as_str(), "md" | ".md")
    {
        return ChunkStrategy::MarkdownSection;
    }
    if kind.contains("html") || matches!(kind.as_str(), "htm" | ".htm" | "html" | ".html") {
        return ChunkStrategy::HtmlSection;
    }
    if metadata.is_some_and(|map| {
        map.contains_key("thread_id")
            || map.contains_key("message_id")
            || map.contains_key("channel_id")
            || map.contains_key("participants")
    }) || matches!(document.source.as_str(), "gmail" | "slack" | "discord")
    {
        return ChunkStrategy::MessageThread;
    }
    if metadata.is_some_and(|map| {
        map.contains_key("event_id")
            || map.contains_key("start")
            || map.contains_key("start_time")
            || map.contains_key("recurrence")
    }) || document.source.contains("calendar")
    {
        return ChunkStrategy::CalendarEvent;
    }
    if metadata.is_some_and(|map| map.contains_key("fields") || map.contains_key("record_type")) {
        return ChunkStrategy::StructuredRecord;
    }
    ChunkStrategy::Generic
}

fn code_chunks(document: &Document, policy: ChunkingPolicy) -> Vec<ChunkSpec> {
    use std::sync::atomic::AtomicBool;

    let parsed = crate::code_intelligence::parse_document(
        document,
        &crate::code_intelligence::ParseLimits::default(),
        &AtomicBool::new(false),
    );
    if parsed.status != crate::code_intelligence::ParseStatus::Complete || parsed.symbols.is_empty()
    {
        return generic_chunks(&document.content, policy);
    }
    let mut starts = parsed
        .symbols
        .iter()
        .map(|symbol| symbol.span.start_byte)
        .collect::<Vec<_>>();
    starts.sort_unstable();
    starts.dedup();
    if starts.first().copied().unwrap_or_default() > 0 {
        starts.insert(0, 0);
    }
    let ranges = starts.iter().enumerate().map(|(index, &start)| {
        let end = starts
            .get(index + 1)
            .copied()
            .unwrap_or(document.content.len());
        (start, end)
    });
    partition_chunks(
        &document.content,
        policy,
        ChunkStrategy::CodeSymbol,
        ranges,
        |start, end| stable_hash(&format!("code:{}:{start}:{end}", document.source_id)),
    )
}

fn generic_chunks(content: &str, policy: ChunkingPolicy) -> Vec<ChunkSpec> {
    bounded_ranges(content, policy, ChunkStrategy::Generic)
}

fn section_chunks(
    content: &str,
    strategy: ChunkStrategy,
    policy: ChunkingPolicy,
    heading: fn(&str) -> bool,
) -> Vec<ChunkSpec> {
    let mut sections = Vec::<(usize, usize)>::new();
    let mut start = 0;
    for (offset, line) in content
        .split_inclusive('\n')
        .map(|line| (line.as_ptr() as usize, line))
    {
        let offset = offset.saturating_sub(content.as_ptr() as usize);
        if heading(line) && offset > start {
            sections.push((start, offset));
            start = offset;
        }
    }
    if start < content.len() {
        sections.push((start, content.len()));
    }
    if sections.is_empty() {
        return bounded_ranges(content, policy, strategy);
    }
    partition_chunks(content, policy, strategy, sections, |start, end| {
        stable_hash(&format!(
            "{CHUNKING_CONTRACT_VERSION}:{}:{start}:{end}",
            strategy.as_str()
        ))
    })
}

fn message_chunks(content: &str, policy: ChunkingPolicy) -> Vec<ChunkSpec> {
    // Keep message boundaries when a connector provides an exported
    // transcript. A single-message document naturally falls through to the
    // bounded paragraph splitter.
    let mut records = Vec::new();
    let mut start = 0;
    for (offset, line) in content
        .split_inclusive('\n')
        .map(|line| (line.as_ptr() as usize, line))
    {
        let offset = offset.saturating_sub(content.as_ptr() as usize);
        let marker = line.trim_start();
        if (marker.starts_with("From:") || marker.starts_with('>') || marker.starts_with("["))
            && offset > start
        {
            records.push((start, offset));
            start = offset;
        }
    }
    if start < content.len() {
        records.push((start, content.len()));
    }
    if records.len() <= 1 {
        return bounded_ranges(content, policy, ChunkStrategy::MessageThread);
    }
    partition_chunks(
        content,
        policy,
        ChunkStrategy::MessageThread,
        records,
        |start, end| stable_hash(&format!("message:{start}:{end}")),
    )
}

fn structured_chunks(
    content: &str,
    strategy: ChunkStrategy,
    policy: ChunkingPolicy,
) -> Vec<ChunkSpec> {
    let mut fields = Vec::<(usize, usize)>::new();
    let mut start = 0;
    for (offset, line) in content
        .split_inclusive('\n')
        .map(|line| (line.as_ptr() as usize, line))
    {
        let offset = offset.saturating_sub(content.as_ptr() as usize);
        if line.contains(':')
            && offset > start
            && line.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        {
            fields.push((start, offset));
            start = offset;
        }
    }
    if start < content.len() {
        fields.push((start, content.len()));
    }
    if fields.len() <= 1 {
        return bounded_ranges(content, policy, strategy);
    }
    partition_chunks(content, policy, strategy, fields, |start, end| {
        stable_hash(&format!("record:{start}:{end}"))
    })
}

// A partition shares one parent, but v2 chunk keys use offsets relative to it.
// Apply the document offset only to the stored byte range.
fn partition_chunks(
    content: &str,
    policy: ChunkingPolicy,
    strategy: ChunkStrategy,
    partitions: impl IntoIterator<Item = (usize, usize)>,
    parent_key: impl Fn(usize, usize) -> String,
) -> Vec<ChunkSpec> {
    let mut output = Vec::new();
    for (start, end) in partitions {
        let parent = parent_key(start, end);
        append_ranges(
            &mut output,
            &content[start..end],
            policy,
            strategy,
            start,
            Some(&parent),
        );
    }
    output
}

fn bounded_ranges(
    content: &str,
    policy: ChunkingPolicy,
    strategy: ChunkStrategy,
) -> Vec<ChunkSpec> {
    let mut output = Vec::new();
    append_ranges(&mut output, content, policy, strategy, 0, None);
    output
}

fn append_ranges(
    output: &mut Vec<ChunkSpec>,
    content: &str,
    policy: ChunkingPolicy,
    strategy: ChunkStrategy,
    offset: usize,
    parent: Option<&str>,
) {
    let target = policy.target_bytes.max(1);
    let overlap = policy.overlap_bytes.min(target.saturating_sub(1));
    let mut start = 0;
    while start < content.len() {
        let mut end = char_boundary_at_or_before(content, start.saturating_add(target));
        if end == start {
            end = next_char_boundary(content, start + 1);
        }
        if end < content.len() {
            let window = &content[start..end];
            let floor = window.len() / 2;
            end = window
                .rfind("\n\n")
                .filter(|position| *position >= floor)
                .map_or(end, |position| start + position + 2);
            end = char_boundary_at_or_before(content, end);
        }
        let leading_trimmed = content[start..end].trim_start();
        let text = leading_trimmed.trim_end();
        if !text.is_empty() {
            let start_byte = end - leading_trimmed.len();
            let end_byte = start_byte + text.len();
            output.push(ChunkSpec {
                key: stable_hash(&format!(
                    "{CHUNKING_CONTRACT_VERSION}:{}:{start_byte}:{end_byte}:{text}",
                    strategy.as_str()
                )),
                content: text.to_string(),
                ordinal: output.len(),
                strategy,
                parent_key: parent.map_or_else(
                    || stable_hash(&format!("{CHUNKING_CONTRACT_VERSION}:parent:{start}:{end}")),
                    str::to_owned,
                ),
                previous_key: None,
                next_key: None,
                start_byte: offset + start_byte,
                end_byte: offset + end_byte,
                policy_version: CHUNKING_CONTRACT_VERSION,
            });
        }
        if end == content.len() {
            break;
        }
        let mut next = char_boundary_at_or_before(content, end.saturating_sub(overlap));
        if next <= start {
            next = next_char_boundary(content, end);
        }
        start = next;
    }
}

fn link_chunks(chunks: &mut [ChunkSpec]) {
    for index in 0..chunks.len() {
        chunks[index].ordinal = index;
        chunks[index].previous_key = index
            .checked_sub(1)
            .map(|previous| chunks[previous].key.clone());
        chunks[index].next_key = (index + 1 < chunks.len()).then(|| chunks[index + 1].key.clone());
    }
}

fn char_boundary_at_or_before(value: &str, offset: usize) -> usize {
    let mut offset = offset.min(value.len());
    while offset > 0 && !value.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn next_char_boundary(value: &str, offset: usize) -> usize {
    let mut offset = offset.min(value.len());
    while offset < value.len() && !value.is_char_boundary(offset) {
        offset += 1;
    }
    offset
}

fn stable_hash(value: &str) -> String {
    crate::util::sha256_hex(value)
}

fn is_markdown_heading(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

fn is_html_heading(line: &str) -> bool {
    matches!(
        line.trim_start().as_bytes(),
        [b'<', b'h' | b'H', b'1'..=b'6', ..]
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn document(source: &str, content: &str, metadata: serde_json::Value) -> Document {
        Document {
            source: source.into(),
            source_id: "stable-source-id".into(),
            title: "Fixture".into(),
            content: content.into(),
            uri: None,
            updated_at: chrono::Utc::now(),
            project: "work".into(),
            acl: vec!["work".into()],
            metadata,
        }
    }

    #[test]
    fn generic_fallback_is_bounded_and_unicode_safe() {
        let value = document("unknown", &"🧠".repeat(2_000), json!({}));
        let chunks = chunk_document(&value);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.content.len() <= DEFAULT_TARGET_BYTES)
        );
        assert_eq!(chunks, chunk_document(&value));
        assert!(chunks.iter().any(|chunk| chunk.content.contains('🧠')));
    }

    #[test]
    fn small_chunk_targets_keep_whole_characters_and_advance_with_overlap() {
        let text = "a🧠界é";
        let value = document("files", text, json!({}));
        for target_bytes in 0..=3 {
            let chunks = chunk_document_with_policy(
                &value,
                ChunkingPolicy {
                    target_bytes,
                    overlap_bytes: DEFAULT_OVERLAP_BYTES,
                },
            );
            let expected = [("a", 0, 1), ("🧠", 1, 5), ("界", 5, 8), ("é", 8, 10)];
            assert_eq!(chunks.len(), expected.len());
            for (chunk, (part, start, end)) in chunks.iter().zip(expected) {
                assert_eq!(chunk.content, part);
                assert_eq!((chunk.start_byte, chunk.end_byte), (start, end));
            }
        }
    }

    #[test]
    fn html_headings_keep_search_hits_aligned_with_the_original_bytes() {
        let text = "Résumé 📚\n  <H2 id='setup'>Setup</H2>\n<p>First</p>\n<h6>Notes</h6>\n最後";
        let page = document(
            "files",
            text,
            json!({"content_type": "Text/HTML; charset=utf-8"}),
        );
        let chunks = chunk_document(&page);
        let expected = [
            "Résumé 📚",
            "<H2 id='setup'>Setup</H2>\n<p>First</p>",
            "<h6>Notes</h6>\n最後",
        ];
        assert_eq!(chunks.len(), expected.len());
        for (chunk, section) in chunks.iter().zip(expected) {
            assert_eq!(chunk.strategy, ChunkStrategy::HtmlSection);
            assert_eq!(chunk.content, section);
            assert_eq!(&text[chunk.start_byte..chunk.end_byte], section);
        }
        assert_ne!(chunks[1].parent_key, chunks[2].parent_key);
    }

    #[test]
    fn html_sections_follow_existing_heading_prefixes_without_rewriting_text() {
        let sections = [
            "Intro\n<h>\n<h0>\n<h7>\n<hé>\n<",
            "<H1>Résumé</H1>",
            "<h2 id='two'>Two</h2>",
            "<H3>Three</H3>",
            "<h4>Four</h4>",
            "<H5>Five</H5>",
            "<h6>Six</h6>\n<p>inline <h1> stays here</p>",
            // The v2 contract matches a prefix, even without a tag delimiter.
            "<h10>Legacy prefix",
        ];
        let text = sections.join("\n\u{2003}");
        let page = document("files", &text, json!({"format": "html"}));
        let chunks = chunk_document(&page);
        assert_eq!(chunks.len(), sections.len());
        for (chunk, expected) in chunks.iter().zip(sections) {
            assert_eq!(chunk.content, expected);
            assert_eq!(&text[chunk.start_byte..chunk.end_byte], expected);
        }
    }

    #[test]
    fn record_fields_keep_indented_continuations_with_their_label() {
        let record = document(
            "files",
            "Name: Zoë\n  note: follow up\nStatus: ready",
            json!({"record_type":"contact"}),
        );
        let chunks = chunk_document(&record);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].content, "Name: Zoë\n  note: follow up");
        assert_eq!(chunks[1].content, "Status: ready");
        assert_eq!(chunks[1].start_byte, "Name: Zoë\n  note: follow up\n".len());
        assert_eq!(stats(&record).strategy, "structured_record");
    }

    #[test]
    fn repeated_fields_keep_local_keys_and_absolute_ranges_with_unicode_padding() {
        let first = "A: é\n";
        let field = "B:  \u{2003}界\u{3000} abcd\n";
        let text = format!("{first}{field}{field}");
        let value = document("files", &text, json!({"fields":[]}));
        let chunks = chunk_document_with_policy(
            &value,
            ChunkingPolicy {
                target_bytes: 7,
                overlap_bytes: 0,
            },
        );
        let mut parts = chunks.iter().filter(|chunk| chunk.content == "界");
        let first_hit = parts.next().unwrap();
        let second_hit = parts.next().unwrap();
        assert!(parts.next().is_none());
        let local = stable_hash("cortana.chunking.v2:structured_record:7:10:界");
        assert_eq!(first_hit.key, local);
        assert_eq!(
            second_hit.key,
            stable_hash(&format!("{local}:at:{}", first.len() + field.len() + 7))
        );
        for (index, hit) in [first_hit, second_hit].into_iter().enumerate() {
            let start = first.len() + index * field.len();
            let end = start + field.len();
            assert_eq!((hit.start_byte, hit.end_byte), (start + 7, start + 10));
            let parent = stable_hash(&format!("record:{start}:{end}"));
            assert_eq!(hit.parent_key, parent);
            assert_eq!(chunks[hit.ordinal - 1].parent_key, parent);
            assert_eq!(chunks[hit.ordinal + 1].parent_key, parent);
        }
    }

    #[test]
    fn single_message_keeps_window_parents_and_skips_blank_ranges() {
        let text = "    \u{2003}a界 ";
        let value = document("local", text, json!({"thread_id":"example"}));
        let chunks = chunk_document_with_policy(
            &value,
            ChunkingPolicy {
                target_bytes: 4,
                overlap_bytes: 0,
            },
        );
        assert_eq!(chunks.len(), 2);
        assert_eq!((chunks[0].start_byte, chunks[0].end_byte), (7, 8));
        assert_eq!((chunks[1].start_byte, chunks[1].end_byte), (8, 11));
        assert_eq!(
            chunks[0].parent_key,
            stable_hash("cortana.chunking.v2:parent:4:8")
        );
        assert_eq!(
            chunks[1].parent_key,
            stable_hash("cortana.chunking.v2:parent:8:12")
        );
    }

    #[test]
    fn markdown_sections_keep_parent_and_neighbors_stable() {
        let value = document(
            "drive",
            "# One\nalpha\n\n# Two\nbeta",
            json!({"mime_type":"text/markdown"}),
        );
        let chunks = chunk_document(&value);
        assert_eq!(chunks[0].strategy, ChunkStrategy::MarkdownSection);
        assert!(chunks[0].next_key.is_some());
        assert_eq!(
            chunks[1].previous_key.as_deref(),
            Some(chunks[0].key.as_str())
        );
        assert_eq!(
            chunks[0].parent_key,
            stable_hash("cortana.chunking.v2:markdown_section:0:13")
        );
    }

    #[test]
    fn identical_sections_have_distinct_keys_and_valid_neighbor_links() {
        let document = document(
            "docs",
            "# Repeated\nThis is the same text.\n# Repeated\nThis is the same text.\n",
            serde_json::json!({"format": "markdown"}),
        );
        let chunks = chunk_document(&document);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].content, chunks[1].content);
        // Existing indexes refer to these v2 keys, including the offset-qualified repeat.
        assert_eq!(
            chunks[0].key,
            "5e742e6f17efde0b0fb79c78265217c500f2be253a69054f1cadb9e1727a83ff"
        );
        assert_eq!(
            chunks[1].key,
            "5b1d0ee51936f002656903292917a0ad7c67969473c1ca95a1c4c768835df93c"
        );
        assert_eq!(
            chunks[1].parent_key,
            "650bd28cf09f78f0d4985110a03408b2b3693c69503e4f2c5cfea2522371c8b5"
        );
        assert_ne!(chunks[0].key, chunks[1].key);
        assert_eq!(chunks[0].next_key.as_deref(), Some(chunks[1].key.as_str()));
        assert_eq!(
            chunks[1].previous_key.as_deref(),
            Some(chunks[0].key.as_str())
        );
    }

    #[test]
    fn message_and_event_metadata_select_structured_strategies() {
        let message = document(
            "gmail",
            "From: A\nhello\nFrom: B\nreply",
            json!({"thread_id":"t1"}),
        );
        let event = document(
            "google-calendar",
            "title: Launch\nstart: 2026-01-01",
            json!({"event_id":"e1"}),
        );
        assert_eq!(
            chunk_document(&message)[0].strategy,
            ChunkStrategy::MessageThread
        );
        assert_eq!(
            chunk_document(&event)[0].strategy,
            ChunkStrategy::CalendarEvent
        );
    }

    #[test]
    fn long_slack_threads_split_at_message_boundaries() {
        // The Slack connector puts a blank line between messages; a thread
        // longer than one chunk must not be cut in the middle of a message.
        let messages: Vec<String> = (0..24)
            .map(|index| format!("U{index}: {}", "word ".repeat(40 + index % 7).trim_end()))
            .collect();
        let content = messages.join("\n\n");
        let value = document("slack", &content, json!({"channel_id": "C1"}));
        let chunks = chunk_document(&value);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert_eq!(chunk.strategy, ChunkStrategy::MessageThread);
            assert!(chunk.content.len() <= DEFAULT_TARGET_BYTES);
            assert!(
                messages
                    .iter()
                    .any(|message| chunk.content.ends_with(message.as_str())),
                "chunk ends mid-message: {:?}",
                &chunk.content[chunk.content.len().saturating_sub(40)..]
            );
        }
    }

    #[test]
    fn stats_expose_bounded_comparison_inputs() {
        let value = document("unknown", "one\n\ntwo", json!({}));
        let stats = stats(&value);
        assert_eq!(stats.source_bytes, value.content.len());
        assert!(stats.chunk_bytes >= stats.source_bytes);
    }

    #[test]
    fn code_documents_use_revision_aware_symbol_chunks() {
        let mut value = document(
            "code",
            "fn first() {}\nfn second() {}\n",
            serde_json::json!({}),
        );
        value.source_id = "repo:src/lib.rs".into();
        value.metadata = serde_json::json!({"extension": "rs", "code": {"repository_id": "repo", "revision": "abc:main:committed"}});
        let chunks = chunk_document(&value);
        assert_eq!(chunks.len(), 2);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.strategy == ChunkStrategy::CodeSymbol)
        );
        assert!(chunks[0].content.contains("first"));
        assert!(chunks[1].content.contains("second"));
    }

    #[test]
    fn rust_lifetimes_and_comment_apostrophes_keep_symbol_chunks() {
        let mut value = document(
            "code",
            "// Don't fall back.\nfn first<'a>(x: &'a str) -> &'a str { x }\nfn second() -> char { '}' }\n",
            serde_json::json!({}),
        );
        value.source_id = "repo:src/lib.rs".into();
        value.metadata = serde_json::json!({"extension": "rs", "code": {"repository_id": "repo", "revision": "abc:main:committed"}});
        let chunks = chunk_document(&value);
        assert!(!chunks.is_empty());
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.strategy == ChunkStrategy::CodeSymbol),
            "lifetimes must not make the parse Partial and force generic chunks"
        );
    }

    #[test]
    fn partial_code_parse_uses_generic_fallback_even_when_a_symbol_was_found() {
        let mut value = document("code", "fn partial() {\n", serde_json::json!({}));
        value.source_id = "repo:src/lib.rs".into();
        value.metadata = serde_json::json!({"code": {"repository_id": "repo", "revision": "abc:main:committed"}});
        let chunks = chunk_document(&value);
        assert!(!chunks.is_empty());
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.strategy == ChunkStrategy::Generic)
        );
    }
}
