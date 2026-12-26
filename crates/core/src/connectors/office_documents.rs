use std::io::{Cursor, Read};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};

pub(super) const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_DECODED_STREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_DOCX_XML_BYTES: usize = 4 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 2_000_000;
const MAX_PAGES: usize = 64;
const MAX_SECTIONS: usize = 64;
const WORD_NAMESPACE: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const STRICT_WORD_NAMESPACE: &str = "http://purl.oclc.org/ooxml/wordprocessingml/main";

#[derive(Clone, Copy)]
pub(super) enum Format {
    Pdf,
    Docx,
}

impl Format {
    pub(super) fn for_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("pdf") {
            Some(Self::Pdf)
        } else if extension.eq_ignore_ascii_case("docx") {
            Some(Self::Docx)
        } else {
            None
        }
    }

    pub(super) fn extract(self, bytes: &[u8]) -> Result<ExtractedDocument> {
        ensure!(
            bytes.len() as u64 <= MAX_FILE_BYTES,
            "document exceeds its input size limit"
        );
        let text = match self {
            Self::Pdf => pdf_text(bytes)?,
            Self::Docx => docx_text(bytes)?,
        };
        let mut metadata = json!({
            "format": match self { Self::Pdf => "pdf", Self::Docx => "docx" },
            "no_text": text.content.is_empty(),
            "truncated": text.truncated,
        });
        metadata[match self {
            Self::Pdf => "pages",
            Self::Docx => "sections",
        }] = serde_json::to_value(text.parts)?;
        Ok(ExtractedDocument {
            content: text.content,
            metadata,
        })
    }
}

pub(super) struct ExtractedDocument {
    pub(super) content: String,
    pub(super) metadata: Value,
}

#[derive(Serialize)]
struct Part {
    number: usize,
    start_byte: usize,
    end_byte: usize,
    no_text: bool,
}

#[derive(Default)]
struct ExtractedText {
    content: String,
    parts: Vec<Part>,
    truncated: bool,
}

impl ExtractedText {
    fn append(&mut self, text: &str) {
        let text = text.trim();
        let separator = if text.is_empty() || self.content.is_empty() {
            ""
        } else {
            "\n\n"
        };
        let available = MAX_TEXT_BYTES.saturating_sub(self.content.len() + separator.len());
        let mut end = text.len().min(available);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.truncated |= end < text.len();
        if end > 0 {
            self.content.push_str(separator);
        }
        let start_byte = self.content.len();
        self.content.push_str(&text[..end]);
        self.parts.push(Part {
            number: self.parts.len() + 1,
            start_byte,
            end_byte: self.content.len(),
            no_text: text.is_empty(),
        });
    }
}

fn pdf_text(bytes: &[u8]) -> Result<ExtractedText> {
    let options = lopdf::LoadOptions {
        strict: true,
        max_decompressed_size: Some(MAX_DECODED_STREAM_BYTES),
        ..lopdf::LoadOptions::default()
    };
    let document = lopdf::Document::load_mem_with_options(bytes, options)?;
    ensure!(!document.is_encrypted(), "encrypted PDF");
    let pages = document.page_iter().take(MAX_PAGES + 1).count();
    ensure!(
        (1..=MAX_PAGES).contains(&pages),
        "PDF exceeds the supported page range"
    );
    let mut extracted = ExtractedText::default();
    for page in 1..=pages {
        let text = document.extract_text_with_limit(&[page as u32], MAX_DECODED_STREAM_BYTES)?;
        extracted.append(&text);
        if extracted.truncated {
            break;
        }
    }
    Ok(extracted)
}

fn docx_text(bytes: &[u8]) -> Result<ExtractedText> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let xml = archive.by_name("word/document.xml")?;
    ensure!(
        xml.size() <= MAX_DOCX_XML_BYTES as u64,
        "DOCX document XML exceeds its size limit"
    );
    let mut bytes = Vec::new();
    xml.take(MAX_DOCX_XML_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_DOCX_XML_BYTES,
        "DOCX document XML exceeds its size limit"
    );
    let xml = decode_xml(&bytes)?;
    let document = roxmltree::Document::parse_with_options(
        &xml,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..roxmltree::ParsingOptions::default()
        },
    )?;
    let body = document
        .root_element()
        .children()
        .find(|node| matches!(word_tag(*node), Some("body")))
        .context("DOCX is missing its document body")?;
    let mut extracted = ExtractedText::default();
    let mut section = String::new();
    let mut section_boundary = false;
    for node in body.descendants() {
        match word_tag(node) {
            Some("p") if section_boundary => {
                extracted.append(&section);
                ensure!(
                    extracted.parts.len() < MAX_SECTIONS,
                    "DOCX exceeds its section limit"
                );
                if extracted.truncated {
                    return Ok(extracted);
                }
                section.clear();
                section_boundary = false;
            }
            Some("p" | "br" | "cr") if !section.is_empty() => section.push('\n'),
            Some("tab") => section.push('\t'),
            Some("t") => section.push_str(node.text().unwrap_or("")),
            Some("sectPr") => section_boundary = true,
            _ => {}
        }
    }
    extracted.append(&section);
    Ok(extracted)
}

fn word_tag<'input>(node: roxmltree::Node<'_, 'input>) -> Option<&'input str> {
    let tag = node.tag_name();
    matches!(
        tag.namespace(),
        Some(WORD_NAMESPACE | STRICT_WORD_NAMESPACE)
    )
    .then(|| tag.name())
}

fn decode_xml(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>> {
    let little_endian = bytes.starts_with(&[0xff, 0xfe]);
    if little_endian || bytes.starts_with(&[0xfe, 0xff]) {
        let (pairs, extra) = bytes[2..].as_chunks::<2>();
        ensure!(extra.is_empty(), "invalid DOCX UTF-16 XML");
        let code_units = pairs
            .iter()
            .map(|pair| {
                if little_endian {
                    u16::from_le_bytes(*pair)
                } else {
                    u16::from_be_bytes(*pair)
                }
            })
            .collect::<Vec<_>>();
        return Ok(String::from_utf16(&code_units)?.into());
    }
    Ok(std::str::from_utf8(bytes)?.into())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use lopdf::{Dictionary, Document, Object, Stream, dictionary};
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::{Format, MAX_PAGES};

    fn pdf(pages: &[&str]) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
        let mut children = Vec::new();
        for content in pages {
            let stream =
                doc.add_object(Stream::new(Dictionary::new(), content.as_bytes().to_vec()));
            let page = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => stream,
                "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 300.into(), 300.into()],
            });
            children.push(Object::Reference(page));
        }
        doc.objects.insert(
            pages_id,
            dictionary! {
                "Type" => "Pages", "Kids" => children, "Count" => pages.len() as i64,
            }
            .into(),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn pdf_tracks_searchable_pages_and_marks_scans_without_text() {
        let bytes = pdf(&["BT /F1 10 Tf (worker runbook) Tj ET", ""]);
        let result = Format::Pdf.extract(&bytes).unwrap();
        assert_eq!(result.content, "worker runbook");
        assert_eq!(result.metadata["pages"][0]["end_byte"], 14);
        assert_eq!(result.metadata["pages"][1]["no_text"], true);
        let scan = Format::Pdf.extract(&pdf(&[""])).unwrap();
        assert!(scan.content.is_empty());
        assert_eq!(scan.metadata["no_text"], true);
    }

    #[test]
    fn pdf_limit_stops_before_extracting_an_unbounded_page_tree() {
        let bytes = pdf(&vec![""; MAX_PAGES + 1]);
        assert!(Format::Pdf.extract(&bytes).is_err());
    }

    fn docx(xml: &[u8]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file("word/document.xml", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(xml).unwrap();
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn reads_docx_sections_and_decodes_xml_text() {
        let bytes = docx(
            br#"
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:sectPr/></w:pPr><w:r><w:t>Workers &amp; queues</w:t></w:r></w:p>
    <w:p><w:r><w:t>Readiness</w:t></w:r></w:p>
    <w:sectPr/>
  </w:body>
</w:document>"#,
        );
        let result = Format::Docx.extract(&bytes).unwrap();
        assert_eq!(result.content, "Workers & queues\n\nReadiness");
        assert_eq!(result.metadata["sections"][1]["start_byte"], 18);
    }

    #[test]
    fn utf16_docx_preserves_searchable_text_and_utf8_section_offsets() {
        let xml = r#"<d:document xmlns:d="http://purl.oclc.org/ooxml/wordprocessingml/main">
            <d:body>
                <d:p><d:pPr><d:sectPr/></d:pPr>
                    <d:r><d:t>Caf</d:t></d:r><d:r><d:t>é</d:t><d:tab/><d:t>📚</d:t></d:r>
                </d:p>
                <d:p><d:r><d:t>Next</d:t><d:br/><d:t>line</d:t></d:r></d:p>
            </d:body>
        </d:document>"#;
        for encode in [u16::to_le_bytes, u16::to_be_bytes] {
            let bytes = std::iter::once(0xfeff)
                .chain(xml.encode_utf16())
                .flat_map(encode)
                .collect::<Vec<_>>();
            let format = Format::for_path(std::path::Path::new("plan.DoCx")).unwrap();
            let result = format.extract(&docx(&bytes)).unwrap();
            let first = "Café\t📚";
            assert_eq!(result.content, format!("{first}\n\nNext\nline"));
            let sections = &result.metadata["sections"];
            assert_eq!(sections[0]["end_byte"], first.len());
            assert_eq!(sections[1]["start_byte"], first.len() + 2);
            assert_eq!(sections[1]["end_byte"], result.content.len());
            assert_eq!(result.metadata["truncated"], false);
        }
    }

    #[test]
    fn malformed_docx_is_not_mistaken_for_a_textless_document() {
        let empty = br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p/></w:body></w:document>"#;
        let result = Format::Docx.extract(&docx(empty)).unwrap();
        assert!(result.content.is_empty());
        assert_eq!(result.metadata["no_text"], true);

        for invalid in ["<document>", "<document><body/></document>"] {
            assert!(Format::Docx.extract(&docx(invalid.as_bytes())).is_err());
        }
    }

    #[test]
    fn incomplete_utf16_is_rejected_even_when_the_remaining_xml_is_valid() {
        let xml = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>📚</w:t></w:r></w:p></w:body></w:document>"#;
        let mut bytes = std::iter::once(0xfeff)
            .chain(xml.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>();
        bytes.push(0x20);
        assert!(Format::Docx.extract(&docx(&bytes)).is_err());

        let unpaired = xml
            .encode_utf16()
            .filter(|unit| !(0xdc00..=0xdfff).contains(unit));
        let bytes = std::iter::once(0xfeff)
            .chain(unpaired)
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>();
        assert!(Format::Docx.extract(&docx(&bytes)).is_err());
    }

    #[test]
    fn docx_truncation_keeps_complete_characters_and_omits_later_sections() {
        let prefix = "a".repeat(super::MAX_TEXT_BYTES - 1);
        let xml = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:body>
                <w:p><w:pPr><w:sectPr/></w:pPr><w:r><w:t>{prefix}📚</w:t></w:r></w:p>
                <w:p><w:r><w:t>later</w:t></w:r></w:p>
            </w:body>
        </w:document>"#
        );
        let result = Format::Docx.extract(&docx(xml.as_bytes())).unwrap();
        assert_eq!(result.metadata["truncated"], true);
        assert_eq!(result.content.len(), prefix.len());
        assert_eq!(result.content, prefix);
        let sections = result.metadata["sections"].as_array().unwrap();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0]["end_byte"], result.content.len());
    }

    #[test]
    fn docx_at_the_section_limit_is_read_but_an_extra_section_is_rejected() {
        let extract = |count| {
            let paragraphs =
                "<w:p><w:pPr><w:sectPr/></w:pPr><w:r><w:t>section</w:t></w:r></w:p>".repeat(count);
            let xml = format!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{paragraphs}</w:body></w:document>"#
            );
            Format::Docx.extract(&docx(xml.as_bytes()))
        };
        let full = extract(super::MAX_SECTIONS).unwrap();
        assert_eq!(
            full.content,
            vec!["section"; super::MAX_SECTIONS].join("\n\n")
        );
        assert!(extract(super::MAX_SECTIONS + 1).is_err());
    }
}
