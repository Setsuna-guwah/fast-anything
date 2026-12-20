use serde_json::{Value, json};
use std::fs;
use std::process::Command;

// The fixture's protobuf fields and lengths fit in a single byte.
fn bytes(out: &mut Vec<u8>, field: u8, value: &[u8]) {
    out.extend([field << 3 | 2, u8::try_from(value.len()).unwrap()]);
    assert!(value.len() < 128);
    out.extend_from_slice(value);
}

fn node(out: &mut Vec<u8>, method: &str, weight: f64, children: &[u8]) {
    let mut node = Vec::new();
    bytes(&mut node, 3, b"T");
    bytes(&mut node, 4, method.as_bytes());
    bytes(&mut node, 8, &weight.to_le_bytes());
    bytes(&mut node, 9, children);
    bytes(out, 3, &node);
}

#[test]
fn scan_reports_distributed_branches_and_independent_counts() {
    let dir = std::env::temp_dir().join(format!("fa-call-paths-{}", std::process::id()));
    fs::create_dir_all(dir.join(".fast")).unwrap();
    // Total weight is 100. The outer frame dispatches 4%, 9%, and 1% of it.
    // A recursive frame calls b with the same 9%, which must not inflate the outer frame's branches.
    let mut render = Vec::new();
    node(&mut render, "frame", 14.0, &[1, 2, 3]);
    node(&mut render, "a", 4.0, &[]);
    node(&mut render, "frame", 9.0, &[4]);
    node(&mut render, "c", 1.0, &[]);
    node(&mut render, "b", 9.0, &[]);
    bytes(&mut render, 5, &[0]);
    let mut background = Vec::new();
    node(&mut background, "idle", 86.0, &[]);
    bytes(&mut background, 5, &[0]);
    let mut profile = Vec::new();
    bytes(&mut profile, 2, &render);
    bytes(&mut profile, 2, &background);
    fs::write(dir.join("terrain.sparkprofile"), profile).unwrap();
    fs::write(dir.join(".fast/state.json"), "{}").unwrap();

    let count = |work_units| {
        json!([{
            "operation": "uniform uploads",
            "work_unit": "frame",
            "baseline": {"operations": 5200, "work_units": 100},
            "candidate": {"operations": 150, "work_units": work_units}
        }])
    };
    let scan = || {
        Command::new(env!("CARGO_BIN_EXE_fast-anything"))
            .current_dir(&dir)
            .args(["scan", "--profile", "terrain.sparkprofile", "--operation-counts", "counts.json", "--json"])
            .output()
            .unwrap()
    };
    fs::write(dir.join("counts.json"), count(0).to_string()).unwrap();
    let rejected = scan();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("positive work_units"));

    fs::write(dir.join("counts.json"), count(75).to_string()).unwrap();
    let scanned = scan();
    assert!(scanned.status.success(), "{}", String::from_utf8_lossy(&scanned.stderr));
    let report: Value = serde_json::from_slice(&scanned.stdout).unwrap();
    let paths = &report["call_paths"][0];
    assert_eq!(paths["unit"], "Spark recorded milliseconds");
    assert_eq!(paths["total_weight"], 100.0);
    let caller = &paths["callers"][0];
    assert_eq!(caller["method"], "T.frame");
    assert!((caller["descendant_share"].as_f64().unwrap() - 0.14).abs() < 1e-12);
    assert_eq!(
        caller["branches"],
        json!([
            {"method": "T.frame", "share": 0.09},
            {"method": "T.a", "share": 0.04},
            {"method": "T.c", "share": 0.01}
        ])
    );
    assert_eq!(report["operation_counts"][0]["baseline_per_unit"], 52.0);
    assert_eq!(report["operation_counts"][0]["candidate_per_unit"], 2.0);
    assert_eq!(fs::read_to_string(dir.join(".fast/state.json")).unwrap(), "{}");
    fs::remove_dir_all(dir).unwrap();
}
