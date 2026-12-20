use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// We count a caller's outermost occurrence so one stack contributes to at most one branch per caller.
pub type Edges = HashMap<(String, String), f64>;

#[derive(Serialize)]
pub struct CallPaths {
    pub unit: &'static str,
    pub total_weight: f64,
    pub callers: Vec<Caller>,
}

#[derive(Serialize)]
pub struct Caller {
    pub method: String,
    pub descendant_share: f64,
    pub distributed_share: f64,
    pub branches: Vec<Branch>,
}

#[derive(Serialize)]
pub struct Branch {
    pub method: String,
    pub share: f64,
}

pub fn summarize(
    unit: &'static str,
    total: f64,
    edges: Edges,
    include: impl Fn(&str) -> bool,
    label: impl Fn(String) -> String,
) -> Option<CallPaths> {
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    let mut by_caller: HashMap<String, Vec<Branch>> = HashMap::new();
    for ((caller, callee), weight) in edges {
        if weight.is_finite() && weight > 0.0 && include(&caller) {
            by_caller.entry(caller).or_default().push(Branch { method: callee, share: weight / total });
        }
    }
    let mut rows: Vec<_> = by_caller
        .into_iter()
        .filter(|(_, branches)| branches.len() >= 2)
        .map(|(method, mut branches)| {
            branches.sort_unstable_by(|a, b| b.share.total_cmp(&a.share).then_with(|| a.method.cmp(&b.method)));
            let descendant_share = branches.iter().map(|b| b.share).sum::<f64>();
            let distributed_share = descendant_share - branches[0].share;
            Caller { method, descendant_share, distributed_share, branches }
        })
        .collect();
    rows.sort_unstable_by(|a, b| {
        b.distributed_share.total_cmp(&a.distributed_share).then_with(|| a.method.cmp(&b.method))
    });
    let callers = rows
        .into_iter()
        .take(12)
        .map(|mut row| {
            row.method = label(row.method);
            for branch in &mut row.branches {
                branch.method = label(std::mem::take(&mut branch.method));
            }
            row
        })
        .collect();
    Some(CallPaths { unit, total_weight: total, callers })
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Count {
    pub operation: String,
    pub work_unit: String,
    pub baseline: Trial,
    pub candidate: Trial,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Trial {
    pub operations: u64,
    pub work_units: u64,
}

impl Trial {
    pub fn rate(&self) -> f64 {
        self.operations as f64 / self.work_units as f64
    }
}

#[derive(Serialize)]
pub struct CountComparison {
    #[serde(flatten)]
    pub count: Count,
    pub baseline_per_unit: f64,
    pub candidate_per_unit: f64,
}

pub fn read_counts(file: &Path) -> Result<Vec<CountComparison>> {
    let bytes = fs::read(file).with_context(|| format!("reading operation counts from {}", file.display()))?;
    let counts: Vec<Count> =
        serde_json::from_slice(&bytes).with_context(|| format!("parsing operation counts from {}", file.display()))?;
    ensure!(!counts.is_empty(), "operation counts must include at least one comparison");
    counts
        .into_iter()
        .map(|count| {
            ensure!(
                !count.operation.trim().is_empty() && !count.work_unit.trim().is_empty(),
                "use a named operation and work unit"
            );
            ensure!(
                count.baseline.work_units > 0 && count.candidate.work_units > 0,
                "{}: both runs need positive work_units",
                count.operation
            );
            Ok(CountComparison {
                baseline_per_unit: count.baseline.rate(),
                candidate_per_unit: count.candidate.rate(),
                count,
            })
        })
        .collect()
}
