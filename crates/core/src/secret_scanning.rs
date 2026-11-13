use std::ops::Range;

use crate::model::Document;

pub const REDACTION_MARKER: &str = "[REDACTED]";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocumentScanReport {
    pub findings: usize,
    pub unsafe_identity: bool,
}

pub fn contains_secret(text: &str) -> bool {
    !secret_spans(text).is_empty()
}

pub fn redact_document(document: &mut Document) -> DocumentScanReport {
    redact_document_with_cancellation(document, || false)
        .expect("non-cancellable secret scan cannot be interrupted")
}

pub fn redact_document_with_cancellation(
    document: &mut Document,
    mut is_cancelled: impl FnMut() -> bool,
) -> Option<DocumentScanReport> {
    let mut report = DocumentScanReport::default();
    for identity in [&document.source, &document.source_id, &document.project]
        .into_iter()
        .chain(document.acl.iter())
    {
        let spans = secret_spans_with_cancellation(identity, &mut is_cancelled)?;
        if !spans.is_empty() {
            report.findings = report.findings.saturating_add(spans.len());
            report.unsafe_identity = true;
        }
    }

    let (content, findings) = redact_text_with_cancellation(&document.content, &mut is_cancelled)?;
    document.content = content;
    report.findings = report.findings.saturating_add(findings);

    let (title, findings) = redact_text_with_cancellation(&document.title, &mut is_cancelled)?;
    document.title = title;
    report.findings = report.findings.saturating_add(findings);

    if let Some(uri) = document.uri.as_mut() {
        let (redacted, findings) = redact_text_with_cancellation(uri, &mut is_cancelled)?;
        *uri = redacted;
        report.findings = report.findings.saturating_add(findings);
    }

    report.findings = report
        .findings
        .saturating_add(redact_json_strings_with_context(
            &mut document.metadata,
            None,
            &mut is_cancelled,
        )?);
    Some(report)
}

pub fn redact_text(text: &str) -> (String, usize) {
    redact_text_with_cancellation(text, &mut || false)
        .expect("non-cancellable secret scan cannot be interrupted")
}

fn redact_text_with_cancellation(
    text: &str,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<(String, usize)> {
    let spans = secret_spans_with_cancellation(text, is_cancelled)?;
    if spans.is_empty() {
        let mut unchanged = String::with_capacity(text.len());
        append_cancellable(&mut unchanged, text, is_cancelled)?;
        return Some((unchanged, 0));
    }
    let redacted = redact_spans_with_cancellation(text, &spans, is_cancelled)?;
    Some((redacted, spans.len()))
}

fn redact_spans_with_cancellation(
    text: &str,
    spans: &[Range<usize>],
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<String> {
    let mut redacted = String::with_capacity(text.len());
    let mut cursor = 0;
    for (index, span) in spans.iter().enumerate() {
        if index & 0x00ff == 0 && is_cancelled() {
            return None;
        }
        append_cancellable(&mut redacted, &text[cursor..span.start], is_cancelled)?;
        redacted.push_str(REDACTION_MARKER);
        cursor = span.end;
    }
    append_cancellable(&mut redacted, &text[cursor..], is_cancelled)?;
    Some(redacted)
}

fn append_cancellable(
    destination: &mut String,
    text: &str,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<()> {
    let mut cursor = 0_usize;
    let mut copied_since_check = 0_usize;
    while cursor < text.len() {
        let mut end = cursor.saturating_add(4_096).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        destination.push_str(&text[cursor..end]);
        copied_since_check = copied_since_check.saturating_add(end - cursor);
        cursor = end;
        if copied_since_check >= 4_096 {
            copied_since_check = 0;
            if is_cancelled() {
                return None;
            }
        }
    }
    Some(())
}

fn redact_json_strings_with_context(
    value: &mut serde_json::Value,
    key_context: Option<&str>,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<usize> {
    if is_cancelled() {
        return None;
    }
    match value {
        serde_json::Value::String(text) => {
            let (redacted, findings) = redact_text_with_cancellation(text, is_cancelled)?;
            if findings > 0 {
                *text = redacted;
                return Some(findings);
            }
            let Some(key) = key_context else {
                return Some(0);
            };
            if !is_secret_assignment_key(key.as_bytes(), is_cancelled)? {
                return Some(0);
            }
            let contextual = format!("{key}={text}");
            let (redacted, findings) = redact_text_with_cancellation(&contextual, is_cancelled)?;
            if findings == 0 {
                return Some(0);
            }
            *text = redacted
                .strip_prefix(&format!("{key}="))
                .unwrap_or(REDACTION_MARKER)
                .to_owned();
            Some(findings)
        }
        serde_json::Value::Array(values) => {
            let mut findings = 0_usize;
            for value in values {
                findings = findings.saturating_add(redact_json_strings_with_context(
                    value,
                    key_context,
                    is_cancelled,
                )?);
            }
            Some(findings)
        }
        serde_json::Value::Object(values) => {
            let old = std::mem::take(values);
            let mut findings = 0_usize;
            let mut used_keys = std::collections::HashSet::with_capacity(old.len());
            let mut next_suffix = std::collections::HashMap::<String, usize>::new();
            for (index, (key, mut value)) in old.into_iter().enumerate() {
                if index & 0x00ff == 0 && is_cancelled() {
                    return None;
                }
                let (key, key_findings) = redact_text_with_cancellation(&key, is_cancelled)?;
                findings = findings.saturating_add(key_findings);
                findings = findings.saturating_add(redact_json_strings_with_context(
                    &mut value,
                    Some(&key),
                    is_cancelled,
                )?);
                let unique_key = if used_keys.insert(key.clone()) {
                    key.clone()
                } else {
                    let suffix = next_suffix.entry(key.clone()).or_insert(2_usize);
                    let mut probes = 0_usize;
                    loop {
                        if probes & 0x00ff == 0 && is_cancelled() {
                            return None;
                        }
                        let candidate = format!("{key}_{suffix}");
                        *suffix = suffix.saturating_add(1);
                        probes = probes.saturating_add(1);
                        if used_keys.insert(candidate.clone()) {
                            break candidate;
                        }
                    }
                };
                values.insert(unique_key, value);
            }
            Some(findings)
        }
        _ => Some(0),
    }
}

fn secret_spans(text: &str) -> Vec<Range<usize>> {
    secret_spans_with_cancellation(text, &mut || false)
        .expect("non-cancellable secret scan cannot be interrupted")
}

fn secret_spans_with_cancellation(
    text: &str,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<Vec<Range<usize>>> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    add_fixed_tokens(bytes, &mut spans, is_cancelled)?;
    add_private_key_blocks(bytes, &mut spans, is_cancelled)?;
    add_jwts(bytes, &mut spans, is_cancelled)?;
    add_high_entropy_assignments(bytes, &mut spans, is_cancelled)?;
    spans.sort_unstable_by_key(|span| (span.start, span.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(previous) = merged.last_mut()
            && span.start <= previous.end
        {
            previous.end = previous.end.max(span.end);
        } else {
            merged.push(span);
        }
    }
    Some(merged)
}

fn add_fixed_tokens(
    bytes: &[u8],
    spans: &mut Vec<Range<usize>>,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<()> {
    const OPAQUE_PREFIXES: &[(&[u8], usize)] = &[
        (b"github_pat_", 20),
        (b"ghp_", 20),
        (b"gho_", 20),
        (b"ghu_", 20),
        (b"ghs_", 20),
        (b"ghr_", 20),
        (b"glpat-", 20),
        (b"gldt-", 20),
        (b"glrt-", 20),
        (b"glcbt-", 20),
        (b"sk-proj-", 20),
        (b"sk-svcacct-", 20),
        (b"sk-", 32),
        (b"ya29.", 20),
    ];
    let mut start = 0_usize;
    let mut next_check = 0_usize;
    while start < bytes.len() {
        if start >= next_check {
            if is_cancelled() {
                return None;
            }
            next_check = start.saturating_add(4_096);
        }
        let mut matched_end = start;
        if has_token_boundary_before(bytes, start) {
            if bytes[start..].starts_with(b"AKIA") || bytes[start..].starts_with(b"ASIA") {
                let end = start.saturating_add(20);
                if end <= bytes.len()
                    && bytes[start + 4..end]
                        .iter()
                        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
                {
                    spans.push(start..end);
                    matched_end = end;
                }
            }
            if matched_end == start && bytes[start..].starts_with(b"AIza") {
                let end = start.saturating_add(39);
                if end <= bytes.len()
                    && bytes[start + 4..end]
                        .iter()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
                {
                    spans.push(start..end);
                    matched_end = end;
                }
            }
            for (prefix, minimum) in OPAQUE_PREFIXES {
                if matched_end != start {
                    break;
                }
                if !bytes[start..].starts_with(prefix) {
                    continue;
                }
                let value_start = start + prefix.len();
                let mut end = value_start;
                while end < bytes.len() && is_opaque_token_byte(bytes[end]) {
                    if end >= next_check {
                        if is_cancelled() {
                            return None;
                        }
                        next_check = end.saturating_add(4_096);
                    }
                    end += 1;
                }
                if end - value_start >= *minimum {
                    spans.push(start..end);
                    matched_end = end;
                }
            }
        }
        start = if matched_end > start {
            matched_end
        } else {
            start + 1
        };
    }
    Some(())
}

fn add_private_key_blocks(
    bytes: &[u8],
    spans: &mut Vec<Range<usize>>,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<()> {
    let mut search_from = 0;
    while let Some(relative_start) =
        find_bytes_with_cancellation(&bytes[search_from..], b"-----BEGIN ", is_cancelled)?
    {
        if search_from & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        let start = search_from + relative_start;
        let header_start = start + b"-----BEGIN ".len();
        let Some(header_end_relative) =
            find_bytes_with_cancellation(&bytes[header_start..], b"-----", is_cancelled)?
        else {
            break;
        };
        let header_end = header_start + header_end_relative;
        if find_bytes_with_cancellation(
            &bytes[header_start..header_end],
            b"PRIVATE KEY",
            is_cancelled,
        )?
        .is_some()
        {
            let body_start = header_end + b"-----".len();
            match find_next_pem_marker(bytes, body_start, is_cancelled)? {
                Some((marker_start, PemMarker::End)) => {
                    let footer_start = marker_start + b"-----END ".len();
                    if let Some(end_marker_relative) = find_bytes_with_cancellation(
                        &bytes[footer_start..],
                        b"-----",
                        is_cancelled,
                    )? {
                        let end = footer_start + end_marker_relative + b"-----".len();
                        let (body_end, valid_body) =
                            pem_body_end(&bytes[body_start..marker_start], is_cancelled)?;
                        if valid_body && body_end >= 32 {
                            spans.push(start..end);
                        }
                        search_from = end;
                        continue;
                    }
                    search_from = footer_start;
                }
                Some((marker_start, PemMarker::Begin)) => {
                    let (body_end, _) =
                        pem_body_end(&bytes[body_start..marker_start], is_cancelled)?;
                    if body_end >= 32 {
                        spans.push(start..body_start + body_end);
                    }
                    search_from = marker_start;
                }
                None => {
                    let (body_end, _) = pem_body_end(&bytes[body_start..], is_cancelled)?;
                    if body_end >= 32 {
                        spans.push(start..body_start + body_end);
                    }
                    break;
                }
            }
            continue;
        }
        search_from = header_end + b"-----".len();
    }
    Some(())
}

#[derive(Clone, Copy)]
enum PemMarker {
    Begin,
    End,
}

/// Find the first PEM boundary after a header in one forward pass. Limiting
/// each candidate to the next BEGIN or END marker prevents malformed repeated
/// headers from rescanning the entire remaining document.
fn find_next_pem_marker(
    bytes: &[u8],
    start: usize,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<Option<(usize, PemMarker)>> {
    for offset in 0..bytes.len().saturating_sub(start) {
        if offset & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        let cursor = start + offset;
        if bytes[cursor..].starts_with(b"-----BEGIN ") {
            return Some(Some((cursor, PemMarker::Begin)));
        }
        if bytes[cursor..].starts_with(b"-----END ") {
            return Some(Some((cursor, PemMarker::End)));
        }
    }
    Some(None)
}

fn add_jwts(
    bytes: &[u8],
    spans: &mut Vec<Range<usize>>,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<()> {
    let mut cursor = 0_usize;
    while cursor < bytes.len() {
        if cursor & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        if !is_base64url(bytes[cursor]) {
            cursor += 1;
            continue;
        }
        let first_start = cursor;
        cursor = consume_base64url_cancellable(bytes, cursor, is_cancelled)?;
        let first_end = cursor;
        let mut first_candidate = None;
        for start in first_start..first_end {
            if start & 0x0fff == 0 && is_cancelled() {
                return None;
            }
            if bytes[start..].starts_with(b"eyJ") && has_token_boundary_before(bytes, start) {
                first_candidate = Some(start);
                break;
            }
        }
        if bytes.get(first_end) != Some(&b'.') {
            continue;
        }
        let second_start = first_end + 1;
        let second_end = consume_base64url_cancellable(bytes, second_start, is_cancelled)?;
        if bytes.get(second_end) != Some(&b'.') {
            cursor = second_end;
            continue;
        }
        let third_start = second_end + 1;
        let third_end = consume_base64url_cancellable(bytes, third_start, is_cancelled)?;
        if let Some(start) = first_candidate
            && first_end - start >= 8
            && second_end - second_start >= 8
            && third_end - third_start >= 8
        {
            spans.push(start..third_end);
        }
    }
    Some(())
}

fn consume_base64url_cancellable(
    bytes: &[u8],
    start: usize,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<usize> {
    let mut cursor = start;
    while cursor < bytes.len() && is_base64url(bytes[cursor]) {
        if (cursor - start) & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        cursor += 1;
    }
    Some(cursor)
}

fn add_high_entropy_assignments(
    bytes: &[u8],
    spans: &mut Vec<Range<usize>>,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<()> {
    let mut delimiter = 0_usize;
    while delimiter < bytes.len() {
        if delimiter & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        if !matches!(bytes[delimiter], b'=' | b':') {
            delimiter += 1;
            continue;
        }
        let mut key_end = delimiter;
        while key_end > 0
            && matches!(
                bytes[key_end - 1],
                b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\''
            )
        {
            if key_end & 0x0fff == 0 && is_cancelled() {
                return None;
            }
            key_end -= 1;
        }
        let mut key_start = key_end;
        while key_start > 0 && is_assignment_key_byte(bytes[key_start - 1]) {
            if key_start & 0x0fff == 0 && is_cancelled() {
                return None;
            }
            key_start -= 1;
        }
        if key_start == key_end
            || !is_secret_assignment_key(&bytes[key_start..key_end], is_cancelled)?
        {
            delimiter += 1;
            continue;
        }
        let mut value_start = delimiter + 1;
        while value_start < bytes.len()
            && matches!(
                bytes[value_start],
                b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\''
            )
        {
            if value_start & 0x0fff == 0 && is_cancelled() {
                return None;
            }
            value_start += 1;
        }
        let mut value_end = value_start;
        while value_end < bytes.len()
            && (is_opaque_token_byte(bytes[value_end]) || bytes[value_end] == b'+')
        {
            if value_end & 0x0fff == 0 && is_cancelled() {
                return None;
            }
            value_end += 1;
        }
        let value = &bytes[value_start..value_end];
        if value.len() >= 20 && shannon_entropy_with_cancellation(value, is_cancelled)? >= 3.5 {
            spans.push(value_start..value_end);
        }
        delimiter = value_end.max(delimiter + 1);
    }
    Some(())
}

fn is_secret_assignment_key(key: &[u8], is_cancelled: &mut impl FnMut() -> bool) -> Option<bool> {
    const REFERENCE_SUFFIXES: &[&[u8]] = &[b"_env", b"_env_var", b"_environment_variable"];
    if REFERENCE_SUFFIXES.iter().any(|suffix| {
        key.len() >= suffix.len()
            && key[key.len() - suffix.len()..]
                .iter()
                .zip(suffix.iter())
                .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
    }) {
        return Some(false);
    }
    const MARKERS: &[&[u8]] = &[
        b"token".as_slice(),
        b"secret".as_slice(),
        b"password".as_slice(),
        b"passwd".as_slice(),
        b"api_key".as_slice(),
        b"apikey".as_slice(),
        b"access_key".as_slice(),
        b"client_secret".as_slice(),
        b"credential".as_slice(),
        b"private_key".as_slice(),
        b"authorization".as_slice(),
        b"bearer".as_slice(),
        b"accountkey".as_slice(),
        b"signing_key".as_slice(),
    ];
    for marker in MARKERS {
        if marker.len() > key.len() {
            continue;
        }
        for (index, window) in key.windows(marker.len()).enumerate() {
            if index & 0x0fff == 0 && is_cancelled() {
                return None;
            }
            if window
                .iter()
                .zip(marker.iter())
                .all(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
            {
                return Some(true);
            }
        }
    }
    Some(false)
}

fn shannon_entropy_with_cancellation(
    bytes: &[u8],
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<f64> {
    let mut counts = [0_usize; 256];
    for (index, byte) in bytes.iter().enumerate() {
        if index & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        counts[usize::from(*byte)] += 1;
    }
    let length = bytes.len() as f64;
    Some(
        counts
            .into_iter()
            .filter(|count| *count > 0)
            .map(|count| {
                let probability = count as f64 / length;
                -probability * probability.log2()
            })
            .sum(),
    )
}

fn pem_body_end(bytes: &[u8], is_cancelled: &mut impl FnMut() -> bool) -> Option<(usize, bool)> {
    let payload_start = encrypted_pem_payload_start(bytes, is_cancelled)?.unwrap_or(0);
    let mut last_valid_end = payload_start;
    let mut base64_bytes = 0_usize;
    let mut complete = true;
    for (index, byte) in bytes[payload_start..].iter().enumerate() {
        if index & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=') {
            base64_bytes += 1;
            last_valid_end = payload_start + index + 1;
        } else if !matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            complete = false;
            break;
        }
    }
    Some((
        if base64_bytes >= 32 {
            last_valid_end
        } else {
            0
        },
        complete,
    ))
}

/// Return the payload offset for the legacy OpenSSL encrypted PEM armor form.
/// Other PEM bodies continue to be validated from byte zero.
fn encrypted_pem_payload_start(
    bytes: &[u8],
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<Option<usize>> {
    let cursor = if bytes.starts_with(b"\r\n") {
        2
    } else if bytes.starts_with(b"\n") {
        1
    } else {
        0
    };
    let Some((proc_type, next_line)) = pem_line(bytes, cursor, is_cancelled)? else {
        return Some(None);
    };
    let Some(proc_type) = proc_type.strip_prefix(b"Proc-Type:") else {
        return Some(None);
    };
    if !trim_ascii_whitespace(proc_type).eq_ignore_ascii_case(b"4,ENCRYPTED") {
        return Some(None);
    }

    let Some((dek_info, next_line)) = pem_line(bytes, next_line, is_cancelled)? else {
        return Some(None);
    };
    let Some(dek_info) = dek_info.strip_prefix(b"DEK-Info:") else {
        return Some(None);
    };
    let dek_info = trim_ascii_whitespace(dek_info);
    let Some(separator) = dek_info.iter().position(|byte| *byte == b',') else {
        return Some(None);
    };
    let (cipher, separator_and_initialization_vector) = dek_info.split_at(separator);
    let initialization_vector = &separator_and_initialization_vector[1..];
    let cipher = trim_ascii_whitespace(cipher);
    let initialization_vector = trim_ascii_whitespace(initialization_vector);
    if cipher.is_empty()
        || !cipher
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'-')
        || !(16..=128).contains(&initialization_vector.len())
        || !initialization_vector.len().is_multiple_of(2)
        || !initialization_vector.iter().all(u8::is_ascii_hexdigit)
    {
        return Some(None);
    }

    let Some((blank_line, payload_start)) = pem_line(bytes, next_line, is_cancelled)? else {
        return Some(None);
    };
    if !trim_ascii_whitespace(blank_line).is_empty() {
        return Some(None);
    }
    Some(Some(payload_start))
}

fn pem_line<'a>(
    bytes: &'a [u8],
    start: usize,
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<Option<(&'a [u8], usize)>> {
    if start >= bytes.len() {
        return Some(None);
    }
    let mut cursor = start;
    while cursor < bytes.len() {
        if (cursor - start) & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        if bytes[cursor] == b'\n' {
            let end = if cursor > start && bytes[cursor - 1] == b'\r' {
                cursor - 1
            } else {
                cursor
            };
            return Some(Some((&bytes[start..end], cursor + 1)));
        }
        cursor += 1;
    }
    Some(Some((&bytes[start..], bytes.len())))
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

fn is_base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn has_token_boundary_before(bytes: &[u8], start: usize) -> bool {
    start == 0 || !bytes[start - 1].is_ascii_alphanumeric()
}

fn is_opaque_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'=' | b'/')
}

fn is_assignment_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn find_bytes_with_cancellation(
    haystack: &[u8],
    needle: &[u8],
    is_cancelled: &mut impl FnMut() -> bool,
) -> Option<Option<usize>> {
    if needle.is_empty() {
        return Some(Some(0));
    }
    for (index, window) in haystack.windows(needle.len()).enumerate() {
        if index & 0x0fff == 0 && is_cancelled() {
            return None;
        }
        if window == needle {
            return Some(Some(index));
        }
    }
    Some(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn document(content: &str) -> Document {
        Document {
            source: "synthetic".into(),
            source_id: "fixture.md".into(),
            title: "fixture title".into(),
            content: content.into(),
            uri: None,
            updated_at: Utc::now(),
            project: "work".into(),
            acl: Vec::new(),
            metadata: serde_json::json!({}),
        }
    }

    fn high_entropy_fixture() -> String {
        ["K9vT2mR8xP", "5qW1zA6nC3"].concat()
    }

    fn aws_access_key_fixture() -> String {
        ["AKIA", "1234567890", "ABCDEF"].concat()
    }

    fn pem_boundary_fixture(boundary: &str, kind: &str) -> String {
        format!("-----{boundary} {kind}-----")
    }

    fn quoted_pem_header_fixture() -> String {
        format!(
            "const PEM_HEADER: &str = {:?};",
            pem_boundary_fixture("BEGIN", "PRIVATE KEY")
        )
    }

    #[test]
    fn finds_concatenated_cloud_github_gitlab_private_key_jwt_and_assignment_fixtures() {
        let github = format!("ghp_{}", "A".repeat(36));
        let fine_grained_github = format!("github_pat_{}", "B".repeat(30));
        let gitlab = format!("glpat-{}", "C".repeat(24));
        let openai_project = format!("sk-proj-{}", "D".repeat(32));
        let openai_service_account = format!("sk-svcacct-{}", "E".repeat(32));
        let opaque_sk = format!("sk-{}", "F".repeat(32));
        let google = format!("AIza{}", "d".repeat(35));
        let high_entropy = high_entropy_fixture();
        let aws = aws_access_key_fixture();
        let jwt = ["eyJhbGciOiJub25lIn0", "eyJzdWIiOiJ0ZXN0In0", "c2lnbmF0dXJl"].join(".");
        let private_key = format!(
            "{}{}{}",
            pem_boundary_fixture("BEGIN", "OPENSSH PRIVATE KEY"),
            "A".repeat(48),
            pem_boundary_fixture("END", "OPENSSH PRIVATE KEY")
        );
        let fixture = format!(
            "{github}\n{fine_grained_github}\n{gitlab}\n{openai_project}\n{openai_service_account}\n{opaque_sk}\n{aws}\n{google}\n{jwt}\n{private_key}\nAPI_KEY={high_entropy}"
        );

        let spans = secret_spans(&fixture);

        assert_eq!(spans.len(), 11);
        let (redacted, count) = redact_text(&fixture);
        assert_eq!(count, 11);
        assert!(!contains_secret(&redacted));
        assert_eq!(redacted.matches(REDACTION_MARKER).count(), 11);
        assert!(!redacted.contains("END OPENSSH PRIVATE KEY"));
        assert!(!contains_secret(&quoted_pem_header_fixture()));
    }

    #[test]
    fn traditional_encrypted_rsa_pem_is_redacted_without_a_header_only_match() {
        let encrypted_key = format!(
            "{}\n\
             Proc-Type: 4,ENCRYPTED\n\
             DEK-Info: AES-256-CBC,0123456789ABCDEF0123456789ABCDEF\n\n\
             {}\n\
             {}",
            pem_boundary_fixture("BEGIN", "RSA PRIVATE KEY"),
            "A".repeat(64),
            pem_boundary_fixture("END", "RSA PRIVATE KEY")
        );

        let (redacted, count) = redact_text(&encrypted_key);

        assert_eq!(count, 1);
        assert_eq!(redacted, REDACTION_MARKER);
        assert!(!redacted.contains("Proc-Type"));
        assert!(!redacted.contains("DEK-Info"));
        assert!(!contains_secret(&quoted_pem_header_fixture()));
    }

    #[test]
    fn malformed_repeated_pem_headers_have_linear_cancellation_poll_count() {
        const HEADER_COUNT: usize = 1_024;
        let text =
            format!("{}\n", pem_boundary_fixture("BEGIN", "PRIVATE KEY")).repeat(HEADER_COUNT);
        let checks = std::cell::Cell::new(0_usize);
        let mut spans = Vec::new();

        let result = add_private_key_blocks(text.as_bytes(), &mut spans, &mut || {
            checks.set(checks.get() + 1);
            false
        });

        assert_eq!(result, Some(()));
        assert!(spans.is_empty());
        assert!(
            checks.get() <= HEADER_COUNT * 6 + 128,
            "scanner made {} cancellation checks for {HEADER_COUNT} malformed headers",
            checks.get()
        );
    }

    #[test]
    fn repeated_token_like_prefixes_are_scanned_as_single_runs() {
        let jwt_prefixes = "-eyJ".repeat(2_048);
        let opaque_prefixes = format!("-ghp_{}", "A".repeat(20)).repeat(2_048);
        let fixture = format!("{jwt_prefixes}{opaque_prefixes}");

        let spans = secret_spans(&fixture);

        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start, jwt_prefixes.len() + 1);
        assert_eq!(spans[0].end, fixture.len());

        let repeated_assignments = format!("api_key={}", high_entropy_fixture()).repeat(2_048);
        let spans = secret_spans(&repeated_assignments);
        assert_eq!(spans.len(), 1);
        assert!(!contains_secret(&redact_text(&repeated_assignments).0));
    }

    #[test]
    fn document_scan_observes_cancellation_inside_large_fields() {
        let mut document = document(&"x".repeat(100_000));
        let checks = std::cell::Cell::new(0_usize);

        let report = redact_document_with_cancellation(&mut document, || {
            checks.set(checks.get() + 1);
            checks.get() > 20
        });

        assert!(report.is_none());
        assert!(checks.get() > 20);
    }

    #[test]
    fn base64url_segment_scan_checks_cancellation_inside_an_unbroken_run() {
        let bytes = vec![b'A'; 64 * 1024];
        let checks = std::cell::Cell::new(0_usize);

        let result = consume_base64url_cancellable(&bytes, 0, &mut || {
            checks.set(checks.get() + 1);
            checks.get() >= 3
        });

        assert!(result.is_none());
        assert_eq!(checks.get(), 3);
    }

    #[test]
    fn redaction_span_loop_checks_progress_at_odd_offsets() {
        let text = "x".repeat(4_096);
        let spans = (0..1_024)
            .map(|index| {
                let start = 1 + index * 2;
                start..start + 1
            })
            .collect::<Vec<_>>();
        assert!(spans.iter().all(|span| span.start & 1 == 1));
        let checks = std::cell::Cell::new(0_usize);

        let redacted = redact_spans_with_cancellation(&text, &spans, &mut || {
            checks.set(checks.get() + 1);
            checks.get() > 1
        });

        assert!(redacted.is_none());
        assert_eq!(checks.get(), 2);
    }

    #[test]
    fn many_secret_metadata_keys_are_preserved_with_linear_suffix_progress() {
        let mut values = serde_json::Map::new();
        for index in 0..2_048_i64 {
            values.insert(format!("ghp_{index:020}"), serde_json::json!(index));
        }
        let mut document = document("ordinary note");
        document.metadata = serde_json::Value::Object(values);

        let report = redact_document(&mut document);

        assert_eq!(report.findings, 2_048);
        let metadata = document.metadata.as_object().expect("metadata object");
        assert_eq!(metadata.len(), 2_048);
        assert!(metadata.contains_key(REDACTION_MARKER));
        assert!(metadata.contains_key(&format!("{REDACTION_MARKER}_2048")));
        let mut imported = metadata
            .values()
            .map(|value| value.as_i64().expect("preserved metadata value"))
            .collect::<Vec<_>>();
        imported.sort_unstable();
        assert_eq!(imported, (0..2_048_i64).collect::<Vec<_>>());
    }

    #[test]
    fn redacts_document_text_metadata_and_uri_but_never_mutates_identity() {
        let github = format!("ghp_{}", "Z".repeat(36));
        let token = aws_access_key_fixture();
        let high_entropy = high_entropy_fixture();
        let mut safe = document(&format!("notes contain {token}"));
        safe.title = format!("{github} title");
        safe.uri = Some(format!("https://example.test/resource?token={token}"));
        safe.metadata = serde_json::json!({
            "provider": {"access_token": token},
            "description": github,
            "api_key": high_entropy,
            "api_key_env": "CORTANA_GITHUB_API_TOKEN",
        });

        let report = redact_document(&mut safe);

        assert_eq!(report.findings, 6);
        assert!(!report.unsafe_identity);
        assert!(!contains_secret(&safe.content));
        assert!(!contains_secret(&safe.title));
        assert!(!contains_secret(safe.uri.as_deref().unwrap_or_default()));
        assert!(!contains_secret(&safe.metadata.to_string()));
        assert_eq!(safe.metadata["api_key"], REDACTION_MARKER);
        assert_eq!(safe.metadata["api_key_env"], "CORTANA_GITHUB_API_TOKEN");

        let mut identity = document("ordinary note");
        identity.source_id = github;
        let report = redact_document(&mut identity);
        assert!(report.unsafe_identity);
        assert_eq!(identity.source_id, report_identity_fixture());

        let mut acl_identity = document("ordinary note");
        acl_identity.acl.push(report_identity_fixture());
        let report = redact_document(&mut acl_identity);
        assert!(report.unsafe_identity);
        assert_eq!(acl_identity.acl, vec![report_identity_fixture()]);
    }

    fn report_identity_fixture() -> String {
        format!("ghp_{}", "Z".repeat(36))
    }

    #[test]
    fn high_entropy_assignment_requires_a_secret_shaped_key_and_value() {
        assert!(contains_secret(&format!(
            "API_KEY={}",
            high_entropy_fixture()
        )));
        assert!(!contains_secret("sk-ordinary-short"));
        assert!(contains_secret(&format!("sk-{}", "Q".repeat(32))));
        assert!(!contains_secret("TOKEN_ENV=CORTANA_SHARED_AGENT_TOKEN"));
        assert!(!contains_secret(
            "CLIENT_SECRET_ENV_VAR=CORTANA_OAUTH_CLIENT_SECRET"
        ));
        assert!(!contains_secret("API_KEY=ordinary-value"));
        assert!(!contains_secret(&format!(
            "NOTES={}",
            high_entropy_fixture()
        )));
    }
}
