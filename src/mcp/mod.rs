//! Built-in stdio JSON-RPC 2.0 MCP server and client configuration installer.

pub mod install;
mod tools;

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::error::Result;

const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const SUPPORTED_PROTOCOLS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const FALLBACK_PROTOCOL: &str = "2025-03-26";
const SERVER_INSTRUCTIONS: &str = "Use git_cause_analyze to trace a fix commit to its bug-introducing commit(s), git_cause_blame for line-level lineage, git_cause_check for diff risk, git_cause_history for accumulated links and hotspots, git_cause_notes for refs/notes/cause records, and git_cause_capabilities to inspect runtime support.";

/// Runtime configuration for [`run_stdio_server`].
#[derive(Clone, Debug)]
pub struct McpServeOptions {
    /// Default repository directory used when a tool call omits `repo`.
    pub default_repo: PathBuf,
    /// Enables `git_cause_verify` (disabled by default to avoid arbitrary shell execution).
    pub allow_exec: bool,
}

impl Default for McpServeOptions {
    fn default() -> Self {
        Self {
            default_repo: PathBuf::from("."),
            allow_exec: false,
        }
    }
}

/// Runs a synchronous newline-delimited JSON-RPC 2.0 MCP server until EOF.
///
/// # Errors
///
/// Returns I/O or serialization errors when reading requests or flushing responses fails.
pub fn run_stdio_server(
    input: &mut impl BufRead,
    output: &mut impl Write,
    opts: &McpServeOptions,
) -> Result<()> {
    loop {
        match read_bounded_line(input, MAX_LINE_BYTES)? {
            LineRead::Eof => break,
            LineRead::Oversize => {
                let resp = error_response(&Value::Null, -32600, "request line exceeds 4 MiB limit");
                write_json_line(output, &resp)?;
            }
            LineRead::Line(bytes) => {
                if bytes.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let response = match serde_json::from_slice::<Value>(&bytes) {
                    Ok(value) => handle_message(value, opts),
                    Err(err) => Some(error_response(
                        &Value::Null,
                        -32700,
                        &format!("Parse error: {err}"),
                    )),
                };
                if let Some(resp) = response {
                    write_json_line(output, &resp)?;
                }
            }
        }
    }
    Ok(())
}

enum LineRead {
    Eof,
    Oversize,
    Line(Vec<u8>),
}

fn read_bounded_line(input: &mut impl BufRead, max_bytes: usize) -> Result<LineRead> {
    let mut buf = Vec::new();
    let mut oversize = false;
    loop {
        let avail = input.fill_buf()?;
        if avail.is_empty() {
            if oversize {
                return Ok(LineRead::Oversize);
            }
            if buf.is_empty() {
                return Ok(LineRead::Eof);
            }
            return Ok(LineRead::Line(buf));
        }
        let newline_pos = avail.iter().position(|&b| b == b'\n');
        let chunk_len = newline_pos.map_or(avail.len(), |pos| pos + 1);
        let data_len = newline_pos.unwrap_or(avail.len());
        if !oversize {
            if buf.len().saturating_add(data_len) > max_bytes {
                buf.clear();
                oversize = true;
            } else if let Some(slice) = avail.get(..data_len) {
                buf.extend_from_slice(slice);
            }
        }
        input.consume(chunk_len);
        if newline_pos.is_some() {
            return Ok(if oversize {
                LineRead::Oversize
            } else {
                LineRead::Line(buf)
            });
        }
    }
}

fn handle_message(value: Value, opts: &McpServeOptions) -> Option<Value> {
    let Value::Object(obj) = value else {
        return Some(error_response(
            &Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };
    // JSON-RPC notifications omit "id" and must never produce a response frame.
    let raw_id = obj.get("id")?;
    let id = match raw_id {
        Value::Null | Value::Number(_) | Value::String(_) => raw_id.clone(),
        _ => {
            return Some(error_response(
                &Value::Null,
                -32600,
                "Invalid Request: id must be a string, number, or null",
            ));
        }
    };
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_response(
            &id,
            -32600,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(error_response(
            &id,
            -32600,
            "Invalid Request: missing string method",
        ));
    };
    let result = dispatch_method(method, obj.get("params"), opts);
    Some(match result {
        Ok(payload) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": payload,
        }),
        Err((code, message)) => error_response(&id, code, &message),
    })
}

fn dispatch_method(
    method: &str,
    params: Option<&Value>,
    opts: &McpServeOptions,
) -> std::result::Result<Value, (i32, String)> {
    match method {
        "initialize" => Ok(handle_initialize(params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::list_tools(opts.allow_exec) })),
        "tools/call" => tools::handle_tool_call(params, opts),
        _ => Err((-32601, format!("Method not found: {method}"))),
    }
}

fn handle_initialize(params: Option<&Value>) -> Value {
    let requested = params
        .and_then(Value::as_object)
        .and_then(|obj: &Map<String, Value>| obj.get("protocolVersion"))
        .and_then(Value::as_str);
    let negotiated = requested
        .filter(|ver| SUPPORTED_PROTOCOLS.contains(ver))
        .unwrap_or(FALLBACK_PROTOCOL);
    json!({
        "protocolVersion": negotiated,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": "git-cause",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": SERVER_INSTRUCTIONS
    })
}

fn error_response(id: &Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn write_json_line(output: &mut impl Write, value: &Value) -> Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    writeln!(output)?;
    output.flush()?;
    Ok(())
}
