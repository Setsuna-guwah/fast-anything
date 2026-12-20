//! MCP server on stdio (JSON-RPC 2.0, one message per line). Lets any agent drive fast-anything.

use crate::{pipeline, state, ui};
use anyhow::{Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

const PROTOCOL: &str = "2025-06-18";

const INSTRUCTIONS: &str = "fast-anything speeds up apps including Swift and CUDA host code by porting their hottest pure functions to Rust (PyO3 / napi-rs / a C ABI bridge) \
and proving the port gives the same results on real recorded calls. fast_languages lists them. Loop: fast_scan -> fast_port -> write the editable file TASK.md names \
following the returned task -> fast_verify (repeat until it passes) -> fast_enable -> fast_bench -> fast_report.";

fn tools() -> Value {
    let path = json!({ "type": "string", "description": "Project folder (default: the folder the server was started for with -C/--dir, else its working folder; a relative path starts from there)" });
    let id = json!({ "type": "string", "description": "Function id from the scan, e.g. fuzzy.levenshtein" });
    let tool = |name: &str, description: &str, properties: Value, required: Value| {
        json!({ "name": name, "description": description,
                "inputSchema": { "type": "object", "properties": properties, "required": required } })
    };
    json!([
        tool(
            "fast_scan",
            "Run the app under a profiler and rank functions by time share and portability to Rust.",
            json!({ "command": { "type": "array", "items": { "type": "string" }, "description": "How the app runs, e.g. [\"python\", \"app.py\"] or [\"go\", \"run\", \".\"]" }, "duration": { "type": "number", "description": "Python, Node, Go, Java, Kotlin, Ruby, PHP, C, C++, R and C#: stop the app after this many seconds (GUIs, servers)" }, "calibrate": { "type": "boolean", "description": "Also time the app 3 times without the profiler and return the profiler's overhead (not with duration)" }, "android": { "type": "string", "description": "Instead of command: an installed Android app's package, ranked on a device with adb + simpleperf (duration defaults to 10)" }, "device": { "type": "string", "description": "With android: the device's adb serial" }, "path": path }),
            json!([])
        ),
        tool(
            "fast_port",
            "Record real calls to a hot function and create its Rust crate. Returns the task, which can include real argument and return values from the workload: write the editable file TASK.md names, then call fast_verify.",
            json!({ "id": id, "samples": { "type": "integer", "default": 500 }, "path": path }),
            json!([])
        ),
        tool(
            "fast_verify",
            "Release-build the Rust port and replay every recorded call against it. Returns compile errors or mismatches to fix.",
            json!({ "id": id, "path": path }),
            json!([])
        ),
        tool(
            "fast_enable",
            "Switch the app over to a verified Rust port (reversible).",
            json!({ "id": id, "path": path, "force": { "type": "boolean" } }),
            json!([])
        ),
        tool(
            "fast_disable",
            "Switch a function back to the original code.",
            json!({ "id": id, "path": path }),
            json!([])
        ),
        tool(
            "fast_bench",
            "Time the whole app, original code vs Rust ports, in rounds that run the original twice (an A/A control for noise) and Rust once; wall and CPU time.",
            json!({ "runs": { "type": "integer", "default": 5, "description": "rounds" }, "path": path }),
            json!([])
        ),
        tool(
            "fast_cuda_device",
            "Link a CUDA GPU module from a no_std Rust device source and an explicit CUDA kernel wrapper.",
            json!({ "rust": { "type": "string" }, "wrapper": { "type": "string" }, "arch": { "type": "string" }, "path": path }),
            json!(["rust", "wrapper", "arch"])
        ),
        tool(
            "fast_cuda_trace",
            "Capture CUDA kernels, copies, and CUDA API activity with Nsight Systems after scanning with nvcc.",
            json!({ "original": { "type": "boolean", "description": "Run with Rust ports disabled" }, "path": path }),
            json!([])
        ),
        tool(
            "fast_report",
            "Write .fast/report.md and, when a bench was saved, a shareable .fast/report.svg card.",
            json!({ "path": path }),
            json!([])
        ),
        tool("fast_status", "Show the last scan and every port.", json!({ "path": path }), json!([])),
        tool(
            "fast_languages",
            "List the languages fast-anything speaks (with how each app is run and whether its runtime is installed here) and the roadmap.",
            json!({}),
            json!([])
        ),
        tool(
            "fast_doctor",
            "Check which runtimes, Rust toolchain and agents are installed, with what's missing and where to get it.",
            json!({}),
            json!([])
        ),
    ])
}

/// An argument the client left out (or sent as null).
fn given<'a>(args: &'a Value, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|v| !v.is_null())
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// An optional number (a numeric string works too): None when it's left out, an error naming it when it's
/// something else, instead of quietly using the default and running a different job than was asked for.
fn number(args: &Value, key: &str) -> Result<Option<f64>> {
    let Some(v) = given(args, key) else { return Ok(None) };
    let n = match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    };
    n.filter(|n| n.is_finite()).map(Some).ok_or_else(|| anyhow!("{key} must be a number (got {})", type_name(v)))
}

/// An optional count (runs, samples): a whole number, 0 or more.
fn count(args: &Value, key: &str) -> Result<Option<usize>> {
    let Some(n) = number(args, key)? else { return Ok(None) };
    ensure!(n >= 0.0 && n.fract() == 0.0 && n <= f64::from(u32::MAX), "{key} must be a whole number, 0 or more");
    Ok(Some(n as usize))
}

/// The optional duration, in seconds.
fn duration_arg(args: &Value) -> Result<Option<f64>> {
    let secs = number(args, "duration")?;
    if let Some(s) = secs {
        ensure!(
            crate::device::valid_seconds(s),
            "duration must be a number of seconds above 0 and up to {}",
            crate::device::MAX_SECONDS
        );
    }
    Ok(secs)
}

/// How the app runs: an array of strings. Numbers and booleans (a port, a flag value) are written as the
/// text they are; anything else is an error, since dropping an entry would profile a different command.
fn command_arg(args: &Value) -> Result<Vec<String>> {
    let Some(v) = given(args, "command") else { return Ok(Vec::new()) };
    let items = v.as_array().ok_or_else(|| {
        anyhow!("command must be an array of strings, e.g. [\"python\", \"app.py\"] (got {})", type_name(v))
    })?;
    items
        .iter()
        .enumerate()
        .map(|(i, item)| match item {
            Value::String(s) => Ok(s.clone()),
            Value::Number(n) => Ok(n.to_string()),
            Value::Bool(b) => Ok(b.to_string()),
            other => bail!("command[{i}] must be a string (got {})", type_name(other)),
        })
        .collect()
}

fn call(params: &Value, default_root: &Path) -> Result<Value> {
    let args = &params["arguments"];
    let root = args["path"].as_str().map_or_else(|| default_root.to_path_buf(), |p| default_root.join(p));
    let id = args["id"].as_str();
    Ok(match params["name"].as_str().unwrap_or_default() {
        "fast_cuda_device" => serde_json::to_value(crate::cuda::build_device(
            &root,
            std::path::Path::new(args["rust"].as_str().unwrap_or_default()),
            std::path::Path::new(args["wrapper"].as_str().unwrap_or_default()),
            args["arch"].as_str().unwrap_or_default(),
        )?)?,
        "fast_cuda_trace" => {
            serde_json::to_value(crate::cuda::capture(&root, args["original"].as_bool().unwrap_or(false))?)?
        }
        "fast_scan" if args["android"].is_string() => {
            let opts = crate::device::Options {
                package: args["android"].as_str().unwrap_or_default().into(),
                device: args["device"].as_str().map(String::from),
                seconds: duration_arg(args)?.unwrap_or(crate::device::DEFAULT_SECONDS),
            };
            serde_json::to_value(crate::device::scan(&root, &opts)?)?
        }
        "fast_scan" => {
            let command = command_arg(args)?;
            let scan = pipeline::scan_with(
                &root,
                command,
                duration_arg(args)?,
                args["calibrate"].as_bool() == Some(true),
                false,
            )?;
            let top: Vec<Value> = scan
                .hotspots
                .iter()
                .take(10)
                .map(|h| {
                    json!({ "id": h.id, "share": h.share, "self_share": h.effective_self_share(scan.wall), "calls": h.ncalls, "worth_porting": h.worth_it(), "why_not": h.why_not(),
                                  "blockers": h.blockers, "warnings": h.warnings, "file": h.file, "line": h.line })
                })
                .collect();
            let mut out = json!({ "wall_seconds": scan.wall, "unprofiled_seconds": scan.unprofiled, "profiler_overhead": scan.overhead(), "hotspots": top, "notes": scan.notes });
            if !scan.call_paths.is_empty() {
                out["call_paths"] = json!(scan.call_paths);
            }
            out
        }
        "fast_port" => {
            let samples = count(args, "samples")?.unwrap_or(500);
            serde_json::to_value(pipeline::port(&root, id, samples)?)?
        }
        "fast_verify" => {
            let (id, v) = pipeline::verify(&root, id)?;
            let mut out = serde_json::to_value(&v)?;
            out["id"] = json!(id);
            out["ok"] = json!(v.ok());
            if !v.ok() {
                out["fix"] = json!(pipeline::feedback(&v));
            }
            out
        }
        "fast_enable" => json!({ "enabled": pipeline::enable(&root, id, args["force"].as_bool().unwrap_or(false))? }),
        "fast_disable" => json!({ "disabled": pipeline::disable(&root, id)? }),
        "fast_bench" => serde_json::to_value(pipeline::bench(&root, count(args, "runs")?.unwrap_or(5))?)?,
        "fast_report" => serde_json::to_value(pipeline::report(&root, false)?)?,
        "fast_status" => {
            let ctx = state::Ctx::open(&root)?;
            crate::show::status_json(&ctx)
        }
        "fast_languages" => serde_json::to_value(crate::languages::report())?,
        "fast_doctor" => serde_json::to_value(crate::doctor::check())?,
        other => bail!("unknown tool {other}"),
    })
}

/// Runs a tool call, turning a panic inside it into an error result: the server answers every request and
/// stays up, instead of exiting with the client left waiting on a reply that never comes.
fn guarded(f: impl FnOnce() -> Result<Value>) -> Result<Value> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|payload| {
        let what = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".into());
        Err(anyhow!("internal error in the tool call: {what}"))
    })
}

/// Sends each step of a long tool call (profiling, recording, building...) as a progress
/// notification, for clients that asked with a progressToken.
fn progress_notifier(token: Value) -> Box<dyn FnMut(&str) + Send> {
    let mut progress = 0u64;
    Box::new(move |message: &str| {
        progress += 1;
        let note = progress_note(&token, progress, message);
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{note}");
        let _ = stdout.flush();
    })
}

fn progress_note(token: &Value, progress: u64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "method": "notifications/progress",
            "params": { "progressToken": token, "progress": progress, "message": message } })
}

fn handle(msg: &Value, default_root: &Path) -> Option<Value> {
    let id = msg.get("id")?.clone();
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "fast-anything", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let token = &params["_meta"]["progressToken"];
            if token.is_string() || token.is_number() {
                ui::set_progress(Some(progress_notifier(token.clone())));
            }
            let result = guarded(|| call(params, default_root));
            ui::set_progress(None);
            match result {
                Ok(v) => {
                    json!({ "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }] })
                }
                Err(e) => json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
            }
        }
        method => {
            return Some(
                json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("unknown method {method}") } }),
            );
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

pub fn serve(default_root: PathBuf) -> Result<()> {
    ui::set_quiet(true);
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg, &default_root),
            Err(e) => {
                Some(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": e.to_string() } }))
            }
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_and_listing() {
        let init = handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }), Path::new(".")).unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        let list = handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }), Path::new(".")).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 12);
        assert!(handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }), Path::new(".")).is_none());
        let bad = handle(&json!({ "jsonrpc": "2.0", "id": 3, "method": "nope" }), Path::new(".")).unwrap();
        assert_eq!(bad["error"]["code"], -32601);

        let dir = std::env::temp_dir().join(format!("fa-mcp-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".fast")).unwrap();
        std::fs::write(
            dir.join(".fast/state.json"),
            r#"{"version": 1, "command": ["python", "app.py"], "lang": "python", "wall": 4.0, "unprofiled": 1.0}"#,
        )
        .unwrap();
        let status = call(&json!({ "name": "fast_status", "arguments": { "path": dir } }), Path::new(".")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            (&status["lang"], &status["wall_seconds"], &status["unprofiled_seconds"]),
            (&json!("python"), &json!(4.0), &json!(1.0))
        );
    }

    fn project(name: &str, lang: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fa-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".fast")).unwrap();
        std::fs::write(
            dir.join(".fast/state.json"),
            format!(
                r#"{{"version": 1, "command": ["{lang}", "app"], "lang": "{lang}", "wall": 4.0, "unprofiled": 1.0}}"#
            ),
        )
        .unwrap();
        dir
    }

    #[test]
    fn a_tool_without_a_path_uses_the_folder_the_server_was_started_for() {
        // fast-anything -C <dir> mcp: every call that omits "path" works on <dir>, not on the server's cwd
        let outer = project("root", "python");
        std::fs::create_dir_all(outer.join("sub/.fast")).unwrap();
        std::fs::write(
            outer.join("sub/.fast/state.json"),
            r#"{"version": 1, "command": ["node", "x.js"], "lang": "node", "wall": 2.0, "unprofiled": 1.0}"#,
        )
        .unwrap();
        let lang = |path: Option<&str>| {
            let arguments = path.map_or(json!({}), |p| json!({ "path": p }));
            let status = call(&json!({ "name": "fast_status", "arguments": arguments }), &outer).unwrap();
            status["lang"].as_str().unwrap().to_string()
        };
        let (default, relative, absolute) = (lang(None), lang(Some("sub")), lang(Some(&outer.to_string_lossy())));
        let over_rpc = handle(
            &json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/call", "params": { "name": "fast_status" } }),
            &outer,
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&outer);
        assert_eq!((default.as_str(), relative.as_str(), absolute.as_str()), ("python", "node", "python"));
        assert_eq!(over_rpc["result"]["isError"], json!(null), "{over_rpc}");
    }

    #[test]
    fn arguments_of_the_wrong_type_are_rejected_not_defaulted() {
        let dir = project("args", "python");
        let run = |name: &str, arguments: Value| {
            call(&json!({ "name": name, "arguments": arguments }), &dir).unwrap_err().to_string()
        };
        // a number in the argv is written as text; an entry that can't be is an error, not dropped
        let argv = command_arg(&json!({ "command": ["python", "app2.py", "--port", 8080, true] })).unwrap();
        assert_eq!(argv, ["python", "app2.py", "--port", "8080", "true"]);
        assert!(
            command_arg(&json!({})).unwrap().is_empty() && command_arg(&json!({ "command": null })).unwrap().is_empty()
        );
        let err = run("fast_scan", json!({ "command": ["python", { "k": 1 }, "x"] }));
        assert!(err.contains("command[1] must be a string (got an object)"), "{err}");
        let err = run("fast_scan", json!({ "command": "python app.py" }));
        assert!(err.contains("command must be an array of strings") && err.contains("got a string"), "{err}");

        // duration, runs and samples: absent or null is the default, a wrong type or range is an error
        assert_eq!(duration_arg(&json!({ "duration": "30" })).unwrap(), Some(30.0), "numeric strings are read");
        assert_eq!(duration_arg(&json!({ "duration": null })).unwrap(), None);
        assert_eq!(count(&json!({ "runs": 3.0 }), "runs").unwrap(), Some(3));
        assert_eq!(count(&json!({}), "runs").unwrap(), None);
        for (tool, key, bad) in [
            ("fast_scan", "duration", json!("soon")),
            ("fast_scan", "duration", json!(true)),
            ("fast_scan", "duration", json!(0)),
            ("fast_scan", "duration", json!(-5)),
            ("fast_bench", "runs", json!("many")),
            ("fast_bench", "runs", json!(2.5)),
            ("fast_bench", "runs", json!(-1)),
            ("fast_port", "samples", json!([500])),
        ] {
            let mut arguments = json!({ "command": ["python", "app.py"] });
            arguments[key] = bad.clone();
            let err = run(tool, arguments);
            assert!(err.contains(key), "{tool} {key}={bad}: {err}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_huge_duration_is_an_error_and_a_panic_does_not_end_the_server() {
        // 1e300 passed the finite-and-positive check, then panicked in Duration::from_secs_f64(d + 15.0)
        for arguments in [
            json!({ "command": ["python", "app.py"], "duration": 1e300 }),
            json!({ "android": "com.example.app", "duration": 1e300 }),
        ] {
            let err = call(&json!({ "name": "fast_scan", "arguments": arguments }), Path::new(".")).unwrap_err();
            assert!(err.to_string().contains("duration must be a number of seconds"), "{err}");
        }

        // whatever else panics inside a tool is reported on its own request, and the next one is answered
        let err = guarded(|| panic!("boom {}", 7)).unwrap_err();
        assert!(err.to_string().contains("boom 7"), "{err}");
        let err = guarded(|| std::panic::panic_any(5u8)).unwrap_err();
        assert!(err.to_string().contains("unknown panic"), "{err}");
        assert_eq!(guarded(|| Ok(json!(1))).unwrap(), json!(1));
        let ping = handle(&json!({ "jsonrpc": "2.0", "id": 5, "method": "ping" }), Path::new(".")).unwrap();
        assert_eq!(ping["result"], json!({}));
    }

    #[test]
    fn steps_become_progress_notifications() {
        let note = progress_note(&json!("tok-1"), 2, "building fa_fuzzy (release)");
        assert_eq!(note["method"], "notifications/progress");
        assert_eq!(
            note["params"],
            json!({ "progressToken": "tok-1", "progress": 2, "message": "building fa_fuzzy (release)" })
        );
        assert!(note.get("id").is_none(), "a notification has no id");

        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = seen.clone();
        ui::set_quiet(true);
        ui::set_progress(Some(Box::new(move |m: &str| sink.lock().unwrap().push(m.to_string()))));
        ui::step("profiling python app.py");
        ui::set_progress(None);
        ui::step("not reported");
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|m| m == "profiling python app.py") && !seen.iter().any(|m| m == "not reported"));
    }
}
