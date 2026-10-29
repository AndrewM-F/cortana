//! Line-delimited JSON bridge between a non-Tauri desktop host and the
//! shared desktop logic.
//!
//! The host writes one request per line on the bridge's stdin:
//!
//! ```json
//! {"id": 1, "command": "desktop_settings_get", "args": {}}
//! ```
//!
//! and reads exactly one reply line per request on stdout:
//!
//! ```json
//! {"id": 1, "ok": true, "value": {}}
//! {"id": 1, "ok": false, "error": "readable message"}
//! ```
//!
//! Command names and argument names match the Tauri commands, so the renderer
//! calls both shells with the same `invokeDesktop(command, args)`. Requests
//! are processed in order. A request line larger than [`MAX_REQUEST_BYTES`] is
//! discarded and answered with an error (with `id: null`, since the id cannot
//! be trusted), and a reply larger than [`MAX_RESPONSE_BYTES`] is replaced by
//! an error. stdout carries only protocol lines; diagnostics go to stderr.
//! The bridge exits when stdin closes, so it never outlives its host.

use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};

use crate::{info, settings};

/// Largest accepted request line, excluding the newline.
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Largest reply line the bridge will write, excluding the newline.
pub const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Largest JavaScript-safe integer; request ids above it are rejected so the
/// host can round-trip them as numbers.
const MAX_REQUEST_ID: u64 = (1 << 53) - 1;
const MAX_COMMAND_LENGTH: usize = 128;

/// Commands this bridge implements, in the order they were migrated.
pub const COMMANDS: &[&str] = &[
    "desktop_info",
    "desktop_settings_get",
    "desktop_settings_save",
];

/// What the host tells the bridge at spawn time.
#[derive(Debug, Clone)]
pub struct BridgeContext {
    /// Release version of the host shell, reported by `desktop_info`.
    pub desktop_version: String,
    /// Cortana config file the settings commands read and write.
    pub config_path: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: u64,
    command: String,
    #[serde(default)]
    args: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArgs {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsSaveArgs {
    update: settings::SettingsUpdate,
}

/// Run one command. Errors are the same user-facing strings the Tauri
/// commands return.
pub fn dispatch(
    context: &BridgeContext,
    command: &str,
    args: Map<String, Value>,
) -> Result<Value, String> {
    match command {
        "desktop_info" => {
            let NoArgs {} = parse_args(command, args)?;
            // Start-at-login registration belongs to the host shell and is not
            // migrated yet; until it is, the Electrobun shell is never registered.
            to_value(info::desktop_info(context.desktop_version.clone(), false))
        }
        "desktop_settings_get" => {
            let NoArgs {} = parse_args(command, args)?;
            to_value(settings::load_at(&context.config_path)?)
        }
        "desktop_settings_save" => {
            let SettingsSaveArgs { update } = parse_args(command, args)?;
            to_value(settings::save_at(&context.config_path, update)?)
        }
        _ => Err(format!(
            "unknown desktop bridge command: {}",
            printable(command)
        )),
    }
}

fn parse_args<T: DeserializeOwned>(command: &str, args: Map<String, Value>) -> Result<T, String> {
    serde_json::from_value(Value::Object(args))
        .map_err(|error| format!("invalid arguments for {command}: {error}"))
}

fn to_value(value: impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| format!("encode desktop bridge reply: {error}"))
}

fn printable(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_COMMAND_LENGTH)
        .collect()
}

/// Answer one request line with one reply value.
pub fn handle_line(context: &BridgeContext, line: &[u8]) -> Value {
    let request = match serde_json::from_slice::<Request>(line) {
        Ok(request) => request,
        Err(error) => {
            // Echo a well-formed id so the host can fail the right call.
            let id = serde_json::from_slice::<Value>(line)
                .ok()
                .and_then(|value| value.get("id").and_then(Value::as_u64))
                .filter(|id| *id <= MAX_REQUEST_ID);
            return failure(id, format!("invalid desktop bridge request: {error}"));
        }
    };
    if request.id > MAX_REQUEST_ID {
        return failure(None, "desktop bridge request id is out of range".into());
    }
    if request.command.is_empty() || request.command.len() > MAX_COMMAND_LENGTH {
        return failure(Some(request.id), "invalid desktop bridge command".into());
    }
    match dispatch(context, &request.command, request.args.unwrap_or_default()) {
        Ok(value) => json!({ "id": request.id, "ok": true, "value": value }),
        Err(error) => failure(Some(request.id), error),
    }
}

fn failure(id: Option<u64>, error: String) -> Value {
    json!({ "id": id, "ok": false, "error": error })
}

/// Serve requests until `reader` reaches end of input.
pub fn serve<R: BufRead, W: Write>(
    context: &BridgeContext,
    mut reader: R,
    mut writer: W,
) -> io::Result<()> {
    loop {
        let reply = match read_frame(&mut reader, MAX_REQUEST_BYTES)? {
            Frame::Eof => return Ok(()),
            Frame::Oversized => failure(
                None,
                format!("desktop bridge request exceeded {MAX_REQUEST_BYTES} bytes"),
            ),
            Frame::Line(line) => {
                let line = line.strip_suffix(b"\r").unwrap_or(&line);
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                handle_line(context, line)
            }
        };
        write_reply(&mut writer, &reply)?;
    }
}

fn write_reply<W: Write>(writer: &mut W, reply: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(reply).map_err(io::Error::other)?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        let id = reply.get("id").and_then(Value::as_u64);
        bytes = serde_json::to_vec(&failure(
            id,
            format!("desktop bridge reply exceeded {MAX_RESPONSE_BYTES} bytes"),
        ))
        .map_err(io::Error::other)?;
    }
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

#[derive(Debug, PartialEq, Eq)]
enum Frame {
    Line(Vec<u8>),
    Oversized,
    Eof,
}

/// Read one newline-terminated frame without buffering more than `maximum`
/// bytes; an oversized frame is consumed through its newline and discarded.
fn read_frame<R: BufRead>(reader: &mut R, maximum: usize) -> io::Result<Frame> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if line.is_empty() {
                Frame::Eof
            } else {
                Frame::Line(line)
            });
        }
        let (chunk, newline) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (&available[..index], true),
            None => (available, false),
        };
        let consumed = chunk.len() + usize::from(newline);
        if line.len() + chunk.len() > maximum {
            reader.consume(consumed);
            if !newline {
                discard_through_newline(reader)?;
            }
            return Ok(Frame::Oversized);
        }
        line.extend_from_slice(chunk);
        reader.consume(consumed);
        if newline {
            return Ok(Frame::Line(line));
        }
    }
}

fn discard_through_newline<R: BufRead>(reader: &mut R) -> io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => {
                reader.consume(index + 1);
                return Ok(());
            }
            None => {
                let length = available.len();
                reader.consume(length);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use super::*;

    fn context(directory: &tempfile::TempDir) -> BridgeContext {
        BridgeContext {
            desktop_version: "9.8.7".into(),
            config_path: directory.path().join("cortana/config.toml"),
        }
    }

    fn run(context: &BridgeContext, input: &[u8]) -> Vec<Value> {
        let mut output = Vec::new();
        serve(context, Cursor::new(input.to_vec()), &mut output).expect("serve");
        output
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_slice(line).expect("reply is JSON"))
            .collect()
    }

    #[test]
    fn desktop_info_round_trips_with_the_host_version() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":7,\"command\":\"desktop_info\",\"args\":{}}\n",
        );
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0]["id"], 7);
        assert_eq!(replies[0]["ok"], true);
        assert_eq!(replies[0]["value"]["desktop_version"], "9.8.7");
        assert_eq!(replies[0]["value"]["backend_origin"], info::BACKEND_ORIGIN);
        assert_eq!(replies[0]["value"]["autostart_enabled"], false);
    }

    #[test]
    fn settings_get_then_save_round_trips_through_the_config_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = context(&directory);
        let first = run(
            &context,
            b"{\"id\":1,\"command\":\"desktop_settings_get\"}\n",
        );
        assert_eq!(first[0]["ok"], true, "{}", first[0]);
        let snapshot = &first[0]["value"];
        assert_eq!(snapshot["needs_setup"], true);
        assert_eq!(
            snapshot["config_path"],
            context.config_path.display().to_string()
        );

        // Save the defaults back with one changed runtime value, exactly as
        // the renderer builds an update from a snapshot.
        let mut update = Map::new();
        for key in [
            "workspaces",
            "sources",
            "auth_principals",
            "embedding",
            "query",
            "memory",
            "ingestion",
            "runtime",
        ] {
            update.insert(key.into(), snapshot[key].clone());
        }
        let request = json!({
            "id": 2,
            "command": "desktop_settings_save",
            "args": { "update": update },
        });
        let mut line = serde_json::to_vec(&request).expect("encode");
        line.push(b'\n');
        let saved = run(&context, &line);
        assert_eq!(saved[0]["id"], 2);
        assert_eq!(saved[0]["ok"], true, "{}", saved[0]);
        assert!(context.config_path.is_file(), "save writes the config file");

        let reloaded = run(
            &context,
            b"{\"id\":3,\"command\":\"desktop_settings_get\"}\n",
        );
        assert_eq!(reloaded[0]["value"]["workspaces"], snapshot["workspaces"]);
        assert_eq!(
            reloaded[0]["value"]["runtime"],
            saved[0]["value"]["runtime"]
        );
    }

    #[test]
    fn settings_errors_are_returned_as_readable_failures() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":4,\"command\":\"desktop_settings_save\",\"args\":{\"update\":{}}}\n",
        );
        assert_eq!(replies[0]["id"], 4);
        assert_eq!(replies[0]["ok"], false);
        let error = replies[0]["error"].as_str().expect("error string");
        assert!(
            error.starts_with("invalid arguments for desktop_settings_save"),
            "{error}"
        );
    }

    #[test]
    fn unknown_commands_and_unexpected_arguments_are_rejected_per_request() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"{\"id\":1,\"command\":\"desktop_quit\"}\n{\"id\":2,\"command\":\"desktop_info\",\"args\":{\"extra\":1}}\n{\"id\":3,\"command\":\"desktop_info\"}\n",
        );
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["ok"], false);
        assert_eq!(
            replies[0]["error"],
            "unknown desktop bridge command: desktop_quit"
        );
        assert_eq!(replies[1]["id"], 2);
        assert_eq!(replies[1]["ok"], false);
        assert_eq!(replies[2]["ok"], true, "the bridge keeps serving");
    }

    #[test]
    fn malformed_requests_echo_a_valid_id_and_keep_serving() {
        let directory = tempfile::tempdir().expect("tempdir");
        let replies = run(
            &context(&directory),
            b"not json\n{\"id\":5}\n{\"id\":9007199254740992,\"command\":\"desktop_info\"}\n\n{\"id\":6,\"command\":\"desktop_info\"}",
        );
        assert_eq!(replies.len(), 4, "blank lines are skipped: {replies:?}");
        assert_eq!(replies[0]["id"], Value::Null);
        assert_eq!(replies[0]["ok"], false);
        assert_eq!(replies[1]["id"], 5);
        assert_eq!(replies[1]["ok"], false);
        assert_eq!(replies[2]["id"], Value::Null, "unsafe ids are not echoed");
        assert_eq!(
            replies[3]["id"], 6,
            "a final line without newline is served"
        );
        assert_eq!(replies[3]["ok"], true);
    }

    #[test]
    fn oversized_requests_are_discarded_through_their_newline() {
        let directory = tempfile::tempdir().expect("tempdir");
        let mut input = vec![b'x'; MAX_REQUEST_BYTES + 1];
        input.extend_from_slice(b"\n{\"id\":8,\"command\":\"desktop_info\"}\n");
        let replies = run(&context(&directory), &input);
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["id"], Value::Null);
        assert!(
            replies[0]["error"]
                .as_str()
                .is_some_and(|error| error.contains("exceeded"))
        );
        assert_eq!(replies[1]["id"], 8);
        assert_eq!(replies[1]["ok"], true);
    }

    #[test]
    fn frames_are_bounded_across_small_reader_buffers() {
        let input = b"abcd\nabcdefgh\nab\n".to_vec();
        let mut reader = BufReader::with_capacity(2, Cursor::new(input));
        assert_eq!(
            read_frame(&mut reader, 4).expect("frame"),
            Frame::Line(b"abcd".to_vec())
        );
        assert_eq!(read_frame(&mut reader, 4).expect("frame"), Frame::Oversized);
        assert_eq!(
            read_frame(&mut reader, 4).expect("frame"),
            Frame::Line(b"ab".to_vec())
        );
        assert_eq!(read_frame(&mut reader, 4).expect("frame"), Frame::Eof);
    }

    #[test]
    fn oversized_replies_become_errors() {
        let mut output = Vec::new();
        let reply = json!({ "id": 3, "ok": true, "value": "x".repeat(MAX_RESPONSE_BYTES) });
        write_reply(&mut output, &reply).expect("write");
        let written: Value = serde_json::from_slice(&output).expect("JSON");
        assert_eq!(written["id"], 3);
        assert_eq!(written["ok"], false);
        assert!(output.ends_with(b"\n"));
    }

    #[test]
    fn every_listed_command_dispatches() {
        let directory = tempfile::tempdir().expect("tempdir");
        let context = context(&directory);
        for command in COMMANDS {
            let result = dispatch(&context, command, Map::new());
            if let Err(error) = result {
                assert!(
                    !error.starts_with("unknown desktop bridge command"),
                    "{command}: {error}"
                );
            }
        }
    }
}
