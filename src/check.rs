//! CI check for the ports currently running in an application.
use crate::bench::{BenchResult, OUTPUT_VARIES, Verdict};
use crate::{pipeline, show, state::Ctx, ui};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

fn performance(b: &BenchResult, budget: f64) -> &'static str {
    if b.output_diff.as_deref().is_some_and(|d| d != OUTPUT_VARIES) {
        return "output_mismatch";
    }
    if b.change_pct.is_some_and(|c| c.q1 > b.aa.band().max(budget)) {
        return "regression";
    }
    if b.output_diff.is_some() || b.verdict == Some(Verdict::Noise) {
        return "inconclusive";
    }
    "pass"
}

fn version(root: &Path, cmd: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(cmd).args(args).current_dir(root).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn evaluate(root: &Path, runs: usize, budget: f64) -> Result<Value> {
    ensure!(runs >= 3, "check needs at least three measured rounds");
    ensure!(budget.is_finite() && budget >= 0.0, "--max-slowdown must be a finite nonnegative percentage");
    let ctx = Ctx::open(root)?;
    let enabled: Vec<_> = ctx.state.ports.values().filter(|p| p.enabled).collect();
    ensure!(!enabled.is_empty(), "enable a verified port before running check");
    let mut ports = Vec::new();
    let mut failed = false;
    for port in enabled {
        if !root.join(&port.file).is_file() || ctx.stale(port) {
            ports.push(
                json!({"id": port.id, "ok": false, "error": "original source changed or is missing; record it again"}),
            );
            failed = true;
            continue;
        }
        let (id, v) = pipeline::verify(root, Some(&port.id))?;
        failed |= !v.ok();
        ports.push(show::verify_json(&id, &v));
    }
    let bench = if failed { None } else { Some(pipeline::bench(root, runs)?) };
    let verdict = bench.as_ref().map_or("verification_failed", |b| performance(b, budget));
    Ok(json!({
        "ok": matches!(verdict, "pass" | "inconclusive"), "verdict": verdict,
        "max_slowdown_pct": budget, "ports": ports, "bench": bench,
        "revision": version(root, "git", &["rev-parse", "--verify", "HEAD"]),
        "rustc": version(root, "rustc", &["--version"]), "runtime": ctx.state.runtime,
        "fast_anything_version": env!("CARGO_PKG_VERSION")
    }))
}

pub fn run(root: &Path, runs: usize, budget: f64, json_output: bool) -> Result<()> {
    ui::set_quiet(true);
    let result = evaluate(root, runs, budget);
    if let Err(e) = &result
        && json_output
    {
        show::json(&json!({"ok": false, "verdict": "error", "error": format!("{e:#}")}))?;
    }
    let result = result?;
    let verdict = result["verdict"].as_str().unwrap_or_default();
    if json_output {
        show::json(&result)?;
    } else {
        println!("## fast-anything check — {verdict}");
        if let Some(ports) = result["ports"].as_array() {
            for p in ports {
                let id = p["id"].as_str().unwrap_or_default();
                if let Some(err) = p["error"].as_str().or(p["fix"].as_str()) {
                    println!("- `{id}`: {err}");
                } else {
                    println!(
                        "- `{id}`: {}/{} cases passed ({} derived, {} held out)",
                        p["passed"], p["total"], p["derived"], p["held_out"]
                    );
                }
            }
        }
        let b = &result["bench"];
        if let Some(speedup) = b["speedup"].as_f64() {
            println!("- {speedup:.2}× whole-app speedup over {runs} rounds (slowdown budget {budget}%)");
        }
        if let Some(diff) = b["output_diff"].as_str() {
            println!("- {diff}");
        }
    }
    ensure!(result["ok"] == true, "check failed ({verdict})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::Spread;

    #[test]
    fn regression_requires_both_evidence_and_budget() {
        let spread = |q| Spread { median: q, q1: q, q3: q };
        let mut b = BenchResult {
            change_pct: Some(spread(8.0)),
            aa: spread(4.0),
            verdict: Some(Verdict::Slower),
            ..Default::default()
        };
        assert_eq!(performance(&b, 5.0), "regression");
        assert_eq!(performance(&b, 8.0), "pass");
        b.verdict = Some(Verdict::Noise);
        b.change_pct = Some(spread(2.0));
        assert_eq!(performance(&b, 0.0), "inconclusive");
        b.output_diff = Some("line 1 differs".into());
        assert_eq!(performance(&b, 10.0), "output_mismatch");
        b.output_diff = Some(OUTPUT_VARIES.into());
        assert_eq!(performance(&b, 0.0), "inconclusive");
    }
}
