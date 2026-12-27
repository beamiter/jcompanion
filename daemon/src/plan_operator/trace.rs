//! Explain a reviewed node using only the IDs and states in the summary.
use super::{terminal_safe_json, NodeStatus, SummaryRow};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, Write},
};

#[derive(serde::Serialize)]
struct Route<'a> {
    #[serde(flatten)]
    node: NodeStatus<'a>,
    /// Always ordered from a blocked task towards its prerequisite.
    path: Vec<&'a str>,
}

#[derive(serde::Serialize)]
struct Trace<'a> {
    plan_id: &'a str,
    target: NodeStatus<'a>,
    blockers: Vec<Route<'a>>,
    affected: Vec<Route<'a>>,
}

// A dense DAG can have exponentially many routes. Mark each node on enqueue
// and reconstruct just one shortest path per result, preserving input order
// when two paths have the same length.
fn routes<'a>(
    rows: &[SummaryRow<'a>],
    edges: &[Vec<usize>],
    start: usize,
    downstream: bool,
) -> Vec<Route<'a>> {
    let mut queue = VecDeque::from([start]);
    let mut parent = vec![None; rows.len()];
    parent[start] = Some(start);
    let mut found = Vec::new();
    while let Some(current) = queue.pop_front() {
        for &next in &edges[current] {
            if parent[next].is_some() {
                continue;
            }
            parent[next] = Some(current);
            queue.push_back(next);
            let node = rows[next].node;
            if !downstream && node.state == "blocked" {
                continue;
            }
            let mut path = vec![node.node_id];
            let mut index = next;
            while index != start {
                index = parent[index].expect("visited node has a parent");
                path.push(rows[index].node.node_id);
            }
            if !downstream {
                path.reverse();
            }
            found.push(Route { node, path });
        }
    }
    found
}

fn build<'a>(
    plan_id: &'a str,
    rows: &[SummaryRow<'a>],
    target: &str,
    zh: bool,
) -> io::Result<Trace<'a>> {
    let ids: BTreeMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| (row.node.node_id, i))
        .collect();
    let &start = ids.get(target).ok_or_else(|| {
        io::Error::other(if zh {
            "当前计划中找不到该节点，请用 --summary 核对节点 ID。"
        } else {
            "node not found in the reviewed plan, check its ID with --summary"
        })
    })?;
    let mut upstream = vec![Vec::new(); rows.len()];
    let mut downstream = vec![Vec::new(); rows.len()];
    for (i, row) in rows.iter().enumerate() {
        // Only the coordinator determines readiness. An unresolved owner
        // receipt is a stopping point even if its task also has dependencies.
        if row.node.state != "blocked" {
            continue;
        }
        if row.waiting_for.is_empty() {
            return Err(io::Error::other("missing prerequisite for blocked node"));
        }
        for dep in &row.waiting_for {
            let &j = ids
                .get(dep.node_id)
                .ok_or_else(|| io::Error::other("missing plan dependency"))?;
            upstream[i].push(j);
            downstream[j].push(i);
        }
    }
    Ok(Trace {
        plan_id,
        target: rows[start].node,
        blockers: routes(rows, &upstream, start, false),
        affected: routes(rows, &downstream, start, true),
    })
}

pub(super) fn print(
    out: &mut impl Write,
    plan_id: &str,
    rows: &[SummaryRow<'_>],
    target: &str,
    zh: bool,
) -> io::Result<()> {
    let trace = build(plan_id, rows, target, zh)?;
    if !zh {
        return writeln!(out, "{}", terminal_safe_json(&serde_json::json!(trace)));
    }
    writeln!(out, "计划 {plan_id} · 节点 {}", trace.target.zh())?;
    if !trace.blockers.is_empty() || !trace.affected.is_empty() {
        writeln!(out, "箭头指向尚未完成的依赖，每项显示一条最短路径。")?;
    }
    for (title, routes) in [
        ("正在等待", trace.blockers),
        ("受此节点影响", trace.affected),
    ] {
        writeln!(out, "{title} · {} 项", routes.len())?;
        for route in routes {
            let path = route
                .path
                .iter()
                .map(|id| terminal_safe_json(&serde_json::json!(id)))
                .collect::<Vec<_>>()
                .join(" → ");
            writeln!(out, "  {} · {path}", route.node.zh())?;
        }
    }
    Ok(())
}
