//! `fm mcp`: AI クライアント(Claude Code など)向けの MCP サーバー(標準入出力、JSON-RPC 2.0)。
//!
//! fm 自身は API キーを持たない。利用者が普段使っている AI クライアントが fm に接続し、
//! 依存グラフ・状態・ログ・監視で見つかった宣言漏れ・Flowfile の中身を読む。
//! 記述の整理(個別のファイルをグロブにまとめる、など)は AI が自分のファイル編集で行う。
//! ここで提供する道具はすべて読み取り専用。
//!
//! 登録の例(Claude Code):
//! ```text
//! claude mcp add fm -- fm -C /path/to/project mcp
//! ```

use std::collections::HashMap;
use std::io::{BufRead as _, Write as _};
use std::process::ExitCode;

use fm_engine::JobStatus;
use fm_engine::hash::HashCache;
use fm_engine::history;
use fm_engine::state::{Decision, decide};
use fm_engine::{StateDb, Workspace};
use serde_json::{Value, json};

use super::Ctx;

const PROTOCOL_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

pub fn run(ctx: &Ctx<'_>) -> anyhow::Result<ExitCode> {
    let ws = ctx.workspace()?;
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&ws, &msg),
            Err(e) => Some(error_reply(
                Value::Null,
                -32700,
                &format!("parse error: {e}"),
            )),
        };
        if let Some(r) = reply {
            writeln!(out, "{r}")?;
            out.flush()?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// 1 件のメッセージに応える。通知(id のないもの)には応えない。
pub fn handle(ws: &Workspace, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let id = id?;
    let result = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            let version = if PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                PROTOCOL_VERSIONS[0]
            };
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fm", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "fm is a flow manager. Use these tools to inspect the dependency \
                    graph, job status, logs, and files that jobs used without declaring them. \
                    The flow is described in the Flowfile; after editing it, the user runs \
                    `fm build`."
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            match call(ws, name, &args) {
                Ok(text) => json!({"content": [{"type": "text", "text": text}], "isError": false}),
                Err(e) => {
                    json!({"content": [{"type": "text", "text": format!("{e:#}")}], "isError": true})
                }
            }
        }
        _ => {
            return Some(error_reply(
                id,
                -32601,
                &format!("method not found: {method}"),
            ));
        }
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn tools() -> Value {
    let target_prefix = json!({
        "type": "object",
        "properties": {"prefix": {"type": "string", "description": "Only targets whose name starts with this (e.g. 'chip.cpu')"}}
    });
    json!([
        {
            "name": "graph",
            "description": "List targets of the compiled flow with their dependencies, inputs, outputs, kind and source location.",
            "inputSchema": target_prefix
        },
        {
            "name": "status",
            "description": "For each target: whether it is up to date or would run (and why), and its last result.",
            "inputSchema": target_prefix
        },
        {
            "name": "log",
            "description": "The log of a target from its latest run.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {"type": "string"},
                    "tail": {"type": "integer", "description": "Only the last N lines (default 200)"}
                },
                "required": ["target"]
            }
        },
        {
            "name": "undeclared",
            "description": "Files that jobs read or wrote (found by tracing system calls) but the Flowfile does not declare. Use this to propose Input/Output additions or to consolidate many files into a glob such as src/*.c.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "flowfile",
            "description": "The Flowfile and every file it sources, with their contents.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "lint",
            "description": "Errors, warnings and style suggestions for the Flowfile.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "stats",
            "description": "Job durations and failure counts over recent runs.",
            "inputSchema": {
                "type": "object",
                "properties": {"runs": {"type": "integer", "description": "Number of recent runs (default 20)"}}
            }
        }
    ])
}

fn call(ws: &Workspace, name: &str, args: &Value) -> anyhow::Result<String> {
    let prefix = args.get("prefix").and_then(Value::as_str).unwrap_or("");
    let matches =
        |n: &str| prefix.is_empty() || n == prefix || n.starts_with(&format!("{prefix}."));
    let pretty = |v: Value| serde_json::to_string_pretty(&v).unwrap_or_default();
    match name {
        "graph" => {
            let g = graph(ws)?;
            let items: Vec<Value> = g
                .targets
                .iter()
                .filter(|t| matches(&t.name))
                .map(|t| {
                    json!({
                        "name": t.name,
                        "kind": if t.kind == fm_graph::Kind::Managed { "managed" } else { "target" },
                        "parent": t.parent,
                        "template": t.template,
                        "location": t.location.as_ref().map(ToString::to_string),
                        "deps": t.deps,
                        "inputs": t.inputs,
                        "outputs": t.outputs,
                        "run": t.run,
                    })
                })
                .collect();
            Ok(pretty(
                json!({"targets": items, "stale": fm_engine::stale_reasons(ws, &g)}),
            ))
        }
        "status" => {
            let g = graph(ws)?;
            let state = StateDb::open(&ws.state_dir())?;
            let cache = HashCache::new(state.known_sigs(&ws.root));
            let mut last: HashMap<String, Value> = HashMap::new();
            for (id, path) in history::runs(ws).into_iter().take(30) {
                for j in history::read_jobs(&path) {
                    if matches!(j.status, JobStatus::UpToDate | JobStatus::Skipped) {
                        continue;
                    }
                    last.entry(j.name.clone()).or_insert_with(|| {
                        json!({"run": id, "status": j.status.as_str(), "duration_ms": j.duration_ms, "reason": j.reason})
                    });
                }
            }
            let items: Vec<Value> = g
                .targets
                .iter()
                .filter(|t| matches(&t.name))
                .map(|t| {
                    let now = if t.run.is_empty() {
                        json!("group")
                    } else if t.kind == fm_graph::Kind::Managed {
                        json!("managed (always runs)")
                    } else {
                        match decide(ws, t, state.get(&t.name), &cache) {
                            Decision::UpToDate => json!("up to date"),
                            Decision::Run(r) => json!(format!("would run: {r}")),
                        }
                    };
                    json!({"name": t.name, "now": now, "last": last.get(&t.name)})
                })
                .collect();
            Ok(pretty(json!({"targets": items})))
        }
        "log" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow::anyhow!("'target' is required"))?;
            let tail = args
                .get("tail")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(200);
            for (id, path) in history::runs(ws) {
                if let Ok(text) =
                    std::fs::read_to_string(path.join("logs").join(format!("{target}.log")))
                {
                    let lines: Vec<&str> = text.lines().collect();
                    let start = lines.len().saturating_sub(tail);
                    return Ok(format!("run {id}\n{}", lines[start..].join("\n")));
                }
            }
            anyhow::bail!("no log for '{target}'")
        }
        "undeclared" => {
            let items = fm_engine::sandbox::read_suggestions(ws);
            Ok(pretty(serde_json::to_value(items)?))
        }
        "flowfile" => {
            let root = ws.root.clone();
            let loader = move |p: &str| std::fs::read_to_string(root.join(p)).ok();
            let mut parser = fm_lang::parse::Parser::new(&loader);
            let parsed = parser.parse_root(fm_engine::FLOWFILE);
            let files: Vec<Value> = parser
                .sources
                .iter()
                .map(|(p, text)| json!({"path": p, "content": text}))
                .collect();
            Ok(pretty(json!({
                "files": files,
                "parse_error": parsed.err().map(|d| d.to_string()),
            })))
        }
        "lint" => {
            let diags = match fm_lang::build(&ws.root, ws.variant.as_deref()) {
                Ok(o) => o.warnings.into_iter().chain(o.lints).collect(),
                Err(d) => d,
            };
            let items: Vec<String> = diags.iter().map(ToString::to_string).collect();
            Ok(if items.is_empty() {
                "no problems found".into()
            } else {
                items.join("\n")
            })
        }
        "stats" => {
            let depth = args
                .get("runs")
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(20);
            let mut agg: HashMap<String, (usize, usize, u64, u64)> = HashMap::new();
            for (_, path) in history::runs(ws).into_iter().take(depth) {
                for j in history::read_jobs(&path) {
                    if !matches!(j.status, JobStatus::Ok | JobStatus::Failed) {
                        continue;
                    }
                    let a = agg.entry(j.name).or_default();
                    a.0 += 1;
                    if j.status == JobStatus::Failed {
                        a.1 += 1;
                    }
                    a.2 += j.duration_ms;
                    a.3 = a.3.max(j.duration_ms);
                }
            }
            let mut rows: Vec<Value> = agg
                .into_iter()
                .map(|(n, (runs, failed, total, max))| {
                    json!({"target": n, "runs": runs, "failed": failed,
                           "avg_ms": total / runs.max(1) as u64, "max_ms": max})
                })
                .collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r["avg_ms"].as_u64().unwrap_or(0)));
            Ok(pretty(json!({"jobs": rows})))
        }
        _ => anyhow::bail!("unknown tool '{name}'"),
    }
}

fn graph(ws: &Workspace) -> anyhow::Result<fm_graph::Graph> {
    fm_engine::load_graph(ws)?
        .ok_or_else(|| anyhow::anyhow!("the flow has not been built; run `fm build`"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_mcp() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Flowfile"),
            "Target t\n    Output\n        o = o.txt\n    Run\n        echo > o.txt\n",
        )
        .unwrap();
        let ws = Workspace::find(dir.path(), None).unwrap();
        fm_engine::compile(&ws).unwrap_or_else(|e| panic!("{e:?}"));

        let init = handle(
            &ws,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {"protocolVersion": "2025-06-18"}}),
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert!(
            handle(
                &ws,
                &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
            )
            .is_none()
        );

        let list = handle(
            &ws,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"graph") && names.contains(&"undeclared"));

        let call = |name: &str, args: Value| {
            handle(
                &ws,
                &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                        "params": {"name": name, "arguments": args}}),
            )
            .unwrap()
        };
        let r = call("graph", json!({}));
        assert_eq!(r["result"]["isError"], false);
        assert!(
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"o.txt\"")
        );
        let r = call("status", json!({}));
        assert!(
            r["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("would run")
        );
        let r = call("log", json!({"target": "t"}));
        assert_eq!(r["result"]["isError"], true);
        let r = handle(&ws, &json!({"jsonrpc": "2.0", "id": 4, "method": "nope"})).unwrap();
        assert_eq!(r["error"]["code"], -32601);
    }
}
