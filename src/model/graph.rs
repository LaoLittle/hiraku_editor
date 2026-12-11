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
use hiraku_script::ast::{BinaryOp, Expr, ExprKind, Stmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BasicBlockKind {
    Sequence,
    Branch,
    Choice,
    Loop,
    Exit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GraphNodeKind {
    Script {
        path: String,
    },
    Folder {
        folder: String,
        scripts: Vec<String>,
    },
    Block {
        script_path: String,
        block_kind: BasicBlockKind,
        start_line: usize,
        end_line: usize,
        statement_count: usize,
        preview_lines: Vec<String>,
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
    /// True when this edge is part of a folded sequential `story.call` playlist chain
    /// (e.g. `entry ⇢ adv01 ⇢ adv02 ⇢ ...`) and should remain visible by default.
    pub is_sequence_chain: bool,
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
    pub is_sequence_chain: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreachableCodeWarning {
    pub path: String,
    pub line: usize,
    pub message: String,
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

    /// Returns the narrowest Script-level Basic Block node covering `line` (1-indexed).
    pub fn block_for_line(&self, line: usize) -> Option<&str> {
        self.nodes
            .iter()
            .filter_map(|n| match &n.kind {
                GraphNodeKind::Block {
                    start_line,
                    end_line,
                    ..
                } if line >= *start_line && line <= *end_line => {
                    Some((end_line.saturating_sub(*start_line), n.id.as_str()))
                }
                _ => None,
            })
            .min_by_key(|(span_len, _)| *span_len)
            .map(|(_, id)| id)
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

    // 1. Compute interprocedural may-return reachability and extract AST transitions up front
    //    so Folder cards can order their inline script previews in CFG execution order.
    let may_return = compute_script_may_return(documents);
    let mut raw_links_by_script: BTreeMap<String, Vec<ExtractedLink>> = BTreeMap::new();
    for path in &story_paths {
        let src = documents.get(path).map(String::as_str).unwrap_or("");
        let links = extract_script_links(path, src, &may_return);
        raw_links_by_script.insert(path.clone(), links);
    }

    // Track scripts referenced from outside their own folder so CFG ordering knows true folder entries.
    let mut externally_entered: BTreeSet<String> = BTreeSet::new();
    for (src_path, links) in &raw_links_by_script {
        let src_folder = nested_story_folder(src_path);
        for link in links {
            let dst_folder = nested_story_folder(&link.target_script);
            if dst_folder.is_some() && dst_folder != src_folder {
                externally_entered.insert(link.target_script.clone());
            }
        }
    }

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

    // 2. Standalone script nodes.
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

    // 3. Folder group nodes (scripts ordered by cycle-safe CFG execution order).
    for (folder, raw_scripts) in folder_groups {
        let scripts = order_folder_scripts_by_cfg(
            raw_scripts,
            &raw_links_by_script,
            &externally_entered,
            startup_script,
        );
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

    let mut edges: Vec<GraphEdge> = Vec::new();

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
            GraphNodeKind::Block { script_path, .. } => vec![script_path.as_str()],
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
            GraphNodeKind::Block { script_path, .. } => vec![script_path.clone()],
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
                        is_sequence_chain: false,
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
                            is_sequence_chain: false,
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
/// expanding all scripts inside that folder into standalone script cards with internal edges,
/// sequential `story.call` playlist chains (`entry ⇢ adv01 ⇢ adv02 ⇢ ...`), and compact
/// external target badges.
pub fn build_folder_subgraph(
    documents: &BTreeMap<String, String>,
    folder: &str,
    startup_script: &str,
    may_return: &BTreeMap<String, bool>,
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
    let mut script_to_idx = BTreeMap::new();
    for path in &member_scripts {
        let node_id = format!("script:{path}");
        script_to_node.insert(path.clone(), node_id.clone());
        script_to_idx.insert(path.clone(), nodes.len());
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

    // Extract reachable links per member script once so we can fold sequential `story.call` runs
    // cleanly before creating edges.
    let mut links_by_script: BTreeMap<String, Vec<ExtractedLink>> = BTreeMap::new();
    for path in &member_scripts {
        let src = documents.get(path).map(String::as_str).unwrap_or("");
        links_by_script.insert(path.clone(), extract_script_links(path, src, may_return));
    }

    // Option A: Fold consecutive unconditional in-folder `story.call(S1); story.call(S2); ...`
    // sequences into a clean linear execution chain (`driver ⇢ S1 ⇢ S2 ⇢ ... ⇢ Sk`) instead of
    // a cluttered 1-to-N star explosion.
    // Note: because `extract_script_links` already stops after any non-returning `story.call`
    // (`may_return[target] == false`), the chain stops accurately at diverging callees.
    struct ChainHop {
        from_script: String,
        to_script: String,
        step_label: String,
    }
    let mut folded_star_calls: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut chain_hops: Vec<ChainHop> = Vec::new();
    for path in &member_scripts {
        let Some(links) = links_by_script.get(path) else {
            continue;
        };
        let mut idx = 0usize;
        while idx < links.len() {
            // Collect a maximal contiguous run of unconditional in-folder `story.call` links.
            let mut run: Vec<String> = Vec::new();
            let mut seen_in_run: BTreeSet<String> = BTreeSet::new();
            while idx < links.len() {
                let link = &links[idx];
                if link.is_call
                    && link.condition.is_none()
                    && link.target_script != *path
                    && link.target_script != startup_script
                    && script_to_node.contains_key(&link.target_script)
                    && seen_in_run.insert(link.target_script.clone())
                {
                    run.push(link.target_script.clone());
                    idx += 1;
                } else {
                    break;
                }
            }
            if run.len() >= 2 {
                let driver_label = display_script_name(path);
                let suppressed = folded_star_calls.entry(path.clone()).or_default();
                for target in &run {
                    suppressed.insert(target.clone());
                }
                // Connect driver -> first scene, then each scene -> next scene in call order.
                chain_hops.push(ChainHop {
                    from_script: path.clone(),
                    to_script: run[0].clone(),
                    step_label: format!("#1 ({driver_label})"),
                });
                for step in 0..run.len() - 1 {
                    let from_s = &run[step];
                    let to_s = &run[step + 1];
                    // If `from_s` already explicitly `goto`s `to_s`, don't duplicate it with a chain hop.
                    let already_gotos = links_by_script.get(from_s).is_some_and(|fl| {
                        fl.iter().any(|l| !l.is_call && l.target_script == *to_s)
                    });
                    if !already_gotos {
                        chain_hops.push(ChainHop {
                            from_script: from_s.clone(),
                            to_script: to_s.clone(),
                            step_label: format!("#{} ({driver_label})", step + 2),
                        });
                    }
                }
            } else if run.is_empty() {
                idx += 1;
            }
        }
    }

    let mut edges = Vec::new();
    for node in &mut nodes {
        let GraphNodeKind::Script { path } = &node.kind else {
            continue;
        };
        let Some(links) = links_by_script.get(path) else {
            continue;
        };
        let suppressed = folded_star_calls.get(path);
        let mut seen = BTreeSet::new();
        for link in links {
            if link.is_call
                && link.condition.is_none()
                && suppressed.is_some_and(|s| s.contains(&link.target_script))
            {
                continue;
            }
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
                is_sequence_chain: false,
                conditional,
                is_entry_target,
            });
            if in_folder && !is_entry_target {
                edges.push(GraphEdge {
                    id: edges.len(),
                    source_node_id: node.id.clone(),
                    source_port_index: port_index,
                    target_node_id,
                    target_script: link.target_script.clone(),
                    conditional,
                    is_call: link.is_call,
                    is_sequence_chain: false,
                });
            }
        }
    }

    // Materialize folded sequential `story.call` chain hops onto their source cards.
    for hop in chain_hops {
        let Some(&from_idx) = script_to_idx.get(&hop.from_script) else {
            continue;
        };
        let Some(target_node_id) = script_to_node.get(&hop.to_script).cloned() else {
            continue;
        };
        let node = &mut nodes[from_idx];
        let port_index = node.outgoing_ports.len();
        node.outgoing_ports.push(GraphPortData {
            port_index,
            source_script: hop.from_script,
            target_script: hop.to_script.clone(),
            target_node_id: target_node_id.clone(),
            target_label: compact_target_label(&hop.to_script),
            condition_summary: Some(hop.step_label),
            via_calls: Vec::new(),
            is_call: true,
            is_sequence_chain: true,
            conditional: false,
            is_entry_target: false,
        });
        edges.push(GraphEdge {
            id: edges.len(),
            source_node_id: node.id.clone(),
            source_port_index: port_index,
            target_node_id,
            target_script: hop.to_script,
            conditional: false,
            is_call: true,
            is_sequence_chain: true,
        });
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

/// Builds a Level-3 Semantic Basic Block / Control-Flow Graph for a single `.hks` script.
///
/// - Linear sequences of commands merge into compact `Sequence` blocks with line ranges & previews.
/// - `choice { option(...) { ... } }`, `if / else if / else`, and `while` form structured branch/loop
///   blocks with converging edges into subsequent statements.
/// - When `expand_all_ifs == false`, small pure-state `if` blocks (<= 3 inner statements with no
///   dialogue, choice, loop, or navigation) stay folded inside their enclosing `Sequence` block so
///   real-world scripts stay readable instead of exploding into tiny flag-check boxes.
pub fn build_script_cfg_graph(
    script_path: &str,
    source: &str,
    expand_all_ifs: bool,
    may_return: &BTreeMap<String, bool>,
) -> StoryGraph {
    let mut builder = ScriptCfgBuilder::new(script_path, source, expand_all_ifs, may_return);
    match hiraku_script::parse_program(source) {
        Ok(program) => {
            if program.statements.is_empty() {
                builder.push_empty_placeholder("Empty script");
            } else {
                let _exits = builder.build_stmts(&program.statements, Vec::new());
                if builder.nodes.is_empty() {
                    builder.push_empty_placeholder("No executable statements");
                }
            }
        }
        Err(_) => {
            builder.push_empty_placeholder("Parse error — switch to Code view to inspect");
        }
    }

    let mut graph = StoryGraph {
        nodes: builder.nodes,
        edges: builder.edges,
        script_to_node: BTreeMap::new(),
    };
    compute_auto_layout(&mut graph, script_path);
    graph
}

struct CfgLineIndex {
    starts: Vec<usize>,
}

impl CfgLineIndex {
    fn new(source: &str) -> Self {
        let mut starts = vec![0usize];
        for (i, &b) in source.as_bytes().iter().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        Self { starts }
    }

    fn line_at(&self, byte_offset: usize) -> usize {
        self.starts.partition_point(|&s| s <= byte_offset).max(1)
    }
}

#[derive(Clone, Debug)]
struct PendingExit {
    from_node: usize,
    label: String,
    condition: Option<String>,
    conditional: bool,
    is_call: bool,
}

struct ScriptCfgBuilder<'a> {
    script_path: &'a str,
    source: &'a str,
    lines: CfgLineIndex,
    expand_all_ifs: bool,
    may_return: &'a BTreeMap<String, bool>,
    nodes: Vec<GraphNodeData>,
    edges: Vec<GraphEdge>,
    seq_counter: usize,
    branch_counter: usize,
    choice_counter: usize,
    loop_counter: usize,
}

impl<'a> ScriptCfgBuilder<'a> {
    fn new(
        script_path: &'a str,
        source: &'a str,
        expand_all_ifs: bool,
        may_return: &'a BTreeMap<String, bool>,
    ) -> Self {
        Self {
            script_path,
            source,
            lines: CfgLineIndex::new(source),
            expand_all_ifs,
            may_return,
            nodes: Vec::new(),
            edges: Vec::new(),
            seq_counter: 0,
            branch_counter: 0,
            choice_counter: 0,
            loop_counter: 0,
        }
    }

    fn push_empty_placeholder(&mut self, desc: &str) {
        self.nodes.push(GraphNodeData {
            id: "block:0".to_string(),
            title: display_script_name(self.script_path),
            description: desc.to_string(),
            kind: GraphNodeKind::Block {
                script_path: self.script_path.to_string(),
                block_kind: BasicBlockKind::Sequence,
                start_line: 1,
                end_line: 1,
                statement_count: 0,
                preview_lines: Vec::new(),
            },
            position: Vec2::ZERO,
            outgoing_ports: Vec::new(),
        });
    }

    fn add_block(
        &mut self,
        title: String,
        description: String,
        block_kind: BasicBlockKind,
        start_line: usize,
        end_line: usize,
        statement_count: usize,
        preview_lines: Vec<String>,
    ) -> usize {
        let idx = self.nodes.len();
        self.nodes.push(GraphNodeData {
            id: format!("block:{idx}"),
            title,
            description,
            kind: GraphNodeKind::Block {
                script_path: self.script_path.to_string(),
                block_kind,
                start_line,
                end_line: end_line.max(start_line),
                statement_count,
                preview_lines,
            },
            position: Vec2::ZERO,
            outgoing_ports: Vec::new(),
        });
        idx
    }

    fn connect_exit(&mut self, exit: PendingExit, target_node: usize) {
        let source_node_id = self.nodes[exit.from_node].id.clone();
        let target_node_id = self.nodes[target_node].id.clone();
        let port_index = self.nodes[exit.from_node].outgoing_ports.len();
        self.nodes[exit.from_node]
            .outgoing_ports
            .push(GraphPortData {
                port_index,
                source_script: self.script_path.to_string(),
                target_script: target_node_id.clone(),
                target_node_id: target_node_id.clone(),
                target_label: exit.label,
                condition_summary: exit.condition,
                via_calls: Vec::new(),
                is_call: exit.is_call,
                is_sequence_chain: false,
                conditional: exit.conditional,
                is_entry_target: false,
            });
        self.edges.push(GraphEdge {
            id: self.edges.len(),
            source_node_id,
            source_port_index: port_index,
            target_node_id: target_node_id.clone(),
            target_script: target_node_id,
            conditional: exit.conditional,
            is_call: exit.is_call,
            is_sequence_chain: false,
        });
    }

    fn connect_all(&mut self, incoming: Vec<PendingExit>, target_node: usize) {
        for exit in incoming {
            self.connect_exit(exit, target_node);
        }
    }

    fn add_external_portal(
        &mut self,
        node_idx: usize,
        target_script: String,
        is_call: bool,
        condition: Option<String>,
    ) {
        let already = self.nodes[node_idx].outgoing_ports.iter().any(|p| {
            p.is_entry_target && p.target_script == target_script && p.is_call == is_call
        });
        if already {
            return;
        }
        let port_index = self.nodes[node_idx].outgoing_ports.len();
        let label = compact_target_label(&target_script);
        self.nodes[node_idx].outgoing_ports.push(GraphPortData {
            port_index,
            source_script: self.script_path.to_string(),
            target_script: target_script.clone(),
            target_node_id: format!("external:{target_script}"),
            target_label: label,
            condition_summary: condition,
            via_calls: Vec::new(),
            is_call,
            is_sequence_chain: false,
            conditional: false,
            is_entry_target: true,
        });
    }

    fn build_stmts(&mut self, stmts: &[Stmt], mut incoming: Vec<PendingExit>) -> Vec<PendingExit> {
        let mut idx = 0usize;
        while idx < stmts.len() {
            // 1. Check if this statement is a structured control-flow split (`choice`, `if`, `while`).
            if let Some(choice_info) = extract_choice_stmt(&stmts[idx]) {
                let (span_start, span_end) = stmt_byte_span(&stmts[idx]);
                let start_line = self.lines.line_at(span_start);
                let end_line = self.lines.line_at(span_end.saturating_sub(1).max(span_start));
                self.choice_counter += 1;
                let title = if choice_info.prompt.is_empty() {
                    format!("Choice #{}", self.choice_counter)
                } else {
                    format!("Choice: {}", truncate_cfg_text(&choice_info.prompt, 22))
                };
                let desc = format!(
                    "L{start_line}–L{end_line} · {} options",
                    choice_info.options.len()
                );
                let choice_node = self.add_block(
                    title,
                    desc,
                    BasicBlockKind::Choice,
                    start_line,
                    end_line,
                    choice_info.options.len(),
                    Vec::new(),
                );
                self.connect_all(incoming, choice_node);

                let mut merged_exits = Vec::new();
                for opt in choice_info.options {
                    let opt_label = truncate_cfg_text(&opt.label, 24);
                    let opt_entry = PendingExit {
                        from_node: choice_node,
                        label: opt_label,
                        condition: opt.enable.map(|e| format!("if {e}")),
                        conditional: true,
                        is_call: false,
                    };
                    if opt.body.is_empty() {
                        merged_exits.push(opt_entry);
                    } else {
                        let body_exits = self.build_stmts(opt.body, vec![opt_entry]);
                        merged_exits.extend(body_exits);
                    }
                }
                incoming = merged_exits;
                idx += 1;
                continue;
            }

            if let Stmt::If {
                condition,
                then_block,
                else_block,
                span,
            } = &stmts[idx]
                && (self.expand_all_ifs || !is_micro_if(then_block, else_block.as_ref()))
            {
                let start_line = self.lines.line_at(span.start);
                let end_line = self.lines.line_at(span.end.saturating_sub(1).max(span.start));
                let cond_str = slice_trimmed(self.source, condition.span.start..condition.span.end);
                self.branch_counter += 1;
                let title = format!("If #{}", self.branch_counter);
                let desc = format!("L{start_line}–L{end_line}");
                let preview = vec![format!("if {}", truncate_cfg_text(&cond_str, 34))];
                let branch_node = self.add_block(
                    title,
                    desc,
                    BasicBlockKind::Branch,
                    start_line,
                    end_line,
                    1,
                    preview,
                );
                self.connect_all(incoming, branch_node);

                // Flatten `if / else if / else` chain onto this Branch node's outgoing ports.
                let mut merged_exits = Vec::new();
                let mut cur_cond = cond_str;
                let mut cur_then: &[Stmt] = &then_block.statements;
                let mut cur_else: Option<&hiraku_script::ast::Block> = else_block.as_ref();
                let mut arm_idx = 0usize;

                loop {
                    let arm_label = if arm_idx == 0 {
                        "then".to_string()
                    } else {
                        format!("else if #{arm_idx}")
                    };
                    let arm_entry = PendingExit {
                        from_node: branch_node,
                        label: arm_label,
                        condition: Some(truncate_cfg_text(&cur_cond, 30)),
                        conditional: true,
                        is_call: false,
                    };
                    if cur_then.is_empty() {
                        merged_exits.push(arm_entry);
                    } else {
                        let arm_exits = self.build_stmts(cur_then, vec![arm_entry]);
                        merged_exits.extend(arm_exits);
                    }

                    match cur_else {
                        Some(eb)
                            if eb.statements.len() == 1
                                && matches!(eb.statements[0], Stmt::If { .. }) =>
                        {
                            if let Stmt::If {
                                condition: nc,
                                then_block: nt,
                                else_block: ne,
                                ..
                            } = &eb.statements[0]
                            {
                                cur_cond = slice_trimmed(self.source, nc.span.start..nc.span.end);
                                cur_then = &nt.statements;
                                cur_else = ne.as_ref();
                                arm_idx += 1;
                            } else {
                                break;
                            }
                        }
                        Some(eb) => {
                            let else_entry = PendingExit {
                                from_node: branch_node,
                                label: "else".to_string(),
                                condition: None,
                                conditional: true,
                                is_call: false,
                            };
                            if eb.statements.is_empty() {
                                merged_exits.push(else_entry);
                            } else {
                                let else_exits =
                                    self.build_stmts(&eb.statements, vec![else_entry]);
                                merged_exits.extend(else_exits);
                            }
                            break;
                        }
                        None => {
                            // No `else` clause: false path falls through to next statement.
                            merged_exits.push(PendingExit {
                                from_node: branch_node,
                                label: "else (skip)".to_string(),
                                condition: None,
                                conditional: true,
                                is_call: false,
                            });
                            break;
                        }
                    }
                }

                incoming = merged_exits;
                idx += 1;
                continue;
            }

            if let Stmt::While {
                condition,
                body,
                span,
            } = &stmts[idx]
            {
                let start_line = self.lines.line_at(span.start);
                let end_line = self.lines.line_at(span.end.saturating_sub(1).max(span.start));
                let cond_str = slice_trimmed(self.source, condition.span.start..condition.span.end);
                let is_infinite = matches!(condition.kind, ExprKind::Bool(true));
                self.loop_counter += 1;
                let loop_node = self.add_block(
                    format!("Loop #{}", self.loop_counter),
                    format!("L{start_line}–L{end_line}"),
                    BasicBlockKind::Loop,
                    start_line,
                    end_line,
                    body.statements.len(),
                    vec![format!("while {}", truncate_cfg_text(&cond_str, 32))],
                );
                self.connect_all(incoming, loop_node);

                let body_entry = PendingExit {
                    from_node: loop_node,
                    label: "body".to_string(),
                    condition: (!is_infinite).then(|| truncate_cfg_text(&cond_str, 28)),
                    conditional: true,
                    is_call: false,
                };
                if !body.statements.is_empty() {
                    let body_exits = self.build_stmts(&body.statements, vec![body_entry]);
                    for mut back in body_exits {
                        back.label = "repeat".to_string();
                        back.conditional = true;
                        back.is_call = true;
                        self.connect_exit(back, loop_node);
                    }
                }

                incoming = if is_infinite {
                    Vec::new()
                } else {
                    vec![PendingExit {
                        from_node: loop_node,
                        label: "exit loop".to_string(),
                        condition: None,
                        conditional: true,
                        is_call: false,
                    }]
                };
                idx += 1;
                continue;
            }

            // 2. Accumulate a maximal linear Sequence block until the next control-flow split or terminator.
            let seq_start_idx = idx;
            let mut seq_terminated = false;
            let mut external_links: Vec<(String, bool)> = Vec::new();
            let mut previews: Vec<String> = Vec::new();
            let mut start_line = usize::MAX;
            let mut end_line = 0usize;

            while idx < stmts.len() {
                let s = &stmts[idx];
                if extract_choice_stmt(s).is_some()
                    || matches!(s, Stmt::While { .. })
                    || matches!(
                        s,
                        Stmt::If {
                            then_block,
                            else_block,
                            ..
                        } if self.expand_all_ifs || !is_micro_if(then_block, else_block.as_ref())
                    )
                {
                    break;
                }

                let (b_start, b_end) = stmt_byte_span(s);
                start_line = start_line.min(self.lines.line_at(b_start));
                end_line = end_line.max(self.lines.line_at(b_end.saturating_sub(1).max(b_start)));

                if previews.len() < 3
                    && let Some(summary) = summarize_cfg_stmt(self.source, s)
                {
                    previews.push(summary);
                }

                let mut stmt_links = Vec::new();
                let mut conds = Vec::new();
                walk_stmt_links(
                    self.script_path,
                    self.source,
                    s,
                    self.may_return,
                    &mut conds,
                    &mut stmt_links,
                );
                let mut hit_diverging = false;
                for link in stmt_links {
                    if !link.is_call
                        || (link.condition.is_none()
                            && self.may_return.get(&link.target_script) == Some(&false))
                    {
                        hit_diverging = true;
                    }
                    external_links.push((link.target_script, link.is_call));
                }

                idx += 1;
                if hit_diverging || matches!(s, Stmt::Return { .. }) {
                    seq_terminated = true;
                    break;
                }
            }

            let stmt_count = idx - seq_start_idx;
            if stmt_count == 0 {
                idx += 1;
                continue;
            }
            if start_line == usize::MAX {
                start_line = 1;
                end_line = 1;
            }

            self.seq_counter += 1;
            let block_kind = if seq_terminated {
                BasicBlockKind::Exit
            } else {
                BasicBlockKind::Sequence
            };
            let title = if seq_terminated {
                format!("Exit Block #{}", self.seq_counter)
            } else {
                format!("Block #{}", self.seq_counter)
            };
            let desc = if start_line == end_line {
                format!("L{start_line} · {stmt_count} stmt(s)")
            } else {
                format!("L{start_line}–L{end_line} · {stmt_count} stmts")
            };
            let seq_node = self.add_block(
                title,
                desc,
                block_kind,
                start_line,
                end_line,
                stmt_count,
                previews,
            );
            self.connect_all(incoming, seq_node);

            for (target_script, is_call) in external_links {
                self.add_external_portal(seq_node, target_script, is_call, None);
            }

            incoming = if seq_terminated {
                Vec::new()
            } else {
                vec![PendingExit {
                    from_node: seq_node,
                    label: "next".to_string(),
                    condition: None,
                    conditional: false,
                    is_call: false,
                }]
            };
        }

        incoming
    }
}

struct ChoiceCfgOption<'a> {
    label: String,
    enable: Option<String>,
    body: &'a [Stmt],
}

struct ChoiceCfgInfo<'a> {
    prompt: String,
    options: Vec<ChoiceCfgOption<'a>>,
}

fn extract_choice_stmt<'a>(stmt: &'a Stmt) -> Option<ChoiceCfgInfo<'a>> {
    let Stmt::Expr(expr) = stmt else {
        return None;
    };
    let ExprKind::Call {
        callee,
        arguments,
        trailing_block: Some(block),
        ..
    } = &expr.kind
    else {
        return None;
    };
    if expr_callee_name(callee) != "choice" {
        return None;
    }
    let prompt = arguments
        .first()
        .and_then(|a| match &a.value.kind {
            ExprKind::String { value, .. } => Some(value.clone()),
            _ => None,
        })
        .unwrap_or_default();

    let mut options = Vec::new();
    for s in &block.statements {
        if let Some(opt) = extract_choice_option_stmt(s) {
            options.push(opt);
        }
    }
    Some(ChoiceCfgInfo { prompt, options })
}

fn extract_choice_option_stmt<'a>(stmt: &'a Stmt) -> Option<ChoiceCfgOption<'a>> {
    let Stmt::Expr(expr) = stmt else {
        return None;
    };
    let mut cur = expr;
    let mut enable = None;
    loop {
        if let ExprKind::Call {
            callee,
            arguments,
            trailing_block,
            ..
        } = &cur.kind
        {
            if let ExprKind::Member { object, name } = &callee.kind {
                if name.as_str() == "enable"
                    && let Some(arg) = arguments.first()
                {
                    if let ExprKind::Ident(id) = &arg.value.kind {
                        enable = Some(id.clone());
                    } else {
                        enable = Some("cond".to_string());
                    }
                }
                cur = object;
                continue;
            }
            if expr_callee_name(callee) == "option" {
                let label = arguments
                    .first()
                    .and_then(|a| match &a.value.kind {
                        ExprKind::String { value, .. } => Some(value.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "Option".to_string());
                let body: &'a [Stmt] = trailing_block
                    .as_ref()
                    .map(|b| b.statements.as_slice())
                    .unwrap_or(&[]);
                return Some(ChoiceCfgOption {
                    label,
                    enable,
                    body,
                });
            }
        }
        return None;
    }
}

/// Returns true when an `if` block is a tiny state/variable-only check (<= 3 statements,
/// no dialogue, choice, loop, goto, call, or return) that should stay folded into its
/// surrounding Sequence block unless `expand_all_ifs` is enabled.
fn is_micro_if(
    then_block: &hiraku_script::ast::Block,
    else_block: Option<&hiraku_script::ast::Block>,
) -> bool {
    let mut count = 0usize;
    if !is_micro_stmts(&then_block.statements, &mut count) {
        return false;
    }
    if let Some(eb) = else_block
        && !is_micro_stmts(&eb.statements, &mut count)
    {
        return false;
    }
    count <= 3
}

fn is_micro_stmts(stmts: &[Stmt], count: &mut usize) -> bool {
    for s in stmts {
        *count += 1;
        if *count > 3 {
            return false;
        }
        match s {
            Stmt::While { .. } | Stmt::Return { .. } | Stmt::Function { .. } => return false,
            Stmt::If {
                then_block,
                else_block,
                ..
            } => {
                if !is_micro_stmts(&then_block.statements, count) {
                    return false;
                }
                if let Some(eb) = else_block
                    && !is_micro_stmts(&eb.statements, count)
                {
                    return false;
                }
            }
            Stmt::Expr(expr) => {
                if expr_is_narrative_or_nav(expr) {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

fn expr_is_narrative_or_nav(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::String { .. } => true,
        ExprKind::Binary {
            op: BinaryOp::Colon,
            ..
        } => true,
        ExprKind::Call {
            callee,
            trailing_block,
            ..
        } => {
            let name = expr_callee_name(callee);
            if matches!(
                name.as_str(),
                "story.goto" | "story.call" | "choice" | "option" | "ui.open"
            ) {
                return true;
            }
            if let Some(blk) = trailing_block {
                let mut dummy = 0;
                if !is_micro_stmts(&blk.statements, &mut dummy) {
                    return true;
                }
            }
            if let ExprKind::Member { object, .. } = &callee.kind {
                return expr_is_narrative_or_nav(object);
            }
            false
        }
        _ => false,
    }
}

fn stmt_byte_span(stmt: &Stmt) -> (usize, usize) {
    match stmt {
        Stmt::Return { span, .. }
        | Stmt::Property { span, .. }
        | Stmt::Extend { span, .. }
        | Stmt::Protocol { span, .. }
        | Stmt::Import { span, .. }
        | Stmt::Enum { span, .. }
        | Stmt::Struct { span, .. }
        | Stmt::TypeAlias { span, .. }
        | Stmt::Function { span, .. }
        | Stmt::Let { span, .. }
        | Stmt::Global { span, .. }
        | Stmt::Assign { span, .. }
        | Stmt::If { span, .. }
        | Stmt::While { span, .. } => (span.start, span.end),
        Stmt::Expr(e) => (e.span.start, e.span.end),
    }
}

fn summarize_cfg_stmt(source: &str, stmt: &Stmt) -> Option<String> {
    match stmt {
        Stmt::Expr(expr) => match &expr.kind {
            ExprKind::Binary {
                left,
                op: BinaryOp::Colon,
                right,
            } => {
                let spk = match &left.kind {
                    ExprKind::String { value, .. } => value.trim().to_string(),
                    _ => slice_trimmed(source, left.span.start..left.span.end),
                };
                let txt = match &right.kind {
                    ExprKind::String { value, .. } => value.clone(),
                    _ => slice_trimmed(source, right.span.start..right.span.end),
                };
                if spk.is_empty() {
                    Some(format!("\"{}\"", truncate_cfg_text(&txt, 30)))
                } else {
                    Some(format!("{spk}: {}", truncate_cfg_text(&txt, 24)))
                }
            }
            ExprKind::String { value, .. } => {
                Some(format!("\"{}\"", truncate_cfg_text(value, 32)))
            }
            _ => {
                let raw = slice_trimmed(source, expr.span.start..expr.span.end);
                let first = raw.lines().next().unwrap_or("").trim();
                (!first.is_empty()).then(|| truncate_cfg_text(first, 34))
            }
        },
        Stmt::Let { name, .. } => Some(format!("let {name} = ...")),
        Stmt::Assign { target, .. } => {
            let t = slice_trimmed(source, target.span.start..target.span.end);
            Some(format!("{} = ...", truncate_cfg_text(&t, 26)))
        }
        Stmt::If { condition, .. } => {
            let c = slice_trimmed(source, condition.span.start..condition.span.end);
            Some(format!("if {}", truncate_cfg_text(&c, 30)))
        }
        Stmt::Return { .. } => Some("return".to_string()),
        _ => None,
    }
}

fn slice_trimmed(source: &str, span: std::ops::Range<usize>) -> String {
    source
        .get(span)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn truncate_cfg_text(s: &str, max_chars: usize) -> String {
    let single = s.lines().next().unwrap_or("").trim();
    let mut chars = single.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}...")
    } else {
        prefix
    }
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
                GraphNodeKind::Block { preview_lines, .. } => {
                    78.0 + preview_lines.len() as f32 * 18.0 + visible_ports as f32 * 38.0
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlockOutcome {
    can_fallthrough: bool,
    can_return: bool,
}

impl BlockOutcome {
    const NORMAL: Self = Self {
        can_fallthrough: true,
        can_return: false,
    };
    const DIVERGE: Self = Self {
        can_fallthrough: false,
        can_return: false,
    };
    const RETURN: Self = Self {
        can_fallthrough: false,
        can_return: true,
    };

    fn union(self, other: Self) -> Self {
        Self {
            can_fallthrough: self.can_fallthrough || other.can_fallthrough,
            can_return: self.can_return || other.can_return,
        }
    }
}

/// Computes interprocedural `may_return[script]` across all story scripts using a
/// greatest-fixed-point pass.
///
/// In Hiraku's runtime (`command_runtime.rs`), `story.goto(...)` replaces the entire
/// `StoryRuntime` and its call stack — it NEVER returns to any caller on the call stack.
/// Therefore a script has `may_return == false` iff EVERY static control-flow path through
/// that script diverges via `story.goto(...)` (or via calling another non-returning script).
pub fn compute_script_may_return(documents: &BTreeMap<String, String>) -> BTreeMap<String, bool> {
    let mut may_return: BTreeMap<String, bool> = BTreeMap::new();
    let mut parsed_nav_scripts: Vec<(String, hiraku_script::ast::Program)> = Vec::new();

    for (path, src) in documents {
        if !path.ends_with(".hks") || hiraku_ui::is_ui_source_path(path) || is_library_module(src) {
            continue;
        }
        may_return.insert(path.clone(), true);
        if (src.contains("story.goto") || src.contains("story.call") || src.contains("while"))
            && let Ok(program) = hiraku_script::parse_program(src)
        {
            parsed_nav_scripts.push((path.clone(), program));
        }
    }

    for _ in 0..16 {
        let mut changed = false;
        for (path, program) in &parsed_nav_scripts {
            let outcome = analyze_stmts_outcome(path, &program.statements, &may_return);
            let next_val = outcome.can_fallthrough || outcome.can_return;
            if may_return.get(path).copied() != Some(next_val) {
                may_return.insert(path.clone(), next_val);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    may_return
}

fn analyze_stmts_outcome(
    script_path: &str,
    stmts: &[Stmt],
    may_return: &BTreeMap<String, bool>,
) -> BlockOutcome {
    let mut can_return = false;
    for stmt in stmts {
        let out = analyze_stmt_outcome(script_path, stmt, may_return);
        can_return |= out.can_return;
        if !out.can_fallthrough {
            return BlockOutcome {
                can_fallthrough: false,
                can_return,
            };
        }
    }
    BlockOutcome {
        can_fallthrough: true,
        can_return,
    }
}

fn analyze_stmt_outcome(
    script_path: &str,
    stmt: &Stmt,
    may_return: &BTreeMap<String, bool>,
) -> BlockOutcome {
    match stmt {
        Stmt::Return { .. } => BlockOutcome::RETURN,
        Stmt::Expr(expr) => analyze_expr_outcome(script_path, expr, may_return),
        Stmt::If {
            then_block,
            else_block,
            ..
        } => {
            let then_out = analyze_stmts_outcome(script_path, &then_block.statements, may_return);
            match else_block {
                Some(eb) => {
                    let else_out = analyze_stmts_outcome(script_path, &eb.statements, may_return);
                    then_out.union(else_out)
                }
                None => BlockOutcome {
                    can_fallthrough: true,
                    can_return: then_out.can_return,
                },
            }
        }
        Stmt::While {
            condition, body, ..
        } => {
            let body_out = analyze_stmts_outcome(script_path, &body.statements, may_return);
            if matches!(condition.kind, ExprKind::Bool(true)) {
                BlockOutcome {
                    can_fallthrough: false,
                    can_return: body_out.can_return,
                }
            } else {
                BlockOutcome {
                    can_fallthrough: true,
                    can_return: body_out.can_return,
                }
            }
        }
        _ => BlockOutcome::NORMAL,
    }
}

fn analyze_expr_outcome(
    script_path: &str,
    expr: &Expr,
    may_return: &BTreeMap<String, bool>,
) -> BlockOutcome {
    if let Some(choice) = extract_choice_stmt(&Stmt::Expr(expr.clone())) {
        if choice.options.is_empty() {
            return BlockOutcome::NORMAL;
        }
        let mut combined = BlockOutcome::DIVERGE;
        for opt in &choice.options {
            let opt_out = analyze_stmts_outcome(script_path, opt.body, may_return);
            combined = combined.union(opt_out);
        }
        return combined;
    }

    match &expr.kind {
        ExprKind::Call {
            callee, arguments, ..
        } => {
            let name = expr_callee_name(callee);
            if name == "story.goto" {
                return BlockOutcome::DIVERGE;
            }
            if name == "story.call"
                && let Some(first) = arguments.first()
                && let ExprKind::String { value, .. } = &first.value.kind
            {
                let target = resolve_relative_script(script_path, value);
                if may_return.get(&target) == Some(&false) {
                    return BlockOutcome::DIVERGE;
                }
            }
            BlockOutcome::NORMAL
        }
        ExprKind::Block(blk) => analyze_stmts_outcome(script_path, &blk.statements, may_return),
        _ => BlockOutcome::NORMAL,
    }
}

/// Scans all story scripts for unreachable statements that follow a diverging `story.goto(...)`
/// or a non-returning `story.call(...)` (whose callee always terminates via `story.goto`).
pub fn find_unreachable_after_navigation(
    documents: &BTreeMap<String, String>,
    may_return: &BTreeMap<String, bool>,
) -> Vec<UnreachableCodeWarning> {
    let mut warnings = Vec::new();
    for (path, src) in documents {
        if !path.ends_with(".hks") || hiraku_ui::is_ui_source_path(path) || is_library_module(src) {
            continue;
        }
        if !src.contains("story.goto") && !src.contains("story.call") {
            continue;
        }
        let Ok(program) = hiraku_script::parse_program(src) else {
            continue;
        };
        let lines = CfgLineIndex::new(src);
        collect_unreachable_in_stmts(path, &lines, &program.statements, may_return, &mut warnings);
    }
    warnings
}

fn collect_unreachable_in_stmts(
    script_path: &str,
    lines: &CfgLineIndex,
    stmts: &[Stmt],
    may_return: &BTreeMap<String, bool>,
    warnings: &mut Vec<UnreachableCodeWarning>,
) {
    for (i, stmt) in stmts.iter().enumerate() {
        // Recurse into nested control-flow bodies first.
        match stmt {
            Stmt::If {
                then_block,
                else_block,
                ..
            } => {
                collect_unreachable_in_stmts(
                    script_path,
                    lines,
                    &then_block.statements,
                    may_return,
                    warnings,
                );
                if let Some(eb) = else_block {
                    collect_unreachable_in_stmts(
                        script_path,
                        lines,
                        &eb.statements,
                        may_return,
                        warnings,
                    );
                }
            }
            Stmt::While { body, .. } => {
                collect_unreachable_in_stmts(
                    script_path,
                    lines,
                    &body.statements,
                    may_return,
                    warnings,
                );
            }
            _ => {
                if let Some(choice) = extract_choice_stmt(stmt) {
                    for opt in &choice.options {
                        collect_unreachable_in_stmts(
                            script_path,
                            lines,
                            opt.body,
                            may_return,
                            warnings,
                        );
                    }
                }
            }
        }

        let outcome = analyze_stmt_outcome(script_path, stmt, may_return);
        if !outcome.can_fallthrough && i + 1 < stmts.len() {
            let (next_start, _) = stmt_byte_span(&stmts[i + 1]);
            let line = lines.line_at(next_start);
            let reason = describe_diverging_stmt(script_path, stmt);
            warnings.push(UnreachableCodeWarning {
                path: script_path.to_string(),
                line,
                message: format!("Unreachable statement after {reason}"),
            });
            break;
        }
    }
}

fn describe_diverging_stmt(script_path: &str, stmt: &Stmt) -> String {
    match stmt {
        Stmt::Return { .. } => "`return`".to_string(),
        Stmt::While { .. } => "infinite `while true` loop".to_string(),
        Stmt::If { .. } => "`if / else` where all branches diverge".to_string(),
        Stmt::Expr(expr) => {
            if extract_choice_stmt(stmt).is_some() {
                return "`choice` where all options diverge".to_string();
            }
            if let ExprKind::Call {
                callee, arguments, ..
            } = &expr.kind
            {
                let name = expr_callee_name(callee);
                if name == "story.goto" {
                    return "unconditional `story.goto`".to_string();
                }
                if name == "story.call"
                    && let Some(first) = arguments.first()
                    && let ExprKind::String { value, .. } = &first.value.kind
                {
                    let resolved = resolve_relative_script(script_path, value);
                    return format!(
                        "non-returning `story.call(\"{resolved}\")` (callee always terminates via `story.goto`)"
                    );
                }
            }
            "diverging statement".to_string()
        }
        _ => "diverging statement".to_string(),
    }
}

/// Orders a folder's scripts approximately by CFG execution order using:
/// 1. Root prioritization (externally entered targets -> `entry.hks` -> 0 in-folder indegree -> alphabetical)
/// 2. DFS cycle breaking (removes back-edges so cyclic/retry scripts never deadlock)
/// 3. Discovery-rank Kahn's topological sort (keeps diamond merges after all branches and preserves
///    exact sequential `story.call` / `story.goto` source order).
fn order_folder_scripts_by_cfg(
    mut scripts: Vec<String>,
    raw_links_by_script: &BTreeMap<String, Vec<ExtractedLink>>,
    externally_entered: &BTreeSet<String>,
    startup_script: &str,
) -> Vec<String> {
    scripts.sort();
    let n = scripts.len();
    if n <= 1 {
        return scripts;
    }

    let path_to_idx: BTreeMap<&str, usize> = scripts
        .iter()
        .enumerate()
        .map(|(i, p)| (p.as_str(), i))
        .collect();

    // Build folder-internal adjacency list preserving AST transition order.
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg: Vec<usize> = vec![0; n];
    for (u, path) in scripts.iter().enumerate() {
        if let Some(links) = raw_links_by_script.get(path) {
            for link in links {
                if let Some(&v) = path_to_idx.get(link.target_script.as_str())
                    && v != u
                    && !adj[u].contains(&v)
                {
                    adj[u].push(v);
                    indeg[v] += 1;
                }
            }
        }
    }

    // Prioritize natural folder roots: startup -> externally entered -> `entry.*` -> zero in-folder indegree.
    let mut root_candidates: Vec<usize> = (0..n).collect();
    root_candidates.sort_by_key(|&i| {
        let p = scripts[i].as_str();
        let is_startup = p == startup_script;
        let is_ext = externally_entered.contains(p);
        let is_entry = Path::new(p)
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("entry"));
        let zero_indeg = indeg[i] == 0;
        let tier = if is_startup {
            0u8
        } else if is_ext && is_entry {
            1
        } else if is_ext {
            2
        } else if is_entry {
            3
        } else if zero_indeg {
            4
        } else {
            5
        };
        (tier, i)
    });

    // DFS from prioritized roots to break cycles (ignoring back-edges) and assign discovery ranks.
    let mut state = vec![0u8; n]; // 0 = unvisited, 1 = on stack, 2 = finished
    let mut dag_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut dag_indeg = vec![0usize; n];
    let mut discovery_rank = vec![usize::MAX; n];
    let mut next_rank = 0usize;

    fn dfs_dag(
        u: usize,
        adj: &[Vec<usize>],
        state: &mut [u8],
        dag_adj: &mut [Vec<usize>],
        dag_indeg: &mut [usize],
        discovery_rank: &mut [usize],
        next_rank: &mut usize,
    ) {
        state[u] = 1;
        if discovery_rank[u] == usize::MAX {
            discovery_rank[u] = *next_rank;
            *next_rank += 1;
        }
        for &v in &adj[u] {
            match state[v] {
                0 => {
                    dag_adj[u].push(v);
                    dag_indeg[v] += 1;
                    dfs_dag(v, adj, state, dag_adj, dag_indeg, discovery_rank, next_rank);
                }
                2 => {
                    // Forward or cross edge in the DAG (safe, no cycle).
                    dag_adj[u].push(v);
                    dag_indeg[v] += 1;
                }
                _ => {
                    // Back-edge closing a cycle: omit from DAG so topological sort succeeds.
                }
            }
        }
        state[u] = 2;
    }

    for &r in &root_candidates {
        if state[r] == 0 {
            dfs_dag(
                r,
                &adj,
                &mut state,
                &mut dag_adj,
                &mut dag_indeg,
                &mut discovery_rank,
                &mut next_rank,
            );
        }
    }

    // Kahn's topological sort breaking ties by `(discovery_rank, alphabetical_idx)` so
    // sequential calls & branches stay in narrative order while merge nodes wait for all branches.
    let mut ready: BTreeSet<(usize, usize)> = BTreeSet::new();
    for i in 0..n {
        if dag_indeg[i] == 0 {
            ready.insert((discovery_rank[i], i));
        }
    }

    let mut ordered_indices = Vec::with_capacity(n);
    while let Some((_, u)) = ready.pop_first() {
        ordered_indices.push(u);
        for &v in &dag_adj[u] {
            dag_indeg[v] = dag_indeg[v].saturating_sub(1);
            if dag_indeg[v] == 0 {
                ready.insert((discovery_rank[v], v));
            }
        }
    }

    // Safety fallback if any node somehow remained unemitted.
    if ordered_indices.len() < n {
        let emitted: BTreeSet<usize> = ordered_indices.iter().copied().collect();
        for i in 0..n {
            if !emitted.contains(&i) {
                ordered_indices.push(i);
            }
        }
    }

    ordered_indices
        .into_iter()
        .map(|i| scripts[i].clone())
        .collect()
}

fn extract_script_links(
    script_path: &str,
    source: &str,
    may_return: &BTreeMap<String, bool>,
) -> Vec<ExtractedLink> {
    if !source.contains("story.goto") && !source.contains("story.call") {
        return Vec::new();
    }
    let Ok(program) = hiraku_script::parse_program(source) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut conditions = Vec::new();
    walk_stmts_links(
        script_path,
        source,
        &program.statements,
        may_return,
        &mut conditions,
        &mut out,
    );
    out
}

fn walk_stmts_links(
    script_path: &str,
    source: &str,
    stmts: &[Stmt],
    may_return: &BTreeMap<String, bool>,
    conditions: &mut Vec<String>,
    out: &mut Vec<ExtractedLink>,
) {
    for stmt in stmts {
        walk_stmt_links(script_path, source, stmt, may_return, conditions, out);
        // Stop walking unreachable statements after an unconditional `story.goto` or a
        // non-returning `story.call` so dead `story.goto` lines never create false graph wires.
        if !analyze_stmt_outcome(script_path, stmt, may_return).can_fallthrough {
            break;
        }
    }
}

fn walk_stmt_links(
    script_path: &str,
    source: &str,
    stmt: &Stmt,
    may_return: &BTreeMap<String, bool>,
    conditions: &mut Vec<String>,
    out: &mut Vec<ExtractedLink>,
) {
    match stmt {
        Stmt::Expr(expr) => walk_expr_links(script_path, source, expr, may_return, conditions, out),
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
            walk_stmts_links(
                script_path,
                source,
                &then_block.statements,
                may_return,
                conditions,
                out,
            );
            conditions.pop();
            if let Some(eb) = else_block {
                // Flatten `else { if ... }` chains so labels read `if cond` instead of `else & if cond`.
                if eb.statements.len() == 1 && matches!(eb.statements[0], Stmt::If { .. }) {
                    walk_stmt_links(
                        script_path,
                        source,
                        &eb.statements[0],
                        may_return,
                        conditions,
                        out,
                    );
                } else {
                    conditions.push("else".to_string());
                    walk_stmts_links(
                        script_path,
                        source,
                        &eb.statements,
                        may_return,
                        conditions,
                        out,
                    );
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
            walk_stmts_links(
                script_path,
                source,
                &body.statements,
                may_return,
                conditions,
                out,
            );
            if conditional_loop {
                conditions.pop();
            }
        }
        Stmt::Function { body, .. } => {
            walk_stmts_links(
                script_path,
                source,
                &body.statements,
                may_return,
                conditions,
                out,
            );
        }
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } => {
            walk_expr_links(script_path, source, value, may_return, conditions, out);
        }
        Stmt::Global {
            value: Some(value), ..
        } => {
            walk_expr_links(script_path, source, value, may_return, conditions, out);
        }
        Stmt::Return {
            value: Some(value), ..
        } => walk_expr_links(script_path, source, value, may_return, conditions, out),
        _ => {}
    }
}

fn walk_expr_links(
    script_path: &str,
    source: &str,
    expr: &Expr,
    may_return: &BTreeMap<String, bool>,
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
                    walk_stmts_links(
                        script_path,
                        source,
                        &block.statements,
                        may_return,
                        conditions,
                        &mut opt_links,
                    );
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
                walk_expr_links(script_path, source, object, may_return, conditions, out);
                if !cond_text.is_empty() {
                    conditions.pop();
                }
                return;
            }

            walk_expr_links(script_path, source, callee, may_return, conditions, out);
            for arg in arguments {
                walk_expr_links(script_path, source, &arg.value, may_return, conditions, out);
            }
            if let Some(block) = trailing_block {
                walk_stmts_links(
                    script_path,
                    source,
                    &block.statements,
                    may_return,
                    conditions,
                    out,
                );
            }
        }
        ExprKind::Block(block) => {
            walk_stmts_links(
                script_path,
                source,
                &block.statements,
                may_return,
                conditions,
                out,
            );
        }
        ExprKind::When { value, arms } => {
            walk_expr_links(script_path, source, value, may_return, conditions, out);
            for arm in arms {
                conditions.push(format!("when {}", arm.variant));
                walk_stmts_links(
                    script_path,
                    source,
                    &arm.body.statements,
                    may_return,
                    conditions,
                    out,
                );
                conditions.pop();
            }
        }
        ExprKind::Binary { left, right, .. } => {
            walk_expr_links(script_path, source, left, may_return, conditions, out);
            walk_expr_links(script_path, source, right, may_return, conditions, out);
        }
        ExprKind::Lambda { body, .. } => {
            walk_stmts_links(
                script_path,
                source,
                &body.statements,
                may_return,
                conditions,
                out,
            );
        }
        ExprKind::Member { object, .. }
        | ExprKind::SafeMember { object, .. }
        | ExprKind::NonNull(object)
        | ExprKind::Cast { value: object, .. }
        | ExprKind::UnaryMinus(object)
        | ExprKind::Not(object) => {
            walk_expr_links(script_path, source, object, may_return, conditions, out);
        }
        ExprKind::Elvis { value, fallback } => {
            walk_expr_links(script_path, source, value, may_return, conditions, out);
            walk_expr_links(script_path, source, fallback, may_return, conditions, out);
        }
        ExprKind::Tuple(items) | ExprKind::List(items) => {
            for item in items {
                walk_expr_links(script_path, source, item, may_return, conditions, out);
            }
        }
        ExprKind::StructLiteral(fields) | ExprKind::TypedStructLiteral { fields, .. } => {
            for field in fields {
                walk_expr_links(script_path, source, &field.value, may_return, conditions, out);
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

    #[test]
    fn script_cfg_builds_semantic_blocks_folds_micro_ifs_and_maps_lines() {
        let src = r#"let visited = false
if !visited {
    visited = true
}
"Narrator": "Before branch."
if score >= 10 {
    "Hero": "High score!"
} else {
    "Hero": "Try again."
}
choice("Pick") {
    option("Go A") {
        "Guide": "Going A"
        story.goto("route_a/day1.hks")
    }
    option("Stay") {
        "Guide": "Staying"
    }
}
"Narrator": "After choice."
"#;
        // Default mode folds the tiny `if !visited { visited = true }` into Block #1.
        let empty_ret = BTreeMap::new();
        let cfg_compact = build_script_cfg_graph("scripts/entry.hks", src, false, &empty_ret);
        let branch_count_compact = cfg_compact
            .nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.kind,
                    GraphNodeKind::Block {
                        block_kind: BasicBlockKind::Branch,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(
            branch_count_compact, 1,
            "micro-if should fold into sequence block; nodes={:?}",
            cfg_compact.nodes
        );

        // Expand-all mode exposes BOTH `if` statements as Branch nodes.
        let cfg_expanded = build_script_cfg_graph("scripts/entry.hks", src, true, &empty_ret);
        let branch_count_expanded = cfg_expanded
            .nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.kind,
                    GraphNodeKind::Block {
                        block_kind: BasicBlockKind::Branch,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(branch_count_expanded, 2);

        // Choice node exists, `Go A` terminates with external goto portal (no fallthrough to After choice),
        // while `Stay` falls through and converges into `"After choice."`!
        let choice_node = cfg_compact
            .nodes
            .iter()
            .find(|n| {
                matches!(
                    n.kind,
                    GraphNodeKind::Block {
                        block_kind: BasicBlockKind::Choice,
                        ..
                    }
                )
            })
            .expect("choice block");
        assert_eq!(choice_node.outgoing_ports.len(), 2);

        let after_block = cfg_compact
            .block_for_line(20)
            .expect("line 20 maps to final block");
        let incoming_to_after = cfg_compact
            .edges
            .iter()
            .filter(|e| e.target_node_id == after_block)
            .count();
        assert_eq!(
            incoming_to_after, 1,
            "only Stay option falls through to After choice; Go A terminated with goto"
        );
    }

    #[test]
    fn folds_sequential_call_playlist_and_stops_at_non_returning_callee() {
        let mut docs = BTreeMap::new();
        docs.insert(
            "scripts/ch01/entry.hks".into(),
            "story.call(\"adv01.hks\")\nstory.call(\"adv02.hks\")\nstory.call(\"diverge.hks\")\nstory.call(\"dead.hks\")\nstory.goto(\"../system.hks\")\n".into(),
        );
        docs.insert("scripts/ch01/adv01.hks".into(), "\"A\": \"Scene 1\"\n".into());
        docs.insert(
            "scripts/ch01/adv02.hks".into(),
            // Partial goto (only inside `if` without `else`): still may return!
            "if bad {\n    story.goto(\"bad_end.hks\")\n}\n\"A\": \"Scene 2\"\n".into(),
        );
        docs.insert(
            "scripts/ch01/diverge.hks".into(),
            // Unconditional goto: NEVER returns to caller!
            "\"A\": \"Point of no return\"\nstory.goto(\"next_chapter.hks\")\n".into(),
        );
        docs.insert("scripts/ch01/dead.hks".into(), "\"A\": \"Unreachable\"\n".into());
        docs.insert("scripts/ch01/bad_end.hks".into(), "\"A\": \"Bad end\"\n".into());
        docs.insert("scripts/ch01/next_chapter.hks".into(), "\"A\": \"Ch2\"\n".into());
        docs.insert("scripts/system.hks".into(), "\"Sys\": \"Title\"\n".into());

        let may_return = compute_script_may_return(&docs);
        assert_eq!(may_return.get("scripts/ch01/adv01.hks"), Some(&true));
        assert_eq!(may_return.get("scripts/ch01/adv02.hks"), Some(&true));
        assert_eq!(may_return.get("scripts/ch01/diverge.hks"), Some(&false));

        let folder = build_folder_subgraph(&docs, "ch01", "startup.hks", &may_return);
        let seq_edges: Vec<(&str, &str)> = folder
            .edges
            .iter()
            .filter(|e| e.is_sequence_chain)
            .map(|e| (e.source_node_id.as_str(), e.target_node_id.as_str()))
            .collect();

        // Linear chain: entry ⇢ adv01 ⇢ adv02 ⇢ diverge (stops at diverge; NO edge to dead or system!)
        assert_eq!(
            seq_edges,
            vec![
                ("script:scripts/ch01/entry.hks", "script:scripts/ch01/adv01.hks"),
                ("script:scripts/ch01/adv01.hks", "script:scripts/ch01/adv02.hks"),
                ("script:scripts/ch01/adv02.hks", "script:scripts/ch01/diverge.hks"),
            ]
        );
        // Unreachable `story.call("dead.hks")` and `story.goto("../system.hks")` after `diverge.hks` are pruned!
        assert!(
            !folder
                .edges
                .iter()
                .any(|e| e.target_script == "scripts/ch01/dead.hks"),
            "unreachable call after diverging callee must not create an edge"
        );
        assert!(
            !folder
                .node("script:scripts/ch01/entry.hks")
                .unwrap()
                .outgoing_ports
                .iter()
                .any(|p| p.target_script == "scripts/system.hks"),
            "unreachable goto after diverging callee must not create a live port"
        );

        // Unreachable warning is emitted on the line right after `story.call("diverge.hks")`.
        let warnings = find_unreachable_after_navigation(&docs, &may_return);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert_eq!(warnings[0].path, "scripts/ch01/entry.hks");
        assert_eq!(warnings[0].line, 4);
        assert!(warnings[0].message.contains("diverge"));

        // Level-3 CFG splits at `story.call("diverge.hks")` and leaves the dead goto disconnected.
        let cfg = build_script_cfg_graph(
            "scripts/ch01/entry.hks",
            &docs["scripts/ch01/entry.hks"],
            false,
            &may_return,
        );
        assert_eq!(cfg.nodes.len(), 2, "should split into reachable + unreachable blocks");
        assert!(cfg.edges.is_empty(), "diverging block must have no fallthrough edge to dead block");
    }

    #[test]
    fn folder_preview_orders_scripts_by_cfg_with_diamonds_and_cycles() {
        let mut docs = BTreeMap::new();
        docs.insert(
            "startup.hks".into(),
            "story.goto(\"scripts/ch01/z_intro.hks\")\n".into(),
        );
        // Externally entered `z_intro` (alphabetically last!) must come FIRST, followed by
        // `branch_a` and `branch_b` before their diamond merge `a_merge`, while handling a
        // cycle `branch_b -> z_intro` cleanly without looping or dropping scripts.
        docs.insert(
            "scripts/ch01/z_intro.hks".into(),
            "choice {\n    option(\"A\") { story.goto(\"branch_a.hks\") }\n    option(\"B\") { story.goto(\"branch_b.hks\") }\n}\n".into(),
        );
        docs.insert(
            "scripts/ch01/branch_a.hks".into(),
            "story.goto(\"a_merge.hks\")\n".into(),
        );
        docs.insert(
            "scripts/ch01/branch_b.hks".into(),
            "if retry {\n    story.goto(\"z_intro.hks\")\n}\nstory.goto(\"a_merge.hks\")\n".into(),
        );
        docs.insert(
            "scripts/ch01/a_merge.hks".into(),
            "\"End\": \"Done\"\n".into(),
        );

        let graph = build_story_graph(&docs, "startup.hks", &BTreeMap::new());
        let folder = graph.node("folder:ch01").expect("ch01 folder");
        let GraphNodeKind::Folder { scripts, .. } = &folder.kind else {
            panic!("expected folder node");
        };
        assert_eq!(
            scripts,
            &vec![
                "scripts/ch01/z_intro.hks".to_string(),
                "scripts/ch01/branch_a.hks".to_string(),
                "scripts/ch01/branch_b.hks".to_string(),
                "scripts/ch01/a_merge.hks".to_string(),
            ]
        );
    }
}
