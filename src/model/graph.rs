//! Story Flow Node Graph extracted from project `.hks` files and `story.goto` / `story.call` edges.
//!
//! Mirrors Naninovel's Story Graph:
//! - Standalone scripts appear as Script cards with leading doc comments and branch ports.
//! - Scripts sharing a subfolder (e.g. `scripts/route_a/day1.hks`, `day2.hks`) are grouped
//!   into Folder Group cards (`route_a -> [day1, day2]`).
//! - Conditional transitions (inside `choice` / `option` / `if`) are flagged `conditional = true`
//!   so the GPU Bezier renderer draws them as dashed green curves, while direct transitions
//!   draw as solid light-grey curves.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path};

use bevy::math::Vec2;
use hiraku_script::ast::{Expr, ExprKind, Stmt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphNodeKind {
    Script {
        path: String,
    },
    Folder {
        folder: String,
        scripts: Vec<String>,
    },
}

#[derive(Clone, Debug)]
pub struct GraphNodeData {
    pub id: String,
    pub title: String,
    pub description: String,
    pub kind: GraphNodeKind,
    pub position: Vec2,
    /// Outgoing ports displayed directly inside this node (ordered top-to-bottom).
    pub outgoing_ports: Vec<GraphPortData>,
}

const PORTAL_INDEGREE_THRESHOLD: usize = 4;

#[derive(Clone, Debug)]
pub struct GraphPortData {
    pub port_index: usize,
    pub source_script: String,
    pub target_script: String,
    pub target_node_id: String,
    pub target_label: String,
    pub condition_summary: Option<String>,
    /// Intermediate `story.call(...)` targets folded into this option's primary exit.
    pub via_calls: Vec<String>,
    pub is_call: bool,
    pub conditional: bool,
    /// True when targeting an entry/startup script or a high-indegree hub (portal):
    /// displayed as a compact clickable badge without drawing a cluttering wire across the graph.
    pub is_entry_target: bool,
}

#[derive(Clone, Debug)]
pub struct GraphEdge {
    pub id: usize,
    pub source_node_id: String,
    pub source_port_index: usize,
    pub target_node_id: String,
    pub target_script: String,
    pub conditional: bool,
    pub is_call: bool,
}

#[derive(Clone, Debug, Default)]
pub struct StoryGraph {
    pub nodes: Vec<GraphNodeData>,
    pub edges: Vec<GraphEdge>,
    /// Mapping from canonical script path -> owning graph node ID (script or folder).
    pub script_to_node: BTreeMap<String, String>,
}

impl StoryGraph {
    pub fn node(&self, id: &str) -> Option<&GraphNodeData> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: &str) -> Option<&mut GraphNodeData> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    pub fn node_for_script(&self, script_path: &str) -> Option<&str> {
        self.script_to_node.get(script_path).map(String::as_str)
    }
}

struct ExtractedLink {
    target_script: String,
    condition: Option<String>,
    via_calls: Vec<String>,
    is_call: bool,
}

/// Returns true when a `.hks` file begins with a `module <name>` declaration (library module,
/// not a standalone story entry).
pub fn is_library_module(source: &str) -> bool {
    for line in source.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        return t.starts_with("module ");
    }
    false
}

/// Builds a Story Flow Graph from all story `.hks` documents, preserving existing
/// custom node positions when provided.
pub fn build_story_graph(
    documents: &BTreeMap<String, String>,
    startup_script: &str,
    preserved_positions: &BTreeMap<String, Vec2>,
) -> StoryGraph {
    // Include only playable story scripts (exclude `.ui.hks` and `module` library scripts).
    let story_paths: Vec<String> = documents
        .iter()
        .filter(|(p, src)| {
            p.ends_with(".hks") && !hiraku_ui::is_ui_source_path(p) && !is_library_module(src)
        })
        .map(|(p, _)| p.clone())
        .collect();

    // Group scripts inside nested subfolders like `scripts/route_a/day1.hks` -> folder `route_a`.
    let mut folder_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut standalone_scripts: Vec<String> = Vec::new();

    for path in &story_paths {
        if let Some(folder) = nested_story_folder(path) {
            folder_groups.entry(folder).or_default().push(path.clone());
        } else {
            standalone_scripts.push(path.clone());
        }
    }

    let mut nodes: Vec<GraphNodeData> = Vec::new();
    let mut script_to_node: BTreeMap<String, String> = BTreeMap::new();

    // 1. Standalone script nodes.
    for path in &standalone_scripts {
        let node_id = format!("script:{path}");
        script_to_node.insert(path.clone(), node_id.clone());
        let src = documents.get(path).map(String::as_str).unwrap_or("");
        nodes.push(GraphNodeData {
            id: node_id,
            title: display_script_name(path),
            description: leading_description(src),
            kind: GraphNodeKind::Script { path: path.clone() },
            position: Vec2::ZERO,
            outgoing_ports: Vec::new(),
        });
    }

    // 2. Folder group nodes.
    for (folder, mut scripts) in folder_groups {
        scripts.sort();
        let node_id = format!("folder:{folder}");
        for s in &scripts {
            script_to_node.insert(s.clone(), node_id.clone());
        }
        let title = pretty_folder_title(&folder);
        nodes.push(GraphNodeData {
            id: node_id,
            title,
            description: format!("{} scripts", scripts.len()),
            kind: GraphNodeKind::Folder { folder, scripts },
            position: Vec2::ZERO,
            outgoing_ports: Vec::new(),
        });
    }

    // 3. Extract AST transitions for every story script.
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut raw_links_by_script: BTreeMap<String, Vec<ExtractedLink>> = BTreeMap::new();
    for path in &story_paths {
        let src = documents.get(path).map(String::as_str).unwrap_or("");
        let links = extract_script_links(path, src);
        raw_links_by_script.insert(path.clone(), links);
    }

    // Identify entry scripts (startup script, any direct unconditional target of startup,
    // and scripts named `entry.hks`). Transitions targeting these render as compact `goto entry`
    // badges without drawing cluttering wires back across the graph.
    let mut entry_targets: BTreeSet<String> = BTreeSet::new();
    entry_targets.insert(startup_script.to_string());
    if let Some(startup_links) = raw_links_by_script.get(startup_script) {
        let direct_gotos: Vec<&str> = startup_links
            .iter()
            .filter(|l| !l.is_call && l.condition.is_none())
            .map(|l| l.target_script.as_str())
            .collect();
        if direct_gotos.len() == 1 {
            entry_targets.insert(direct_gotos[0].to_string());
        }
    }
    for path in &story_paths {
        // Only treat root-level `entry.hks` / `scripts/entry.hks` as a return-to-menu hub;
        // nested chapter entry scripts (e.g. `scripts/chapter01/entry.hks`) must keep their wires!
        if nested_story_folder(path).is_none()
            && Path::new(path)
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| stem.eq_ignore_ascii_case("entry"))
        {
            entry_targets.insert(path.clone());
        }
    }

    // Count distinct referencing source nodes per target node so high-indegree shared hub
    // scripts (>= PORTAL_INDEGREE_THRESHOLD callers) automatically demote to compact portal badges.
    let mut incoming_sources: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for node in &nodes {
        let member_scripts: Vec<&str> = match &node.kind {
            GraphNodeKind::Script { path } => vec![path.as_str()],
            GraphNodeKind::Folder { scripts, .. } => scripts.iter().map(String::as_str).collect(),
        };
        for script_path in member_scripts {
            if let Some(links) = raw_links_by_script.get(script_path) {
                for link in links {
                    if let Some(target_node_id) = script_to_node.get(&link.target_script)
                        && target_node_id != &node.id
                    {
                        incoming_sources
                            .entry(target_node_id.clone())
                            .or_default()
                            .insert(node.id.clone());
                    }
                }
            }
        }
    }
    let portal_target_nodes: BTreeSet<String> = incoming_sources
        .into_iter()
        .filter(|(_, srcs)| srcs.len() >= PORTAL_INDEGREE_THRESHOLD)
        .map(|(target_id, _)| target_id)
        .collect();

    for node in &mut nodes {
        let is_folder = matches!(node.kind, GraphNodeKind::Folder { .. });
        let member_scripts: Vec<String> = match &node.kind {
            GraphNodeKind::Script { path } => vec![path.clone()],
            GraphNodeKind::Folder { scripts, .. } => scripts.clone(),
        };
        let mut seen_dedup: BTreeSet<(String, String, Option<String>, bool)> = BTreeSet::new();

        for script_path in &member_scripts {
            if let Some(links) = raw_links_by_script.get(script_path) {
                for link in links {
                    let target_node_id = script_to_node
                        .get(&link.target_script)
                        .cloned()
                        .unwrap_or_else(|| format!("missing:{}", link.target_script));
                    // Skip internal edges within the same folder container so folder cards stay clean.
                    if target_node_id == node.id {
                        continue;
                    }
                    // For Folder nodes, collapse duplicate cross-folder links to the same target
                    // across member scripts into a single clean port instead of repeating N times.
                    let dedup_source = if is_folder {
                        String::new()
                    } else {
                        script_path.clone()
                    };
                    let dedup_key = (
                        dedup_source,
                        link.target_script.clone(),
                        link.condition.clone(),
                        link.is_call,
                    );
                    if !seen_dedup.insert(dedup_key) {
                        continue;
                    }

                    let port_index = node.outgoing_ports.len();
                    let conditional = link.condition.is_some();
                    let is_entry_target = entry_targets.contains(&link.target_script)
                        || portal_target_nodes.contains(&target_node_id);
                    node.outgoing_ports.push(GraphPortData {
                        port_index,
                        source_script: script_path.clone(),
                        target_script: link.target_script.clone(),
                        target_node_id: target_node_id.clone(),
                        target_label: compact_target_label(&link.target_script),
                        condition_summary: link.condition.clone(),
                        via_calls: link.via_calls.clone(),
                        is_call: link.is_call,
                        conditional,
                        is_entry_target,
                    });

                    if !is_entry_target && script_to_node.contains_key(&link.target_script) {
                        edges.push(GraphEdge {
                            id: edges.len(),
                            source_node_id: node.id.clone(),
                            source_port_index: port_index,
                            target_node_id,
                            target_script: link.target_script.clone(),
                            conditional,
                            is_call: link.is_call,
                        });
                    }
                }
            }
        }
    }

    let mut graph = StoryGraph {
        nodes,
        edges,
        script_to_node,
    };

    compute_auto_layout(&mut graph, startup_script);

    // Reapply user-dragged positions for existing nodes.
    for node in &mut graph.nodes {
        if let Some(&pos) = preserved_positions.get(&node.id) {
            node.position = pos;
        }
    }

    graph
}

/// Builds a Level-2 drill-down Story Graph for a single route folder (e.g. `Home > RouteA`),
/// expanding all scripts inside that folder into standalone script cards with internal edges
/// and compact external target badges.
pub fn build_folder_subgraph(
    documents: &BTreeMap<String, String>,
    folder: &str,
    startup_script: &str,
) -> StoryGraph {
    let mut member_scripts: Vec<String> = documents
        .keys()
        .filter(|p| {
            p.ends_with(".hks")
                && !hiraku_ui::is_ui_source_path(p)
                && nested_story_folder(p).as_deref() == Some(folder)
        })
        .cloned()
        .collect();
    member_scripts.sort();

    let mut nodes = Vec::new();
    let mut script_to_node = BTreeMap::new();
    for path in &member_scripts {
        let node_id = format!("script:{path}");
        script_to_node.insert(path.clone(), node_id.clone());
        let src = documents.get(path).map(String::as_str).unwrap_or("");
        nodes.push(GraphNodeData {
            id: node_id,
            title: display_script_name(path),
            description: leading_description(src),
            kind: GraphNodeKind::Script { path: path.clone() },
            position: Vec2::ZERO,
            outgoing_ports: Vec::new(),
        });
    }

    let mut edges = Vec::new();
    for node in &mut nodes {
        let GraphNodeKind::Script { path } = &node.kind else {
            continue;
        };
        let src = documents.get(path).map(String::as_str).unwrap_or("");
        let links = extract_script_links(path, src);
        let mut seen = BTreeSet::new();
        for link in links {
            let dedup_key = (
                link.target_script.clone(),
                link.condition.clone(),
                link.is_call,
            );
            if !seen.insert(dedup_key) {
                continue;
            }
            let in_folder = script_to_node.contains_key(&link.target_script);
            let target_node_id = script_to_node
                .get(&link.target_script)
                .cloned()
                .unwrap_or_else(|| format!("external:{}", link.target_script));
            let port_index = node.outgoing_ports.len();
            let conditional = link.condition.is_some();
            // External cross-folder targets display as compact `goto <target>` badges (ghost chips)
            // without drawing broken wires across levels.
            let is_entry_target = !in_folder || link.target_script == startup_script;
            node.outgoing_ports.push(GraphPortData {
                port_index,
                source_script: path.clone(),
                target_script: link.target_script.clone(),
                target_node_id: target_node_id.clone(),
                target_label: compact_target_label(&link.target_script),
                condition_summary: link.condition.clone(),
                via_calls: link.via_calls.clone(),
                is_call: link.is_call,
                conditional,
                is_entry_target,
            });
            if in_folder && !is_entry_target {
                edges.push(GraphEdge {
                    id: edges.len(),
                    source_node_id: node.id.clone(),
                    source_port_index: port_index,
                    target_node_id,
                    target_script: link.target_script,
                    conditional,
                    is_call: link.is_call,
                });
            }
        }
    }

    // Prefer an explicit `entry.hks` inside the folder, then a script with 0 internal
    // incoming edges, falling back to the first script alphabetically.
    let incoming_targets: BTreeSet<&str> = edges.iter().map(|e| e.target_script.as_str()).collect();
    let root_script = member_scripts
        .iter()
        .find(|p| {
            Path::new(p)
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| stem.eq_ignore_ascii_case("entry"))
        })
        .or_else(|| {
            member_scripts
                .iter()
                .find(|p| !incoming_targets.contains(p.as_str()))
        })
        .or_else(|| member_scripts.first())
        .map(String::as_str)
        .unwrap_or(startup_script);
    let mut graph = StoryGraph {
        nodes,
        edges,
        script_to_node,
    };
    compute_auto_layout(&mut graph, root_script);
    graph
}

/// Computes a Sugiyama-style left-to-right layered DAG layout starting from `startup_script`,
/// using cycle-safe longest-path layering, multi-pass port-aware barycenter + adjacent-swap
/// crossing minimization, and parent-port-aligned vertical placement.
pub fn compute_auto_layout(graph: &mut StoryGraph, startup_script: &str) {
    let n = graph.nodes.len();
    if n == 0 {
        return;
    }

    let id_to_idx: BTreeMap<String, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, node)| (node.id.clone(), i))
        .collect();

    // 1. Collect all logical edges (for layering) and visible wire edges (for crossing minimization).
    // Logical edges include entry-target badges so `startup -> entry` orders left-to-right.
    let mut logical_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (u, node) in graph.nodes.iter().enumerate() {
        for port in &node.outgoing_ports {
            if let Some(&v) = id_to_idx.get(&port.target_node_id)
                && v != u
                && !logical_adj[u].contains(&v)
            {
                logical_adj[u].push(v);
            }
        }
    }

    // Visible port-indexed edges: (u, port_index, v).
    let mut visible_edges: Vec<(usize, usize, usize)> = Vec::new();
    for edge in &graph.edges {
        if let (Some(&u), Some(&v)) = (
            id_to_idx.get(&edge.source_node_id),
            id_to_idx.get(&edge.target_node_id),
        ) && u != v
        {
            visible_edges.push((u, edge.source_port_index, v));
        }
    }

    // 2. Break cycles via DFS from `startup_script` so layering operates on a strict DAG.
    let root_idx = graph
        .script_to_node
        .get(startup_script)
        .and_then(|id| id_to_idx.get(id).copied());

    let mut visit_state = vec![0u8; n]; // 0 = unvisited, 1 = on stack, 2 = done
    let mut dag_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut topo_rev: Vec<usize> = Vec::with_capacity(n);

    fn dfs_break_cycles(
        u: usize,
        logical_adj: &[Vec<usize>],
        visit_state: &mut [u8],
        dag_adj: &mut [Vec<usize>],
        topo_rev: &mut Vec<usize>,
    ) {
        visit_state[u] = 1;
        for &v in &logical_adj[u] {
            match visit_state[v] {
                0 => {
                    dag_adj[u].push(v);
                    dfs_break_cycles(v, logical_adj, visit_state, dag_adj, topo_rev);
                }
                2 => {
                    dag_adj[u].push(v);
                }
                _ => {
                    // Back-edge in a cycle: ignore for forward layering.
                }
            }
        }
        visit_state[u] = 2;
        topo_rev.push(u);
    }

    if let Some(root) = root_idx {
        dfs_break_cycles(root, &logical_adj, &mut visit_state, &mut dag_adj, &mut topo_rev);
    }
    // Visit any remaining nodes (e.g. disconnected scripts) starting from zero-indegree roots first.
    let mut indeg = vec![0usize; n];
    for edges_u in &logical_adj {
        for &v in edges_u {
            indeg[v] += 1;
        }
    }
    let mut start_order: Vec<usize> = (0..n).collect();
    start_order.sort_by_key(|&i| (indeg[i], i));
    for i in start_order {
        if visit_state[i] == 0 {
            dfs_break_cycles(i, &logical_adj, &mut visit_state, &mut dag_adj, &mut topo_rev);
        }
    }

    // 3. Longest-path layering on the cycle-free DAG.
    topo_rev.reverse();
    let mut col_of = vec![0usize; n];
    for &u in &topo_rev {
        for &v in &dag_adj[u] {
            if col_of[v] < col_of[u] + 1 {
                col_of[v] = col_of[u] + 1;
            }
        }
    }

    // Keep nodes that are completely unreachable from `root_idx` neatly separated if `root_idx` exists.
    if let Some(root) = root_idx {
        let mut reachable = vec![false; n];
        let mut q = VecDeque::new();
        reachable[root] = true;
        q.push_back(root);
        while let Some(u) = q.pop_front() {
            for &v in &logical_adj[u] {
                if !reachable[v] {
                    reachable[v] = true;
                    q.push_back(v);
                }
            }
        }
        let max_reach_col = (0..n)
            .filter(|&i| reachable[i])
            .map(|i| col_of[i])
            .max()
            .unwrap_or(0);
        for i in 0..n {
            if !reachable[i] {
                col_of[i] += max_reach_col + 1;
            }
        }
    }

    let max_col = col_of.iter().copied().max().unwrap_or(0);
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); max_col + 1];
    for (idx, &c) in col_of.iter().enumerate() {
        columns[c].push(idx);
    }

    // Build layout edges for ordering (prefer visible wires; fall back to logical edges when a node has none).
    let mut order_edges: Vec<(usize, usize, usize)> = visible_edges.clone();
    if order_edges.is_empty() {
        for (u, node) in graph.nodes.iter().enumerate() {
            for port in &node.outgoing_ports {
                if let Some(&v) = id_to_idx.get(&port.target_node_id)
                    && u != v
                    && col_of[u] < col_of[v]
                {
                    order_edges.push((u, port.port_index, v));
                }
            }
        }
    } else {
        // Only consider forward edges in crossing minimization to keep sweeps monotonic.
        order_edges.retain(|&(u, _, v)| col_of[u] < col_of[v]);
    }

    let port_counts: Vec<usize> = graph
        .nodes
        .iter()
        .map(|node| node.outgoing_ports.len().max(1))
        .collect();

    // Helper: compute current row rank inside each column.
    let compute_ranks = |cols: &[Vec<usize>]| -> Vec<usize> {
        let mut rank = vec![0usize; n];
        for col in cols {
            for (r, &node_idx) in col.iter().enumerate() {
                rank[node_idx] = r;
            }
        }
        rank
    };

    // Helper: count exact crossings involving column `col_idx` (with both left & right neighbors,
    // including same-source port-order crossings!).
    let crossings_for_column = |cols: &[Vec<usize>], col_idx: usize| -> usize {
        let rank = compute_ranks(cols);
        let mut incident: Vec<(f32, f32)> = Vec::new();
        let mut total = 0usize;

        // Incoming edges landing in `col_idx` from earlier columns.
        incident.clear();
        for &(u, p_idx, v) in &order_edges {
            if col_of[v] == col_idx {
                let src_y = rank[u] as f32 + (p_idx as f32 + 0.5) / port_counts[u] as f32;
                let dst_y = rank[v] as f32;
                incident.push((src_y, dst_y));
            }
        }
        for i in 0..incident.len() {
            for j in (i + 1)..incident.len() {
                let (s1, d1) = incident[i];
                let (s2, d2) = incident[j];
                if (s1 < s2 && d1 > d2) || (s1 > s2 && d1 < d2) {
                    total += 1;
                }
            }
        }

        // Outgoing edges leaving `col_idx` to later columns.
        incident.clear();
        for &(u, p_idx, v) in &order_edges {
            if col_of[u] == col_idx {
                let src_y = rank[u] as f32 + (p_idx as f32 + 0.5) / port_counts[u] as f32;
                let dst_y = rank[v] as f32;
                incident.push((src_y, dst_y));
            }
        }
        for i in 0..incident.len() {
            for j in (i + 1)..incident.len() {
                let (s1, d1) = incident[i];
                let (s2, d2) = incident[j];
                if (s1 < s2 && d1 > d2) || (s1 > s2 && d1 < d2) {
                    total += 1;
                }
            }
        }

        total
    };

    // 4. Multi-pass port-aware barycenter sweeps + bounded adjacent-swap refinement.
    for _pass in 0..4 {
        // Forward sweep: order each column by incoming source-port barycenter.
        for c in 1..=max_col {
            if columns[c].len() <= 1 {
                continue;
            }
            let rank = compute_ranks(&columns);
            let mut keyed: Vec<(f32, usize, usize)> = columns[c]
                .iter()
                .enumerate()
                .map(|(orig_pos, &v)| {
                    let mut sum = 0.0f32;
                    let mut cnt = 0usize;
                    for &(u, p_idx, dst) in &order_edges {
                        if dst == v {
                            sum += rank[u] as f32 + (p_idx as f32 + 0.5) / port_counts[u] as f32;
                            cnt += 1;
                        }
                    }
                    let key = if cnt > 0 {
                        sum / cnt as f32
                    } else {
                        orig_pos as f32
                    };
                    (key, orig_pos, v)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            columns[c] = keyed.into_iter().map(|(_, _, v)| v).collect();

            // Local adjacent-swap pass on moderately sized columns to eliminate remaining inversions.
            if columns[c].len() <= 32 {
                for _round in 0..2 {
                    let mut improved = false;
                    for i in 0..(columns[c].len() - 1) {
                        let before = crossings_for_column(&columns, c);
                        columns[c].swap(i, i + 1);
                        let after = crossings_for_column(&columns, c);
                        if after < before {
                            improved = true;
                        } else {
                            columns[c].swap(i, i + 1);
                        }
                    }
                    if !improved {
                        break;
                    }
                }
            }
        }

        // Backward sweep: order each column by outgoing target barycenter.
        for c in (0..max_col).rev() {
            if columns[c].len() <= 1 {
                continue;
            }
            let rank = compute_ranks(&columns);
            let mut keyed: Vec<(f32, usize, usize)> = columns[c]
                .iter()
                .enumerate()
                .map(|(orig_pos, &u)| {
                    let mut sum = 0.0f32;
                    let mut cnt = 0usize;
                    for &(src, _p_idx, v) in &order_edges {
                        if src == u {
                            sum += rank[v] as f32;
                            cnt += 1;
                        }
                    }
                    let key = if cnt > 0 {
                        sum / cnt as f32
                    } else {
                        orig_pos as f32
                    };
                    (key, orig_pos, u)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            columns[c] = keyed.into_iter().map(|(_, _, u)| u).collect();

            if columns[c].len() <= 32 {
                for _round in 0..2 {
                    let mut improved = false;
                    for i in 0..(columns[c].len() - 1) {
                        let before = crossings_for_column(&columns, c);
                        columns[c].swap(i, i + 1);
                        let after = crossings_for_column(&columns, c);
                        if after < before {
                            improved = true;
                        } else {
                            columns[c].swap(i, i + 1);
                        }
                    }
                    if !improved {
                        break;
                    }
                }
            }
        }
    }

    // 5. Port-aligned vertical placement with accurate node height estimates and overlap resolution.
    const COL_SPACING: f32 = 340.0;
    const BASE_X: f32 = 56.0;
    const BASE_Y: f32 = 72.0;
    const ROW_GAP: f32 = 38.0;

    let node_heights: Vec<f32> = graph
        .nodes
        .iter()
        .map(|node| {
            let wire_ports = node
                .outgoing_ports
                .iter()
                .filter(|p| !p.is_entry_target && !p.is_call)
                .count();
            let collapsed_badges = node
                .outgoing_ports
                .len()
                .saturating_sub(wire_ports)
                .min(7);
            let visible_ports = wire_ports + collapsed_badges;
            match &node.kind {
                GraphNodeKind::Script { .. } => 78.0 + visible_ports as f32 * 40.0,
                GraphNodeKind::Folder { scripts, .. } => {
                    let preview_rows = scripts.len().min(6) + usize::from(scripts.len() > 6);
                    78.0 + preview_rows as f32 * 30.0 + visible_ports as f32 * 40.0
                }
            }
        })
        .collect();

    let mut pos_y = vec![BASE_Y; n];

    for (c, col) in columns.iter().enumerate() {
        if col.is_empty() {
            continue;
        }
        // Compute desired top Y for each node in this column.
        let mut desired: Vec<f32> = Vec::with_capacity(col.len());
        let mut fallback_y = BASE_Y;
        for &v in col {
            let mut sum = 0.0f32;
            let mut cnt = 0usize;
            if c > 0 {
                for &(u, p_idx, dst) in &order_edges {
                    if dst == v && col_of[u] < c {
                        // Approximate output port vertical anchor on parent `u`.
                        let port_y = pos_y[u] + 68.0 + p_idx as f32 * 44.0;
                        sum += port_y - node_heights[v] * 0.25;
                        cnt += 1;
                    }
                }
            }
            let target_y = if cnt > 0 { sum / cnt as f32 } else { fallback_y };
            desired.push(target_y);
            fallback_y = target_y + node_heights[v] + ROW_GAP;
        }

        // Enforce strict non-overlapping top-to-bottom spacing in the column.
        let mut cursor_y = f32::NEG_INFINITY;
        for (i, &v) in col.iter().enumerate() {
            let y = if cursor_y.is_finite() {
                desired[i].max(cursor_y)
            } else {
                desired[i]
            };
            pos_y[v] = y;
            cursor_y = y + node_heights[v] + ROW_GAP;
        }

        // Gentle centering pass: if the column shifted downward during overlap resolution,
        // shift the whole column as a group toward the mean of its desired Ys.
        if c > 0 && col.len() > 1 {
            let mean_desired: f32 = desired.iter().sum::<f32>() / desired.len() as f32;
            let mean_actual: f32 =
                col.iter().map(|&v| pos_y[v]).sum::<f32>() / col.len() as f32;
            let shift = mean_desired - mean_actual;
            for &v in col {
                pos_y[v] += shift;
            }
        }
    }

    // Normalize Y so the topmost node always sits neatly at `BASE_Y`.
    let min_y = pos_y.iter().copied().fold(f32::INFINITY, f32::min);
    let y_shift = if min_y.is_finite() { BASE_Y - min_y } else { 0.0 };

    for (c, col) in columns.iter().enumerate() {
        let x = BASE_X + c as f32 * COL_SPACING;
        for &idx in col {
            graph.nodes[idx].position = Vec2::new(x, pos_y[idx] + y_shift);
        }
    }
}

fn extract_script_links(script_path: &str, source: &str) -> Vec<ExtractedLink> {
    if !source.contains("story.goto") && !source.contains("story.call") {
        return Vec::new();
    }
    let Ok(program) = hiraku_script::parse_program(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut conditions = Vec::new();
    for stmt in &program.statements {
        walk_stmt_links(script_path, source, stmt, &mut conditions, &mut out);
    }
    out
}

fn walk_stmt_links(
    script_path: &str,
    source: &str,
    stmt: &Stmt,
    conditions: &mut Vec<String>,
    out: &mut Vec<ExtractedLink>,
) {
    match stmt {
        Stmt::Expr(expr) => walk_expr_links(script_path, source, expr, conditions, out),
        Stmt::If {
            condition,
            then_block,
            else_block,
            ..
        } => {
            let cond_text = source
                .get(condition.span.start..condition.span.end)
                .unwrap_or("condition")
                .trim();
            conditions.push(format!("if {cond_text}"));
            for s in &then_block.statements {
                walk_stmt_links(script_path, source, s, conditions, out);
            }
            conditions.pop();
            if let Some(eb) = else_block {
                // Flatten `else { if ... }` chains so labels read `if cond` instead of `else & if cond`.
                if eb.statements.len() == 1 && matches!(eb.statements[0], Stmt::If { .. }) {
                    walk_stmt_links(script_path, source, &eb.statements[0], conditions, out);
                } else {
                    conditions.push("else".to_string());
                    for s in &eb.statements {
                        walk_stmt_links(script_path, source, s, conditions, out);
                    }
                    conditions.pop();
                }
            }
        }
        Stmt::While {
            condition, body, ..
        } => {
            let conditional_loop = !matches!(condition.kind, ExprKind::Bool(true));
            if conditional_loop {
                let cond_text = source
                    .get(condition.span.start..condition.span.end)
                    .unwrap_or("condition")
                    .trim();
                conditions.push(format!("while {cond_text}"));
            }
            for s in &body.statements {
                walk_stmt_links(script_path, source, s, conditions, out);
            }
            if conditional_loop {
                conditions.pop();
            }
        }
        Stmt::Function { body, .. } => {
            for s in &body.statements {
                walk_stmt_links(script_path, source, s, conditions, out);
            }
        }
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } => {
            walk_expr_links(script_path, source, value, conditions, out);
        }
        Stmt::Global {
            value: Some(value), ..
        } => {
            walk_expr_links(script_path, source, value, conditions, out);
        }
        Stmt::Return {
            value: Some(value), ..
        } => walk_expr_links(script_path, source, value, conditions, out),
        _ => {}
    }
}

fn walk_expr_links(
    script_path: &str,
    source: &str,
    expr: &Expr,
    conditions: &mut Vec<String>,
    out: &mut Vec<ExtractedLink>,
) {
    match &expr.kind {
        ExprKind::Call {
            callee,
            arguments,
            trailing_block,
            ..
        } => {
            let name = expr_callee_name(callee);
            if name == "story.goto" || name == "story.call" {
                if let Some(first) = arguments.first()
                    && let ExprKind::String { value, .. } = &first.value.kind
                {
                    let resolved = resolve_relative_script(script_path, value);
                    let condition = if conditions.is_empty() {
                        None
                    } else {
                        Some(conditions.join(" & "))
                    };
                    out.push(ExtractedLink {
                        target_script: resolved,
                        condition,
                        via_calls: Vec::new(),
                        is_call: name == "story.call",
                    });
                }
            } else if name == "option" {
                let label = arguments
                    .first()
                    .and_then(|a| match &a.value.kind {
                        ExprKind::String { value, .. } => Some(value.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "...".to_string());
                conditions.push(format!("if choice {label}"));
                let mut opt_links = Vec::new();
                if let Some(block) = trailing_block {
                    for s in &block.statements {
                        walk_stmt_links(script_path, source, s, conditions, &mut opt_links);
                    }
                }
                conditions.pop();

                // Aggregate per-option links so a single `option` with multiple `story.call` + `story.goto`
                // collapses cleanly into 1 primary exit port instead of exploding into many parallel wires.
                let mut real_gotos = Vec::new();
                let mut calls = Vec::new();
                let mut self_gotos = Vec::new();
                for link in opt_links {
                    if link.is_call {
                        if link.target_script != script_path {
                            calls.push(link);
                        }
                    } else if link.target_script != script_path {
                        real_gotos.push(link);
                    } else {
                        self_gotos.push(link);
                    }
                }

                if !real_gotos.is_empty() {
                    let mut folded_calls = Vec::new();
                    for c in &calls {
                        let lbl = compact_target_label(&c.target_script);
                        if !folded_calls.contains(&lbl) {
                            folded_calls.push(lbl);
                        }
                        for extra in &c.via_calls {
                            if !folded_calls.contains(extra) {
                                folded_calls.push(extra.clone());
                            }
                        }
                    }
                    for mut g in real_gotos {
                        for lbl in &folded_calls {
                            if !g.via_calls.contains(lbl) {
                                g.via_calls.push(lbl.clone());
                            }
                        }
                        out.push(g);
                    }
                } else if !calls.is_empty() {
                    let mut primary = calls.remove(0);
                    for extra_call in calls {
                        let lbl = compact_target_label(&extra_call.target_script);
                        if lbl != compact_target_label(&primary.target_script)
                            && !primary.via_calls.contains(&lbl)
                        {
                            primary.via_calls.push(lbl);
                        }
                        for nested in extra_call.via_calls {
                            if !primary.via_calls.contains(&nested) {
                                primary.via_calls.push(nested);
                            }
                        }
                    }
                    out.push(primary);
                } else {
                    out.extend(self_gotos);
                }
                return;
            } else if let ExprKind::Member { object, name: method } = &callee.kind
                && method == "enable"
                && matches!(object.kind, ExprKind::Call { .. })
            {
                let cond_text = arguments
                    .first()
                    .and_then(|a| source.get(a.value.span.start..a.value.span.end))
                    .map(str::trim)
                    .unwrap_or("");
                if !cond_text.is_empty() {
                    conditions.push(format!("if {cond_text}"));
                }
                walk_expr_links(script_path, source, object, conditions, out);
                if !cond_text.is_empty() {
                    conditions.pop();
                }
                return;
            }

            walk_expr_links(script_path, source, callee, conditions, out);
            for arg in arguments {
                walk_expr_links(script_path, source, &arg.value, conditions, out);
            }
            if let Some(block) = trailing_block {
                for s in &block.statements {
                    walk_stmt_links(script_path, source, s, conditions, out);
                }
            }
        }
        ExprKind::Block(block) => {
            for s in &block.statements {
                walk_stmt_links(script_path, source, s, conditions, out);
            }
        }
        ExprKind::When { value, arms } => {
            walk_expr_links(script_path, source, value, conditions, out);
            for arm in arms {
                conditions.push(format!("when {}", arm.variant));
                for s in &arm.body.statements {
                    walk_stmt_links(script_path, source, s, conditions, out);
                }
                conditions.pop();
            }
        }
        ExprKind::Binary { left, right, .. } => {
            walk_expr_links(script_path, source, left, conditions, out);
            walk_expr_links(script_path, source, right, conditions, out);
        }
        ExprKind::Lambda { body, .. } => {
            for s in &body.statements {
                walk_stmt_links(script_path, source, s, conditions, out);
            }
        }
        ExprKind::Member { object, .. }
        | ExprKind::SafeMember { object, .. }
        | ExprKind::NonNull(object)
        | ExprKind::Cast { value: object, .. }
        | ExprKind::UnaryMinus(object)
        | ExprKind::Not(object) => {
            walk_expr_links(script_path, source, object, conditions, out);
        }
        ExprKind::Elvis { value, fallback } => {
            walk_expr_links(script_path, source, value, conditions, out);
            walk_expr_links(script_path, source, fallback, conditions, out);
        }
        ExprKind::Tuple(items) | ExprKind::List(items) => {
            for item in items {
                walk_expr_links(script_path, source, item, conditions, out);
            }
        }
        ExprKind::StructLiteral(fields) | ExprKind::TypedStructLiteral { fields, .. } => {
            for field in fields {
                walk_expr_links(script_path, source, &field.value, conditions, out);
            }
        }
        _ => {}
    }
}

fn expr_callee_name(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Ident(name) => name.clone(),
        ExprKind::Member { object, name } => {
            let prefix = expr_callee_name(object);
            if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            }
        }
        _ => String::new(),
    }
}

pub fn resolve_relative_script(from_script: &str, target: &str) -> String {
    if let Some(res) = target.strip_prefix("res:/") {
        return normalize_rel_path(Path::new(res.trim_start_matches('/')));
    }
    let target_clean = target.trim_start_matches("./");
    if target_clean.starts_with('/') {
        return normalize_rel_path(Path::new(target_clean.trim_start_matches('/')));
    }
    let base = Path::new(from_script)
        .parent()
        .unwrap_or_else(|| Path::new(""));
    normalize_rel_path(&base.join(target_clean))
}

fn normalize_rel_path(path: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(os) => parts.push(os.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    parts.join("/")
}

pub fn nested_story_folder(path: &str) -> Option<String> {
    let trimmed = path.strip_prefix("scripts/").unwrap_or(path);
    let parent = Path::new(trimmed).parent()?;
    let parent_str = parent.to_string_lossy();
    if parent_str.is_empty() {
        None
    } else {
        Some(parent_str.into_owned())
    }
}

pub fn display_script_name(path: &str) -> String {
    let file_name = Path::new(path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(path);
    if file_name == "startup" {
        "Init (startup)".to_string()
    } else {
        capitalize_snake(file_name)
    }
}

fn pretty_folder_title(folder: &str) -> String {
    folder
        .split('/')
        .map(capitalize_snake)
        .collect::<Vec<_>>()
        .join("/")
}

fn compact_target_label(path: &str) -> String {
    let trimmed = path
        .strip_prefix("scripts/")
        .unwrap_or(path)
        .trim_end_matches(".hks");
    trimmed
        .split('/')
        .map(capitalize_snake)
        .collect::<Vec<_>>()
        .join("/")
}

fn capitalize_snake(s: &str) -> String {
    s.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<String>()
}

fn leading_description(source: &str) -> String {
    let lines: Vec<String> = source
        .lines()
        .take(3)
        .take_while(|l| l.trim().starts_with("//"))
        .map(|l| l.trim().trim_start_matches("//").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        "Story script".to_string()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_subfolders_and_marks_choice_edges_conditional() {
        let mut docs = BTreeMap::new();
        docs.insert(
            "startup.hks".into(),
            "// Boot\nstory.goto(\"scripts/entry.hks\")\n".into(),
        );
        docs.insert(
            "scripts/entry.hks".into(),
            "choice {\n    option(\"A\") { story.goto(\"route_a/day1.hks\") }\n}\n".into(),
        );
        docs.insert(
            "scripts/route_a/day1.hks".into(),
            "story.goto(\"day2.hks\")\n".into(),
        );
        docs.insert(
            "scripts/route_a/day2.hks".into(),
            "story.goto(\"../entry.hks\")\n".into(),
        );

        let graph = build_story_graph(&docs, "startup.hks", &BTreeMap::new());
        assert!(graph.node("folder:route_a").is_some());
        assert!(graph.node("script:startup.hks").is_some());
        assert!(graph.node("script:scripts/entry.hks").is_some());

        // Transitions targeting `scripts/entry.hks` (startup -> entry and route_a/day2 -> entry)
        // are marked `is_entry_target` and do not draw outgoing wires.
        let startup_node = graph.node("script:startup.hks").expect("startup node");
        assert_eq!(startup_node.outgoing_ports.len(), 1);
        assert!(startup_node.outgoing_ports[0].is_entry_target);
        assert!(
            !graph.edges.iter().any(|e| e.source_node_id == "script:startup.hks"),
            "to-entry node should not emit an outgoing wire"
        );

        let route_a_node = graph.node("folder:route_a").expect("route_a node");
        assert!(
            route_a_node
                .outgoing_ports
                .iter()
                .any(|p| p.target_script == "scripts/entry.hks" && p.is_entry_target)
        );
        assert!(
            !graph.edges.iter().any(|e| e.target_script == "scripts/entry.hks"),
            "no wire should target entry script"
        );

        // Choice edge from entry -> route_a should be dashed (conditional = true).
        let choice_edge = graph
            .edges
            .iter()
            .find(|e| e.source_node_id == "script:scripts/entry.hks")
            .expect("choice edge");
        assert!(choice_edge.conditional);
        assert!(!choice_edge.is_call);
        assert_eq!(choice_edge.target_node_id, "folder:route_a");
    }

    #[test]
    fn distinguishes_direct_goto_conditional_goto_and_story_call() {
        let mut docs = BTreeMap::new();
        docs.insert(
            "startup.hks".into(),
            r#"
while true {
    let action = ui.open(.title, .{})
    if action == "start" {
        story.goto("scripts/main.hks")
    } else {
        if action == "extra" {
            story.call("scripts/extra.hks")
        }
    }
}
"#
            .into(),
        );
        docs.insert(
            "scripts/main.hks".into(),
            "story.call(\"extra.hks\")\nstory.goto(\"ending.hks\")\n".into(),
        );
        docs.insert("scripts/extra.hks".into(), "log(\"extra\")\n".into());
        docs.insert("scripts/ending.hks".into(), "log(\"end\")\n".into());

        let graph = build_story_graph(&docs, "startup.hks", &BTreeMap::new());

        let start_edge = graph
            .edges
            .iter()
            .find(|e| {
                e.source_node_id == "script:startup.hks"
                    && e.target_script == "scripts/main.hks"
            })
            .expect("conditional start goto");
        assert!(start_edge.conditional);
        assert!(!start_edge.is_call);

        let extra_call = graph
            .edges
            .iter()
            .find(|e| {
                e.source_node_id == "script:startup.hks"
                    && e.target_script == "scripts/extra.hks"
            })
            .expect("conditional extra call");
        assert!(extra_call.conditional);
        assert!(extra_call.is_call);

        let direct_call = graph
            .edges
            .iter()
            .find(|e| {
                e.source_node_id == "script:scripts/main.hks"
                    && e.target_script == "scripts/extra.hks"
            })
            .expect("direct call");
        assert!(!direct_call.conditional);
        assert!(direct_call.is_call);

        let direct_goto = graph
            .edges
            .iter()
            .find(|e| {
                e.source_node_id == "script:scripts/main.hks"
                    && e.target_script == "scripts/ending.hks"
            })
            .expect("direct goto");
        assert!(!direct_goto.conditional);
        assert!(!direct_goto.is_call);
    }

    #[test]
    fn auto_layout_orders_fanout_and_untangles_bipartite_crossings() {
        let mut docs = BTreeMap::new();
        docs.insert("startup.hks".into(), "story.goto(\"scripts/hub.hks\")\n".into());
        // Hub branches to z_branch (port 0) and a_branch (port 1) — alphabetical order would cross!
        docs.insert(
            "scripts/hub.hks".into(),
            r#"choice {
    option("Top Branch") {
        story.goto("z_branch.hks")
    }
    option("Bottom Branch") {
        story.goto("a_branch.hks")
    }
}
"#
            .into(),
        );
        // z_branch goes to end_a, a_branch goes to end_z — also reversed alphabetically!
        docs.insert("scripts/z_branch.hks".into(), "story.goto(\"end_a.hks\")\n".into());
        docs.insert("scripts/a_branch.hks".into(), "story.goto(\"end_z.hks\")\n".into());
        docs.insert("scripts/end_a.hks".into(), "\"Narrator\": \"End A\"\n".into());
        docs.insert("scripts/end_z.hks".into(), "\"Narrator\": \"End Z\"\n".into());

        let graph = build_story_graph(&docs, "startup.hks", &BTreeMap::new());
        let y_of = |script: &str| {
            let id = graph.node_for_script(script).unwrap();
            graph.node(id).unwrap().position.y
        };
        assert!(
            y_of("scripts/z_branch.hks") < y_of("scripts/a_branch.hks"),
            "port 0 target (z_branch) must sit above port 1 target (a_branch): {} vs {}",
            y_of("scripts/z_branch.hks"),
            y_of("scripts/a_branch.hks"),
        );
        assert!(
            y_of("scripts/end_a.hks") < y_of("scripts/end_z.hks"),
            "end_a (from top branch) must sit above end_z (from bottom branch): {} vs {}",
            y_of("scripts/end_a.hks"),
            y_of("scripts/end_z.hks"),
        );
    }

    #[test]
    fn option_folds_multiple_calls_into_primary_goto_and_demotes_high_indegree_portal() {
        let mut docs = BTreeMap::new();
        docs.insert("startup.hks".into(), "story.goto(\"scripts/hub.hks\")\n".into());
        docs.insert(
            "scripts/hub.hks".into(),
            r#"choice {
    option("Complex Branch") {
        story.call("fx.hks")
        story.call("shop.hks")
        story.goto("next.hks")
    }
    option("Calls Only") {
        story.call("fx.hks")
        story.call("shop.hks")
    }
}
"#
            .into(),
        );
        docs.insert("scripts/fx.hks".into(), "\"N\": \"fx\"\n".into());
        docs.insert("scripts/shop.hks".into(), "\"N\": \"shop\"\n".into());
        docs.insert("scripts/next.hks".into(), "story.call(\"common.hks\")\n".into());
        docs.insert("scripts/s1.hks".into(), "story.call(\"common.hks\")\n".into());
        docs.insert("scripts/s2.hks".into(), "story.call(\"common.hks\")\n".into());
        docs.insert("scripts/s3.hks".into(), "story.call(\"common.hks\")\n".into());
        docs.insert("scripts/common.hks".into(), "\"N\": \"shared utility\"\n".into());

        let graph = build_story_graph(&docs, "startup.hks", &BTreeMap::new());

        let hub = graph.node("script:scripts/hub.hks").expect("hub node");
        // Option 1 folds fx + shop into `-> next`, Option 2 folds shop into `call fx`: 2 ports total!
        assert_eq!(hub.outgoing_ports.len(), 2, "ports: {:?}", hub.outgoing_ports);
        assert_eq!(hub.outgoing_ports[0].target_script, "scripts/next.hks");
        assert!(!hub.outgoing_ports[0].is_call);
        assert_eq!(hub.outgoing_ports[0].via_calls, vec!["Fx", "Shop"]);
        assert_eq!(hub.outgoing_ports[1].target_script, "scripts/fx.hks");
        assert!(hub.outgoing_ports[1].is_call);
        assert_eq!(hub.outgoing_ports[1].via_calls, vec!["Shop"]);

        // `common.hks` is referenced by 4 distinct source nodes (next, s1, s2, s3) -> auto-portal!
        let s1 = graph.node("script:scripts/s1.hks").expect("s1");
        assert!(s1.outgoing_ports[0].is_entry_target);
        assert!(
            !graph
                .edges
                .iter()
                .any(|e| e.target_script == "scripts/common.hks"),
            "high-indegree common.hks should be demoted to portal badges with no spiderweb wires"
        );
    }

    #[test]
    fn nested_chapter_entry_keeps_wire_and_folder_dedups_duplicate_cross_folder_ports() {
        let mut docs = BTreeMap::new();
        docs.insert("startup.hks".into(), "story.goto(\"system.hks\")\n".into());
        docs.insert(
            "system.hks".into(),
            "story.goto(\"scripts/chapter01/entry.hks\")\n".into(),
        );
        docs.insert(
            "scripts/chapter01/entry.hks".into(),
            "story.call(\"adv01.hks\")\n".into(),
        );
        docs.insert(
            "scripts/chapter01/adv01.hks".into(),
            "story.goto(\"../chapter02/adv01.hks\")\n".into(),
        );
        docs.insert(
            "scripts/chapter01/bad01.hks".into(),
            "story.goto(\"../common/bad-end.hks\")\n".into(),
        );
        docs.insert(
            "scripts/chapter01/bad02.hks".into(),
            "story.goto(\"../common/bad-end.hks\")\n".into(),
        );
        docs.insert("scripts/chapter02/adv01.hks".into(), "\"N\": \"ch2\"\n".into());
        docs.insert("scripts/common/bad-end.hks".into(), "\"N\": \"bad\"\n".into());

        let graph = build_story_graph(&docs, "startup.hks", &BTreeMap::new());
        // `system.hks` -> `scripts/chapter01/entry.hks` must keep its wire (not demoted to entry portal).
        assert!(
            graph
                .edges
                .iter()
                .any(|e| e.source_node_id == "script:system.hks"
                    && e.target_node_id == "folder:chapter01"),
            "nested chapter entry.hks must keep incoming wire; edges={:?}",
            graph.edges
        );
        // `bad01` and `bad02` inside `chapter01` both going to `common/bad-end.hks` collapse to 1 port!
        let ch1 = graph.node("folder:chapter01").expect("chapter01 folder");
        let bad_ports = ch1
            .outgoing_ports
            .iter()
            .filter(|p| p.target_script == "scripts/common/bad-end.hks")
            .count();
        assert_eq!(bad_ports, 1, "duplicate cross-folder ports should collapse on Folder card");
    }
}
