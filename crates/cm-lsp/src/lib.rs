#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::Result;
use cm_polyglot::graph::PolyglotGraph;
use cm_protocol::{resolve_cm_home, DiagSeverity, DiagnosticItem};
use cm_rules::config::{load_effective_rules, RuleSpec};
use cm_rules::matcher::check_file;
use cm_timeline::checkpoints::create_checkpoint;
use serde_json::{json, Value};

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let stripped = uri.strip_prefix("file://")?;
    let decoded = percent_decode(stripped);
    // Windows URI `file:///C:/foo` or `file:///c:/foo` -> strip leading `/` before `C:`
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        return Some(PathBuf::from(&decoded[1..]));
    }
    Some(PathBuf::from(decoded))
}

pub fn path_to_uri(path: &Path) -> String {
    let norm = path.to_string_lossy().replace('\\', "/");
    if norm.starts_with('/') {
        format!("file://{norm}")
    } else {
        format!("file:///{norm}")
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            ) {
                out.push(((h * 16 + l) & 0xFF) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_lsp_frame<R: BufRead>(reader: &mut R) -> Result<Option<Value>> {
    let mut content_length: Option<usize> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            // Host closed stdin (EOF) -> exit immediately!
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:").or_else(|| trimmed.strip_prefix("content-length:")) {
            if let Ok(len) = rest.trim().parse::<usize>() {
                content_length = Some(len);
            }
        }
    }

    let len = content_length.unwrap_or(0);
    if len == 0 {
        return Ok(None);
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    let val: Value = serde_json::from_slice(&body)?;
    Ok(Some(val))
}

fn write_lsp_frame<W: Write>(writer: &mut W, msg: &Value) -> Result<()> {
    let body = serde_json::to_vec(msg)?;
    write!(writer, "Content-Length: {}\r\n\r\n", body.len())?;
    writer.write_all(&body)?;
    writer.flush()?;
    Ok(())
}

fn to_lsp_diagnostic(d: &DiagnosticItem) -> Value {
    let sev = match d.severity {
        DiagSeverity::Error => 1,
        DiagSeverity::Warning => 2,
        DiagSeverity::Info => 3,
    };
    let msg = match &d.suggest_fix {
        Some(fix) if !fix.is_empty() => format!("{} (Fix: {fix})", d.message),
        _ => d.message.clone(),
    };
    json!({
        "range": {
            "start": { "line": d.line.saturating_sub(1), "character": d.col.saturating_sub(1) },
            "end": { "line": d.end_line.saturating_sub(1), "character": d.end_col.max(d.col) }
        },
        "severity": sev,
        "source": "cm",
        "code": d.code,
        "message": msg
    })
}

/// Run the host-bound STDIO Language Server (`cm lsp`).
/// Exits immediately when stdin hits EOF or receives `exit` notification — zero ghost daemons!
pub fn serve_lsp<R: BufRead, W: Write>(reader: &mut R, writer: &mut W, cm_home_override: Option<&Path>) -> Result<()> {
    let cm_home = cm_home_override
        .map(Path::to_path_buf)
        .unwrap_or_else(resolve_cm_home);
    let mut ws_root: Option<PathBuf> = None;
    let mut graph: Option<PolyglotGraph> = None;
    let mut rules: Vec<RuleSpec> = load_effective_rules(&cm_home, None);
    let mut prev_broken_callers: HashMap<String, Vec<String>> = HashMap::new();
    let mut shutdown_requested = false;

    while let Some(msg) = read_lsp_frame(reader)? {
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => {
                let root_cand = params
                    .get("rootUri")
                    .and_then(Value::as_str)
                    .and_then(uri_to_path)
                    .or_else(|| {
                        params
                            .get("rootPath")
                            .and_then(Value::as_str)
                            .map(PathBuf::from)
                    });
                if let Some(r) = root_cand {
                    rules = load_effective_rules(&cm_home, Some(&r));
                    let mut g = PolyglotGraph::new(&r);
                    g.ensure_indexed(&r);
                    graph = Some(g);
                    ws_root = Some(r);
                }
                if let Some(req_id) = id {
                    write_lsp_frame(
                        writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": {
                                "capabilities": {
                                    "textDocumentSync": {
                                        "openClose": true,
                                        "change": 1,
                                        "save": { "includeText": true }
                                    }
                                },
                                "serverInfo": {
                                    "name": "cm-lsp",
                                    "version": "3.1.0"
                                }
                            }
                        }),
                    )?;
                }
            }
            "shutdown" => {
                shutdown_requested = true;
                if let Some(req_id) = id {
                    write_lsp_frame(
                        writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "result": Value::Null
                        }),
                    )?;
                }
            }
            "exit" => {
                break;
            }
            "textDocument/didOpen" | "textDocument/didChange" | "textDocument/didSave" => {
                if shutdown_requested {
                    continue;
                }
                let doc_uri = if method == "textDocument/didOpen" {
                    params.pointer("/textDocument/uri").and_then(Value::as_str)
                } else {
                    params.pointer("/textDocument/uri").and_then(Value::as_str)
                };
                let Some(uri_str) = doc_uri else {
                    continue;
                };
                let Some(file_path) = uri_to_path(uri_str) else {
                    continue;
                };

                let text_opt = if method == "textDocument/didOpen" {
                    params
                        .pointer("/textDocument/text")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                } else if method == "textDocument/didChange" {
                    params
                        .pointer("/contentChanges/0/text")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                } else {
                    params
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .or_else(|| std::fs::read_to_string(&file_path).ok())
                };
                let Some(text) = text_opt else {
                    continue;
                };

                // Reload rules if user edited `.cm/rules.toml`
                if file_path.ends_with("rules.toml") {
                    rules = load_effective_rules(&cm_home, ws_root.as_deref());
                }

                // Auto-record reversible git checkpoint on save
                if method == "textDocument/didSave" {
                    if let Some(root) = &ws_root {
                        let _ = create_checkpoint(root, "lsp", "didSave");
                    }
                }

                let rel_path = ws_root
                    .as_ref()
                    .and_then(|r| file_path.strip_prefix(r).ok())
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|| file_path.to_string_lossy().replace('\\', "/"));

                let mut file_diags: Vec<Value> = check_file(&file_path, &rel_path, &text, &rules)
                    .iter()
                    .map(to_lsp_diagnostic)
                    .collect();

                if let (Some(root), Some(g)) = (&ws_root, graph.as_mut()) {
                    let breaks = g.update_file_and_check_callers(root, &rel_path, &text);

                    // Clear any previously flagged caller files that are now fixed!
                    let old_callers = prev_broken_callers.remove(&rel_path).unwrap_or_default();
                    let mut new_caller_map: HashMap<String, Vec<Value>> = HashMap::new();

                    if !breaks.is_empty() {
                        let summary_locs: Vec<String> = breaks
                            .iter()
                            .take(4)
                            .map(|b| format!("{}:{}", b.caller_file, b.caller_line))
                            .collect();
                        file_diags.push(json!({
                            "range": {
                                "start": { "line": 0, "character": 0 },
                                "end": { "line": 0, "character": 12 }
                            },
                            "severity": 2,
                            "source": "cm",
                            "code": "caller-signature-break",
                            "message": format!(
                                "Signature change breaks {} imported caller(s): {}",
                                breaks.len(),
                                summary_locs.join(", ")
                            )
                        }));

                        for b in &breaks {
                            new_caller_map
                                .entry(b.caller_file.clone())
                                .or_default()
                                .push(json!({
                                    "range": {
                                        "start": { "line": b.caller_line.saturating_sub(1), "character": b.caller_col.saturating_sub(1) },
                                        "end": { "line": b.caller_line.saturating_sub(1), "character": b.caller_col + 12 }
                                    },
                                    "severity": 1,
                                    "source": "cm",
                                    "code": "imported-signature-mismatch",
                                    "message": b.reason
                                }));
                        }
                    }

                    for old_c in old_callers {
                        if !new_caller_map.contains_key(&old_c) {
                            let c_uri = path_to_uri(&root.join(&old_c));
                            write_lsp_frame(
                                writer,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "method": "textDocument/publishDiagnostics",
                                    "params": { "uri": c_uri, "diagnostics": [] }
                                }),
                            )?;
                        }
                    }

                    let mut active_callers = Vec::new();
                    for (c_rel, c_diags) in new_caller_map {
                        let c_uri = path_to_uri(&root.join(&c_rel));
                        write_lsp_frame(
                            writer,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "textDocument/publishDiagnostics",
                                "params": { "uri": c_uri, "diagnostics": c_diags }
                            }),
                        )?;
                        active_callers.push(c_rel);
                    }
                    if !active_callers.is_empty() {
                        prev_broken_callers.insert(rel_path, active_callers);
                    }
                }

                write_lsp_frame(
                    writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": uri_str,
                            "diagnostics": file_diags
                        }
                    }),
                )?;
            }
            _ => {
                // Unknown request expecting a response
                if let Some(req_id) = id {
                    write_lsp_frame(
                        writer,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": req_id,
                            "error": { "code": -32601, "message": "Method not supported" }
                        }),
                    )?;
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{BufReader, Cursor};

    use serde_json::{json, Value};
    use tempfile::TempDir;

    use super::{path_to_uri, serve_lsp};

    fn frame(v: &Value) -> Vec<u8> {
        let s = serde_json::to_string(v).unwrap();
        format!("Content-Length: {}\r\n\r\n{}", s.len(), s).into_bytes()
    }

    #[test]
    fn lsp_publishes_cross_file_caller_diagnostics_and_exits_cleanly_on_eof() {
        let ws = TempDir::new().unwrap();
        let cm_home = TempDir::new().unwrap();
        let root = ws.path();

        std::fs::write(root.join("lib.ts"), "export function calc(a: number) { return a; }\n").unwrap();
        std::fs::write(
            root.join("app.ts"),
            "import { calc } from './lib';\nexport const x = calc(1);\n",
        )
        .unwrap();

        let root_uri = path_to_uri(root);
        let lib_uri = path_to_uri(&root.join("lib.ts"));

        let mut input = Vec::new();
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "rootUri": root_uri }
        })));
        input.extend(frame(&json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didSave",
            "params": {
                "textDocument": { "uri": lib_uri },
                "text": "export function calc(a: number, b: number) { return a + b; }\n"
            }
        })));
        // No `exit` sent — EOF must terminate `serve_lsp` cleanly!

        let mut reader = BufReader::new(Cursor::new(input));
        let mut output = Vec::new();
        serve_lsp(&mut reader, &mut output, Some(cm_home.path())).unwrap();

        let out_str = String::from_utf8(output).unwrap();
        assert!(out_str.contains("imported-signature-mismatch"));
        assert!(out_str.contains("app.ts"));
    }
}
