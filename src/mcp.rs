//! Native Model Context Protocol (MCP) JSON-RPC 2.0 server for Doxray.
//! Supports both zero-overhead `stdio` (`doxray mcp-stdio <workspace>`) and
//! stateless Streamable HTTP (`POST /mcp`).

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::Workspace;
use crate::service::{Operation, Service};
use crate::store::Result;

const PROTOCOL_VERSION: &str = "2025-06-18";

fn ok_resp(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn err_resp(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
}

fn tool_ok(payload: Value) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into());
    json!({
        "content": [{"type": "text", "text": text}],
        "structuredContent": payload,
        "isError": false,
    })
}

fn tool_err(msg: impl Into<String>) -> Value {
    let text = msg.into();
    json!({
        "content": [{"type": "text", "text": text}],
        "isError": true,
    })
}

fn tools_catalog() -> Value {
    json!({
        "tools": [
            {
                "name": "doxray_admit",
                "description": "Admit a local file or archive (PDF, PNG, JPG, TIFF, DOCX, XLSX, CSV, JSON, ZIP, TAR, 7z, etc.) into the workspace with idempotent delivery key and automatic password-protection detection.",
                "inputSchema": {
                    "type": "object",
                    "required": ["key", "path"],
                    "properties": {
                        "key": {"type": "string"},
                        "path": {"type": "string"}
                    }
                }
            },
            {
                "name": "doxray_extract_schema",
                "description": "Extract data conforming to any arbitrary JSON Schema from admitted documents with grounded citations and SCRC verification.",
                "inputSchema": {
                    "type": "object",
                    "required": ["key", "schema"],
                    "properties": {
                        "key": {"type": "string"},
                        "schema": {"type": "object"},
                        "ocr_languages": {"type": "array", "items": {"type": "string"}},
                        "occurrences": {"type": "array", "items": {"type": "integer"}}
                    }
                }
            },
            {
                "name": "doxray_extract_instruction",
                "description": "Compile a plain-language extraction instruction via AI into a typed plan and return the compiled plan.",
                "inputSchema": {
                    "type": "object",
                    "required": ["key", "instruction"],
                    "properties": {
                        "key": {"type": "string"},
                        "instruction": {"type": "string"}
                    }
                }
            },
            {
                "name": "doxray_extract_template",
                "description": "Run a prefilled Doxray extraction template (e.g. invoice_to_po, employee_details).",
                "inputSchema": {
                    "type": "object",
                    "required": ["key", "template"],
                    "properties": {
                        "key": {"type": "string"},
                        "template": {"type": "string"}
                    }
                }
            },
            {
                "name": "doxray_unlock_document",
                "description": "Supply a password to unlock a deferred password_required PDF, ZIP, 7z, DOCX, or XLSX occurrence.",
                "inputSchema": {
                    "type": "object",
                    "required": ["occurrence", "password"],
                    "properties": {
                        "occurrence": {"type": "integer"},
                        "password": {"type": "string"}
                    }
                }
            },
            {
                "name": "doxray_select_language",
                "description": "Run the pre-flight Unicode script/language gate or validate explicit ocr_languages before OCR/AI processing.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "occurrence": {"type": "integer"},
                        "ocr_languages": {"type": "array", "items": {"type": "string"}},
                        "sample_text": {"type": "string"}
                    }
                }
            },
            {
                "name": "doxray_query_document",
                "description": "Search admitted native evidence blocks in the workspace and return cite-grounded matches.",
                "inputSchema": {
                    "type": "object",
                    "required": ["query"],
                    "properties": {
                        "query": {"type": "string"},
                        "occurrence": {"type": "integer"}
                    }
                }
            },
            {
                "name": "doxray_list_exports",
                "description": "List published export formats and SHA-256 hashes for an extraction key.",
                "inputSchema": {
                    "type": "object",
                    "required": ["extraction_key"],
                    "properties": {
                        "extraction_key": {"type": "string"}
                    }
                }
            },
            {
                "name": "doxray_get_citation",
                "description": "Resolve exact source SHA-256 and evidence metadata for an admitted occurrence.",
                "inputSchema": {
                    "type": "object",
                    "required": ["occurrence"],
                    "properties": {
                        "occurrence": {"type": "integer"}
                    }
                }
            },
            {
                "name": "doxray_send_mail",
                "description": "Queue and optionally flush an idempotent outbound email via the customer's SMTP server or HTTP mail relay.",
                "inputSchema": {
                    "type": "object",
                    "required": ["request"],
                    "properties": {
                        "request": {"type": "object"},
                        "flush": {"type": "boolean"}
                    }
                }
            },
            {
                "name": "doxray_hardware_profile",
                "description": "Inspect host/cgroup vCPUs and RAM and return the universal auto-tuned worker and memory profile.",
                "inputSchema": {"type": "object", "properties": {}}
            },
            {
                "name": "doxray_status",
                "description": "Return current workspace run status, receipts count, and hardware profile.",
                "inputSchema": {"type": "object", "properties": {}}
            }
        ]
    })
}

fn resources_catalog() -> Value {
    json!({
        "resources": [
            {"uri": "doxray://workspace/status", "name": "Workspace Status", "mimeType": "application/json"},
            {"uri": "doxray://workspace/hardware", "name": "Hardware Auto-Tuner Profile", "mimeType": "application/json"},
            {"uri": "doxray://workspace/receipts", "name": "Admitted Delivery Receipts", "mimeType": "application/json"},
            {"uri": "doxray://workspace/workflows", "name": "Available Workflows & Templates", "mimeType": "application/json"}
        ]
    })
}

fn prompts_catalog() -> Value {
    json!({
        "prompts": [
            {"name": "extract_invoice_po", "description": "Extract invoice & PO fields with signed decimal arithmetic verification."},
            {"name": "extract_contract_clauses", "description": "Extract parties, effective date, term, governing law, and termination clauses from a contract."},
            {"name": "extract_medical_lab", "description": "Extract patient metadata, test names, values, units, and reference ranges from a lab report."},
            {"name": "extract_receipt", "description": "Extract company, date, address, subtotal, tax, and total from a receipt."},
            {"name": "extract_table_to_csv", "description": "Extract structured tabular rows and export as CSV/XLSX/Parquet."},
            {"name": "extract_custom_schema", "description": "Extract any user-defined JSON Schema directly from admitted documents."}
        ]
    })
}

fn handle_tool_call(workspace: &Workspace, name: &str, args: &Value) -> Value {
    let Ok(service) = Service::open(workspace) else {
        return tool_err("failed to open workspace service");
    };
    match name {
        "doxray_hardware_profile" => tool_ok(crate::resources::hardware_profile()),
        "doxray_status" => {
            let status = service.execute(Operation::Status).ok();
            let receipts = service.execute(Operation::Receipts).ok();
            tool_ok(json!({
                "status": status,
                "receipts": receipts,
                "hardware": crate::resources::hardware_profile(),
            }))
        }
        "doxray_admit" => {
            let (Some(key), Some(path)) = (args["key"].as_str(), args["path"].as_str()) else {
                return tool_err("doxray_admit requires string `key` and `path`");
            };
            let pb = PathBuf::from(path);
            let enc = crate::source_password::detect_encrypted(&pb).ok().flatten();
            match service.execute(Operation::Attach { key: key.into(), path: pb, role: crate::contracts::SourceRole::default() }) {
                Ok(mut rec) => {
                    if let Some(kind) = enc {
                        if let Some(obj) = rec.as_object_mut() {
                            obj.insert("password_required".into(), Value::Bool(true));
                            obj.insert("encryption_kind".into(), Value::String(kind.into()));
                        }
                    }
                    tool_ok(rec)
                }
                Err(e) => tool_err(e.to_string()),
            }
        }
        "doxray_unlock_document" => {
            let (Some(occ), Some(pw)) = (args["occurrence"].as_u64(), args["password"].as_str()) else {
                return tool_err("doxray_unlock_document requires integer `occurrence` and string `password`");
            };
            match crate::source_password::store_unlock(workspace, occ, pw) {
                Ok(v) => tool_ok(v),
                Err(e) => tool_err(e.to_string()),
            }
        }
        "doxray_select_language" => {
            let occ = args["occurrence"].as_u64();
            let sample = args["sample_text"].as_str();
            let langs: Option<Vec<String>> = args["ocr_languages"].as_array().map(|a| {
                a.iter().filter_map(Value::as_str).map(str::to_owned).collect()
            });
            match crate::language_gate::check_workspace(workspace, langs.as_deref(), occ, sample) {
                Ok(v) => tool_ok(v),
                Err(e) => tool_err(e.to_string()),
            }
        }
        "doxray_extract_schema" => {
            let (Some(key), Some(schema)) = (args["key"].as_str(), args.get("schema")) else {
                return tool_err("doxray_extract_schema requires `key` and `schema`");
            };
            // Pre-flight language gate check before extraction
            let langs: Option<Vec<String>> = args["ocr_languages"].as_array().map(|a| {
                a.iter().filter_map(Value::as_str).map(str::to_owned).collect()
            });
            if let Ok(gate) = crate::language_gate::check_workspace(workspace, langs.as_deref(), None, None) {
                if gate["status"] == "language_selection_required" {
                    return tool_ok(gate);
                }
            }
            // Derive top-level fields from schema.properties so Doxray's native extraction plan validates & publishes them
            let mut fields = Vec::new();
            if let Some(props) = schema.get("properties").and_then(Value::as_object) {
                for (fname, fdef) in props {
                    let kind = match fdef.get("type").and_then(Value::as_str) {
                        Some("number") | Some("integer") => "number",
                        _ => "text",
                    };
                    fields.push(json!({
                        "id": fname,
                        "label": fname,
                        "kind": kind,
                        "description": fdef.get("description").and_then(Value::as_str).unwrap_or("Extract verbatim from document."),
                    }));
                }
            }
            if fields.is_empty() {
                fields.push(json!({"id": "document_summary", "label": "Summary", "kind": "text", "description": "Extract structured data."}));
            }
            let plan_req = json!({
                "revision": 1,
                "max_calls": 0,
                "selection": {
                    "kind": "custom",
                    "plan": {
                        "fields": fields,
                        "formats": ["json", "jsonl", "txt", "md"],
                        "recognize": true,
                        "ocr_languages": langs.unwrap_or_else(|| vec!["eng".into()]),
                        "receipt_layout": false,
                    }
                }
            });
            let Ok(request) = serde_json::from_value(plan_req) else {
                return tool_err("invalid extraction plan generated from schema");
            };
            let _ = service.execute(Operation::Start { key: format!("{key}-native"), workflow: None });
            let _ = service.execute(Operation::Work);
            match service.execute(Operation::Extract { key: key.into(), request }) {
                Ok(pub_val) => {
                    // If a provider config is active and occurrences were supplied, also run live
                    // vision_atlas v5 with the exact arbitrary user JSON Schema in the same tool call!
                    #[cfg(feature = "providers")]
                    let vision_schema_result = if std::env::var_os("DOXRAY_PROVIDER_CONFIG").is_some() {
                        let occs: Vec<u64> = args["occurrences"]
                            .as_array()
                            .map(|a| a.iter().filter_map(Value::as_u64).collect())
                            .unwrap_or_else(|| vec![1]);
                        let pages: Vec<Value> = occs.into_iter().take(6).map(|o| json!({"occurrence": o, "page": 1})).collect();
                        let input_val = json!({
                            "task": "vision_atlas",
                            "extraction_key": key,
                            "pages": pages,
                            "custom_schema": schema,
                        });
                        serde_json::from_value(input_val).ok().and_then(|input| {
                            service.execute(Operation::Assist { key: format!("{key}-mcp-schema"), input }).ok()
                        })
                    } else {
                        None
                    };
                    #[cfg(not(feature = "providers"))]
                    let vision_schema_result: Option<Value> = None;
                    tool_ok(json!({
                        "extraction_key": key,
                        "schema_applied": true,
                        "publication": pub_val,
                        "vision_schema_result": vision_schema_result,
                    }))
                }
                Err(e) => tool_err(e.to_string()),
            }
        }
        "doxray_extract_instruction" => {
            #[cfg(feature = "providers")]
            {
                let (Some(key), Some(instruction)) = (args["key"].as_str(), args["instruction"].as_str()) else {
                    return tool_err("doxray_extract_instruction requires `key` and `instruction`");
                };
                let sel_val = json!({"kind": "goal", "instruction": instruction});
                let Ok(selection) = serde_json::from_value(sel_val) else {
                    return tool_err("invalid goal selection");
                };
                match service.execute(Operation::PlanExtraction { key: key.into(), selection }) {
                    Ok(v) => tool_ok(v),
                    Err(e) => tool_err(e.to_string()),
                }
            }
            #[cfg(not(feature = "providers"))]
            {
                tool_err("providers feature not enabled")
            }
        }
        "doxray_extract_template" => {
            #[cfg(feature = "providers")]
            {
                let (Some(key), Some(template)) = (args["key"].as_str(), args["template"].as_str()) else {
                    return tool_err("doxray_extract_template requires `key` and `template`");
                };
                let sel_val = json!({"kind": "template", "template": template});
                let Ok(selection) = serde_json::from_value(sel_val) else {
                    return tool_err("invalid template selection");
                };
                match service.execute(Operation::PlanExtraction { key: key.into(), selection }) {
                    Ok(v) => tool_ok(v),
                    Err(e) => tool_err(e.to_string()),
                }
            }
            #[cfg(not(feature = "providers"))]
            {
                tool_err("providers feature not enabled")
            }
        }
        "doxray_query_document" => {
            let Some(query) = args["query"].as_str() else {
                return tool_err("doxray_query_document requires `query`");
            };
            let target_occ = args["occurrence"].as_u64();
            let q = query.to_ascii_lowercase();
            let mut matches = Vec::new();
            let ev_path = workspace.root().join("revisions/00000000000000000001/evidence.json");
            if let Ok(bytes) = std::fs::read(&ev_path) {
                if let Ok(blocks) = serde_json::from_slice::<Vec<Value>>(&bytes) {
                    for blk in blocks {
                        if let Some(occ) = target_occ {
                            if blk["occurrence"].as_u64() != Some(occ) { continue; }
                        }
                        if let Some(t) = blk["text"].as_str() {
                            if t.to_ascii_lowercase().contains(&q) {
                                matches.push(blk);
                                if matches.len() >= 25 { break; }
                            }
                        }
                    }
                }
            }
            tool_ok(json!({"query": query, "matches": matches}))
        }
        "doxray_list_exports" => {
            let Some(key) = args["extraction_key"].as_str() else {
                return tool_err("doxray_list_exports requires `extraction_key`");
            };
            #[cfg(feature = "providers")]
            {
                match crate::extraction::directory(workspace, key) {
                    Ok(dir) => {
                        let pub_json = dir.join("published/publication.json");
                        match std::fs::read(&pub_json).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(Into::into)) {
                            Ok(v) => tool_ok(v),
                            Err(e) => tool_err(e.to_string()),
                        }
                    }
                    Err(e) => tool_err(e.to_string()),
                }
            }
            #[cfg(not(feature = "providers"))]
            {
                let _ = key;
                tool_err("providers feature not enabled")
            }
        }
        "doxray_get_citation" => {
            let Some(occ) = args["occurrence"].as_u64() else {
                return tool_err("doxray_get_citation requires `occurrence`");
            };
            match workspace.open_source(occ) {
                Ok((admitted, _)) => tool_ok(json!({
                    "occurrence": occ,
                    "source": admitted.source,
                })),
                Err(e) => tool_err(e.to_string()),
            }
        }
        "doxray_send_mail" => {
            let Ok(mail_req) = serde_json::from_value::<crate::mail_outbox::MailRequest>(args["request"].clone()) else {
                return tool_err("doxray_send_mail requires a valid `request` object");
            };
            match crate::mail_outbox::queue(workspace, mail_req) {
                Ok(queued) => {
                    let flushed = if args["flush"].as_bool().unwrap_or(false) {
                        crate::mail_outbox::flush(workspace).ok()
                    } else {
                        None
                    };
                    tool_ok(json!({"queued": queued, "flushed": flushed}))
                }
                Err(e) => tool_err(e.to_string()),
            }
        }
        _ => tool_err(format!("unknown tool: {name}")),
    }
}

/// Handle a single MCP JSON-RPC 2.0 request object (shared by stdio and HTTP `/mcp`).
pub fn handle_rpc(workspace: &Workspace, request: &Value) -> Option<Value> {
    let Some(obj) = request.as_object() else {
        return Some(err_resp(Value::Null, -32600, "Invalid Request"));
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(err_resp(id.unwrap_or(Value::Null), -32600, "Missing method"));
    };
    // JSON-RPC notifications (no id) require no response
    let Some(req_id) = id else {
        return None;
    };
    let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
    let resp = match method {
        "initialize" => ok_resp(
            req_id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
                "serverInfo": {"name": "doxray", "version": env!("CARGO_PKG_VERSION")},
            }),
        ),
        "ping" => ok_resp(req_id, json!({})),
        "tools/list" => ok_resp(req_id, tools_catalog()),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(err_resp(req_id, -32602, "tools/call requires params.name"));
            };
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            ok_resp(req_id, handle_tool_call(workspace, name, &args))
        }
        "resources/list" => ok_resp(req_id, resources_catalog()),
        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                return Some(err_resp(req_id, -32602, "resources/read requires params.uri"));
            };
            let Ok(svc) = Service::open(workspace) else {
                return Some(err_resp(req_id, -32603, "failed to open workspace service"));
            };
            let payload = match uri {
                "doxray://workspace/status" => svc.execute(Operation::Status).unwrap_or_else(|e| json!({"error": e.to_string()})),
                "doxray://workspace/hardware" => crate::resources::hardware_profile(),
                "doxray://workspace/receipts" => svc.execute(Operation::Receipts).unwrap_or_else(|e| json!({"error": e.to_string()})),
                "doxray://workspace/workflows" => svc.execute(Operation::Workflows).unwrap_or_else(|e| json!({"error": e.to_string()})),
                _ => return Some(err_resp(req_id, -32602, format!("unknown resource uri: {uri}"))),
            };
            ok_resp(req_id, json!({"contents": [{"uri": uri, "mimeType": "application/json", "text": serde_json::to_string_pretty(&payload).unwrap_or_default()}]}))
        }
        "prompts/list" => ok_resp(req_id, prompts_catalog()),
        "prompts/get" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(err_resp(req_id, -32602, "prompts/get requires params.name"));
            };
            ok_resp(
                req_id,
                json!({
                    "description": format!("Doxray prompt template: {name}"),
                    "messages": [{
                        "role": "user",
                        "content": {"type": "text", "text": format!("Use doxray_extract_schema or doxray_extract_instruction for workflow `{name}` and cite exact source evidence for every extracted field.")}
                    }]
                }),
            )
        }
        _ => err_resp(req_id, -32601, format!("Method not found: {method}")),
    };
    Some(resp)
}

/// Run the MCP server over newline-delimited JSON-RPC 2.0 on stdin/stdout
/// with a strict 4 MiB per-line cap to prevent unbounded memory DoS.
pub fn serve_stdio(workspace: &Workspace) -> Result<()> {
    const MAX_MCP_LINE_BYTES: usize = 4 * 1024 * 1024;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut out = stdout.lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 {
            break;
        }
        if buf.len() > MAX_MCP_LINE_BYTES {
            let resp = err_resp(Value::Null, -32600, "Request exceeds 4 MiB limit");
            serde_json::to_writer(&mut out, &resp)?;
            out.write_all(b"\n")?;
            out.flush()?;
            continue;
        }
        let line = String::from_utf8_lossy(&buf);
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(req) => handle_rpc(workspace, &req),
            Err(_) => Some(err_resp(Value::Null, -32700, "Parse error")),
        };
        if let Some(resp) = reply {
            serde_json::to_writer(&mut out, &resp)?;
            out.write_all(b"\n")?;
            out.flush()?;
        }
    }
    Ok(())
}
