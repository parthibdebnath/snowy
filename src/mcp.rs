//! A small MCP server which the engine starts. It only passes tool calls to the panel's process,
//! which decides and acts, so stopping or replacing this one cannot skip a check.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

fn send(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn forward(params: &Value) -> std::io::Result<Value> {
    let var = |k: &str| std::env::var(k).map_err(std::io::Error::other);
    let mut s = UnixStream::connect(var("SNOWY_SOCKET")?)?;
    let request = json!({"tool": params["name"], "args": params["arguments"], "token": var("SNOWY_TOKEN")?});
    writeln!(s, "{request}")?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line)?;
    serde_json::from_str(&line).map_err(std::io::Error::other)
}

pub fn run() {
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Value>(&line) else { continue };
        let id = req["id"].clone();
        if id.is_null() {
            continue;
        }
        let reply = move |result: Value| send(&json!({"jsonrpc": "2.0", "id": id, "result": result}));
        match req["method"].as_str().unwrap_or("") {
            "tools/call" => {
                std::thread::spawn(move || {
                    reply(forward(&req["params"]).unwrap_or_else(|e| {
                        json!({"content": [{"type": "text", "text": format!("Snowy is not reachable: {e}")}], "isError": true})
                    }))
                });
            }
            "initialize" => reply(json!({
                "protocolVersion": req["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "snowy", "version": env!("CARGO_PKG_VERSION")}
            })),
            "tools/list" => reply(json!({"tools": crate::tools::specs()})),
            "ping" => reply(json!({})),
            _ => send(&json!({"jsonrpc": "2.0", "id": req["id"], "error": {"code": -32601, "message": "Method not found"}})),
        }
    }
}
