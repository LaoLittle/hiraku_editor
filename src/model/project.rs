//! In-memory project state: loaded `.hks` documents, undo/redo stacks,
//! asset catalog index, diagnostics, and Story Flow Graph synchronization.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use bevy::prelude::*;
use hiraku_script::ScriptSource;

use super::command_list::{
    CommandFields, CommandItem, NewCommandPreset, apply_command_edit, delete_command,
    insert_command_after, insert_command_into_block, insert_option_into_choice,
    move_top_level_command, parse_command_list,
};
use super::graph::{StoryGraph, build_story_graph, compute_auto_layout};

#[derive(Clone, Debug)]
pub struct ScriptDocument {
    pub path: String,
    pub source: String,
    pub disk_source: String,
    pub dirty: bool,
    pub parsed: bool,
    pub commands: Vec<CommandItem>,
    pub parse_error: Option<String>,
    pub undo_stack: Vec<String>,
    pub redo_stack: Vec<String>,
}

impl ScriptDocument {
    /// Creates a document without eagerly parsing its Command List AST (fast startup on large projects).
    pub fn from_source_lazy(path: String, source: String, dirty: bool) -> Self {
        Self {
            path,
            disk_source: if dirty { String::new() } else { source.clone() },
            source,
            dirty,
            parsed: false,
            commands: Vec::new(),
            parse_error: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn from_source(path: String, source: String, dirty: bool) -> Self {
        let mut doc = Self::from_source_lazy(path, source, dirty);
        doc.ensure_parsed();
        doc
    }

    pub fn ensure_parsed(&mut self) {
        if self.parsed {
            return;
        }
        let (commands, parse_error) = parse_command_list(&self.source);
        self.commands = commands;
        self.parse_error = parse_error;
        self.parsed = true;
    }

    pub fn apply_new_source(&mut self, next: String) {
        if next == self.source {
            return;
        }
        self.undo_stack.push(self.source.clone());
        if self.undo_stack.len() > 200 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        self.source = next;
        self.dirty = self.source != self.disk_source;
        let (commands, parse_error) = parse_command_list(&self.source);
        self.commands = commands;
        self.parse_error = parse_error;
        self.parsed = true;
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.source.clone());
        self.source = prev;
        self.dirty = self.source != self.disk_source;
        let (commands, parse_error) = parse_command_list(&self.source);
        self.commands = commands;
        self.parse_error = parse_error;
        self.parsed = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.source.clone());
        self.source = next;
        self.dirty = self.source != self.disk_source;
        let (commands, parse_error) = parse_command_list(&self.source);
        self.commands = commands;
        self.parse_error = parse_error;
        self.parsed = true;
        true
    }
}

#[derive(Clone, Debug, Default)]
pub struct AssetCatalogIndex {
    pub textures: Vec<String>,
    pub characters: Vec<String>,
    pub audio: Vec<String>,
    pub ui_scripts: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct EditorDiagnostic {
    pub path: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub message: String,
}

impl EditorDiagnostic {
    pub fn display_location(&self) -> String {
        match (self.line, self.column) {
            (Some(line), Some(col)) => format!("{}:{line}:{col}", self.path),
            (Some(line), None) => format!("{}:{line}", self.path),
            _ => self.path.clone(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScriptViewMode {
    #[default]
    Commands,
    Code,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutPreset {
    #[default]
    Wide,
    GraphFocus,
    ViewportFocus,
}

impl LayoutPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Wide => "Wide",
            Self::GraphFocus => "Graph",
            Self::ViewportFocus => "Focus",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Wide => Self::GraphFocus,
            Self::GraphFocus => Self::ViewportFocus,
            Self::ViewportFocus => Self::Wide,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp: String,
    pub level: LogLevel,
    pub message: String,
    pub source_path: Option<String>,
    pub source_line: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct GlobalSearchHit {
    pub path: String,
    pub command_index: Option<usize>,
    pub line: Option<usize>,
    pub preview: String,
}

#[derive(Resource)]
pub struct EditorProject {
    pub root: PathBuf,
    pub name: String,
    pub startup_script: String,
    pub documents: BTreeMap<String, ScriptDocument>,
    pub open_tabs: Vec<String>,
    pub active_tab: Option<String>,
    pub selected_command: Option<usize>,
    pub selected_graph_node: Option<String>,
    pub graph_folder_scope: Option<String>,
    pub show_call_wires: bool,
    pub show_line_numbers: bool,
    pub script_view_mode: ScriptViewMode,
    pub layout_preset: LayoutPreset,
    pub search_query: String,
    pub graph: StoryGraph,
    pub node_positions: BTreeMap<String, Vec2>,
    pub assets: AssetCatalogIndex,
    pub diagnostics: Vec<EditorDiagnostic>,
    pub logs: Vec<LogEntry>,
    pub log_seq: u64,
    pub log_revision: u64,
    pub unread_errors: usize,
    pub unread_warnings: usize,
    pub log_window_open: bool,
    pub started_at: Instant,
    pub revision: u64,
    pub graph_revision: u64,
}

impl EditorProject {
    pub fn load_directory(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref().to_path_buf();
        let settings_meta = read_settings_hints(&root);
        let name = settings_meta
            .name
            .or_else(|| {
                root.file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "Untitled Project".to_string());

        let startup_script = settings_meta
            .startup
            .unwrap_or_else(|| "startup.hks".into());

        let mut documents = BTreeMap::new();
        let mut assets = AssetCatalogIndex::default();
        collect_project_files(&root, &root, &mut documents, &mut assets);
        assets.textures.sort();
        assets.characters.sort();
        assets.audio.sort();
        assets.ui_scripts.sort();

        // Pick sensible initial open tabs: startup + first non-module story script.
        let mut open_tabs = Vec::new();
        if documents.contains_key(&startup_script) {
            open_tabs.push(startup_script.clone());
        }
        if let Some(entry) = documents
            .iter()
            .find(|(p, d)| {
                p.as_str() != startup_script
                    && !hiraku_ui::is_ui_source_path(p)
                    && !super::graph::is_library_module(&d.source)
            })
            .map(|(p, _)| p.clone())
        {
            open_tabs.push(entry);
        }
        let active_tab = open_tabs.last().cloned().or_else(|| open_tabs.first().cloned());

        // Lazily parse only the active tab on startup so 100+ script projects open instantaneously.
        if let Some(active) = active_tab.as_deref()
            && let Some(doc) = documents.get_mut(active)
        {
            doc.ensure_parsed();
        }

        let source_map = source_snapshot(&documents);
        let graph = build_story_graph(&source_map, &startup_script, &BTreeMap::new());
        let node_positions = graph
            .nodes
            .iter()
            .map(|n| (n.id.clone(), n.position))
            .collect();
        let selected_graph_node = active_tab
            .as_deref()
            .and_then(|p| graph.node_for_script(p))
            .map(ToString::to_string);

        let selected_command = active_tab
            .as_deref()
            .and_then(|p| documents.get(p))
            .and_then(|doc| (!doc.commands.is_empty()).then_some(0));

        let started_at = Instant::now();
        let script_count = documents.len();
        let initial_log = LogEntry {
            seq: 1,
            timestamp: "00:00".to_string(),
            level: LogLevel::Info,
            message: format!("Loaded project \"{name}\" ({script_count} scripts)"),
            source_path: None,
            source_line: None,
        };

        Self {
            root,
            name,
            startup_script,
            documents,
            open_tabs,
            active_tab,
            selected_command,
            selected_graph_node,
            graph_folder_scope: None,
            show_call_wires: false,
            show_line_numbers: true,
            script_view_mode: ScriptViewMode::Commands,
            layout_preset: LayoutPreset::Wide,
            search_query: String::new(),
            graph,
            node_positions,
            assets,
            diagnostics: Vec::new(),
            logs: vec![initial_log],
            log_seq: 1,
            log_revision: 1,
            unread_errors: 0,
            unread_warnings: 0,
            log_window_open: false,
            started_at,
            revision: 1,
            graph_revision: 1,
        }
    }

    pub fn bump(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn bump_graph(&mut self) {
        self.graph_revision = self.graph_revision.wrapping_add(1);
        self.bump();
    }

    pub fn push_log(
        &mut self,
        level: LogLevel,
        message: impl Into<String>,
        source_path: Option<String>,
        source_line: Option<usize>,
    ) {
        let secs = self.started_at.elapsed().as_secs();
        let mins = secs / 60;
        let rem = secs % 60;
        self.log_seq = self.log_seq.wrapping_add(1);
        self.logs.push(LogEntry {
            seq: self.log_seq,
            timestamp: format!("{mins:02}:{rem:02}"),
            level,
            message: message.into(),
            source_path,
            source_line,
        });
        if self.logs.len() > 300 {
            let drain = self.logs.len() - 300;
            self.logs.drain(..drain);
        }
        if !self.log_window_open {
            match level {
                LogLevel::Error => self.unread_errors += 1,
                LogLevel::Warn => self.unread_warnings += 1,
                LogLevel::Info => {}
            }
        }
        self.log_revision = self.log_revision.wrapping_add(1);
    }

    pub fn log_info(&mut self, message: impl Into<String>) {
        self.push_log(LogLevel::Info, message, None, None);
    }

    pub fn log_warn(&mut self, message: impl Into<String>) {
        self.push_log(LogLevel::Warn, message, None, None);
    }

    pub fn log_error(&mut self, message: impl Into<String>) {
        self.push_log(LogLevel::Error, message, None, None);
    }

    pub fn toggle_log_window(&mut self) {
        self.log_window_open = !self.log_window_open;
        if self.log_window_open {
            self.unread_errors = 0;
            self.unread_warnings = 0;
        }
        self.log_revision = self.log_revision.wrapping_add(1);
    }

    pub fn set_log_window_open(&mut self, open: bool) {
        if self.log_window_open != open {
            self.log_window_open = open;
            if open {
                self.unread_errors = 0;
                self.unread_warnings = 0;
            }
            self.log_revision = self.log_revision.wrapping_add(1);
        }
    }

    pub fn clear_logs(&mut self) {
        self.logs.clear();
        self.unread_errors = 0;
        self.unread_warnings = 0;
        self.log_revision = self.log_revision.wrapping_add(1);
    }

    pub fn active_doc(&self) -> Option<&ScriptDocument> {
        self.active_tab.as_deref().and_then(|p| self.documents.get(p))
    }

    pub fn active_doc_mut(&mut self) -> Option<&mut ScriptDocument> {
        let path = self.active_tab.clone()?;
        self.documents.get_mut(&path)
    }

    pub fn selected_command_item(&self) -> Option<&CommandItem> {
        let idx = self.selected_command?;
        self.active_doc()?.commands.get(idx)
    }

    pub fn has_dirty_documents(&self) -> bool {
        self.documents.values().any(|d| d.dirty)
    }

    pub fn open_script(&mut self, path: &str) {
        let Some(doc) = self.documents.get_mut(path) else {
            return;
        };
        doc.ensure_parsed();
        let initial_cmd = (!doc.commands.is_empty()).then_some(0);
        if !self.open_tabs.iter().any(|p| p == path) {
            self.open_tabs.push(path.to_string());
        }
        self.active_tab = Some(path.to_string());
        self.selected_command = initial_cmd;
        self.selected_graph_node = self
            .graph
            .node_for_script(path)
            .map(ToString::to_string);
        self.bump();
    }

    pub fn close_tab(&mut self, path: &str) {
        let Some(pos) = self.open_tabs.iter().position(|p| p == path) else {
            return;
        };
        if self.open_tabs.len() <= 1 {
            return;
        }
        self.open_tabs.remove(pos);
        if self.active_tab.as_deref() == Some(path) {
            let next_idx = pos.min(self.open_tabs.len().saturating_sub(1));
            self.active_tab = self.open_tabs.get(next_idx).cloned();
            if let Some(doc) = self.active_doc_mut() {
                doc.ensure_parsed();
            }
            self.selected_command = self
                .active_doc()
                .and_then(|d| (!d.commands.is_empty()).then_some(0));
        }
        self.bump();
    }

    pub fn select_command(&mut self, idx: Option<usize>) {
        self.selected_command = idx;
        self.bump();
    }

    pub fn select_graph_node(&mut self, node_id: Option<String>) {
        self.selected_graph_node = node_id;
        self.bump();
    }

    pub fn update_selected_command_fields(&mut self, fields: CommandFields) -> bool {
        self.apply_selected_command_fields(fields, false)
    }

    /// Applies an Inspector edit directly to the active `.hks` document and saves it to disk
    /// immediately (auto-save without log noise while typing).
    pub fn apply_inspector_edit_and_save(&mut self, fields: CommandFields) -> bool {
        self.apply_selected_command_fields(fields, true)
    }

    fn apply_selected_command_fields(&mut self, fields: CommandFields, auto_save: bool) -> bool {
        let Some(path) = self.active_tab.clone() else {
            return false;
        };
        let Some(cmd_idx) = self.selected_command else {
            return false;
        };
        let next_source = {
            let Some(doc) = self.documents.get(&path) else {
                return false;
            };
            let Some(item) = doc.commands.get(cmd_idx) else {
                return false;
            };
            apply_command_edit(&doc.source, item, &fields)
        };
        let Some(next_source) = next_source else {
            return false;
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            if doc.source == next_source {
                return false;
            }
            doc.apply_new_source(next_source);
            let max_idx = doc.commands.len().saturating_sub(1);
            self.selected_command = (!doc.commands.is_empty()).then_some(cmd_idx.min(max_idx));
        }
        if auto_save {
            let full = self.root.join(&path);
            let write_res = if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating {}: {e}", parent.display()))
                    .and_then(|_| {
                        self.documents
                            .get(&path)
                            .map(|d| fs::write(&full, &d.source))
                            .transpose()
                            .map_err(|e| format!("Failed writing {}: {e}", full.display()))
                    })
            } else {
                Ok(None)
            };
            match write_res {
                Ok(_) => {
                    if let Some(doc) = self.documents.get_mut(&path) {
                        doc.disk_source = doc.source.clone();
                        doc.dirty = false;
                    }
                }
                Err(err) => {
                    self.log_error(err);
                }
            }
        } else {
            self.log_info(format!("Updated {path}"));
        }
        let affects_graph = matches!(
            fields,
            CommandFields::Navigate { .. }
                | CommandFields::Choice { .. }
                | CommandFields::ChoiceOption { .. }
                | CommandFields::Raw { .. }
                | CommandFields::Comment { .. }
        );
        if affects_graph {
            self.rebuild_graph();
        }
        self.bump();
        true
    }

    pub fn replace_active_source(&mut self, next_source: String) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            if let Some(sel) = self.selected_command
                && sel >= doc.commands.len()
            {
                self.selected_command = (!doc.commands.is_empty()).then_some(doc.commands.len() - 1);
            }
        }
        self.rebuild_graph();
        self.bump();
    }

    pub fn insert_command(&mut self, preset: NewCommandPreset) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        let sel = self.selected_command;
        let next_source = {
            let Some(doc) = self.documents.get(&path) else {
                return;
            };
            let after = sel.and_then(|i| doc.commands.get(i));
            insert_command_after(&doc.source, after, preset)
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            let next_sel = sel
                .map(|i| (i + 1).min(doc.commands.len().saturating_sub(1)))
                .unwrap_or_else(|| doc.commands.len().saturating_sub(1));
            self.selected_command = (!doc.commands.is_empty()).then_some(next_sel);
        }
        self.rebuild_graph();
        self.log_info(format!("Inserted {} command", preset.label()));
        self.bump();
    }

    pub fn add_option_to_selected_choice(&mut self) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        let Some(sel) = self.selected_command else {
            return;
        };
        let next_source = {
            let Some(doc) = self.documents.get(&path) else {
                return;
            };
            insert_option_into_choice(&doc.source, &doc.commands, sel)
        };
        let Some(next_source) = next_source else {
            return;
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            // Select the newly appended ChoiceOption.
            if let Some(new_opt) = doc
                .commands
                .iter()
                .rev()
                .find(|c| c.kind == super::CommandKind::ChoiceOption)
            {
                self.selected_command = Some(new_opt.id);
            }
        }
        self.save_path_silent(&path);
        self.rebuild_graph();
        self.log_info("Added choice option");
        self.bump();
    }

    pub fn insert_command_inside_selected_block(&mut self, preset: NewCommandPreset) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        let Some(sel) = self.selected_command else {
            return;
        };
        let next_source = {
            let Some(doc) = self.documents.get(&path) else {
                return;
            };
            let Some(item) = doc.commands.get(sel) else {
                return;
            };
            insert_command_into_block(&doc.source, item, preset)
        };
        let Some(next_source) = next_source else {
            return;
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            let next_sel = (sel + 1).min(doc.commands.len().saturating_sub(1));
            self.selected_command = (!doc.commands.is_empty()).then_some(next_sel);
        }
        self.save_path_silent(&path);
        self.rebuild_graph();
        self.log_info(format!("Added {} inside option", preset.label()));
        self.bump();
    }

    fn save_path_silent(&mut self, path: &str) {
        let full = self.root.join(path);
        let write_res = if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating {}: {e}", parent.display()))
                .and_then(|_| {
                    self.documents
                        .get(path)
                        .map(|d| fs::write(&full, &d.source))
                        .transpose()
                        .map_err(|e| format!("Failed writing {}: {e}", full.display()))
                })
        } else {
            Ok(None)
        };
        match write_res {
            Ok(_) => {
                if let Some(doc) = self.documents.get_mut(path) {
                    doc.disk_source = doc.source.clone();
                    doc.dirty = false;
                }
            }
            Err(err) => {
                self.log_error(err);
            }
        }
    }

    pub fn delete_selected_command(&mut self) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        let Some(sel) = self.selected_command else {
            return;
        };
        let next_source = {
            let Some(doc) = self.documents.get(&path) else {
                return;
            };
            let Some(item) = doc.commands.get(sel) else {
                return;
            };
            delete_command(&doc.source, item)
        };
        let Some(next_source) = next_source else {
            return;
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            self.selected_command = (!doc.commands.is_empty())
                .then_some(sel.min(doc.commands.len().saturating_sub(1)));
        }
        self.rebuild_graph();
        self.log_info("Deleted command");
        self.bump();
    }

    pub fn duplicate_selected_command(&mut self) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        let Some(sel) = self.selected_command else {
            return;
        };
        let next_source = {
            let Some(doc) = self.documents.get(&path) else {
                return;
            };
            let Some(item) = doc.commands.get(sel) else {
                return;
            };
            let line_start = doc.source[..item.span.start]
                .rfind('\n')
                .map(|i| i + 1)
                .unwrap_or(0);
            let line_end = doc.source[item.span.end..]
                .find('\n')
                .map(|off| item.span.end + off)
                .unwrap_or(doc.source.len());
            let snippet = &doc.source[line_start..line_end];
            let mut out = String::with_capacity(doc.source.len() + snippet.len() + 2);
            out.push_str(&doc.source[..line_end]);
            out.push('\n');
            out.push_str(snippet);
            out.push_str(&doc.source[line_end..]);
            out
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            let next_sel = (sel + 1).min(doc.commands.len().saturating_sub(1));
            self.selected_command = (!doc.commands.is_empty()).then_some(next_sel);
        }
        self.rebuild_graph();
        self.log_info("Duplicated command");
        self.bump();
    }

    pub fn focus_playing(&mut self, script: &str, line: Option<usize>) {
        if !self.documents.contains_key(script) {
            return;
        }
        self.open_script(script);
        if let Some(target_line) = line
            && let Some(doc) = self.documents.get(script)
        {
            // Find the exact line match, or closest command at or before `target_line`.
            let best = doc
                .commands
                .iter()
                .filter(|c| c.line <= target_line)
                .max_by_key(|c| c.line)
                .or_else(|| doc.commands.first());
            if let Some(cmd) = best {
                self.selected_command = Some(cmd.id);
            }
        }
        if let Some(node_id) = self.graph.node_for_script(script).map(ToString::to_string) {
            self.selected_graph_node = Some(node_id);
        }
        self.log_info(match line {
            Some(l) => format!("Focused {script}:{l}"),
            None => format!("Focused {script}"),
        });
        self.bump();
    }

    pub fn search_project(&self, query: &str, limit: usize) -> Vec<GlobalSearchHit> {
        let needle = query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        // 1. Script filename / path matches first (mirrors Naninovel Spotlight search).
        for path in self.documents.keys() {
            if path.to_ascii_lowercase().contains(&needle) {
                hits.push(GlobalSearchHit {
                    path: path.clone(),
                    command_index: None,
                    line: None,
                    preview: format!("Script  {path}"),
                });
                if hits.len() >= limit {
                    return hits;
                }
            }
        }
        // 2. Inline source/command content matches across all project scripts
        //    (scans raw lines for unparsed docs so global search stays instant on 100+ scripts).
        for (path, doc) in &self.documents {
            if doc.parsed {
                for item in &doc.commands {
                    if item.summary.to_ascii_lowercase().contains(&needle)
                        || item.raw_source.to_ascii_lowercase().contains(&needle)
                    {
                        hits.push(GlobalSearchHit {
                            path: path.clone(),
                            command_index: Some(item.id),
                            line: Some(item.line),
                            preview: item.summary.clone(),
                        });
                        if hits.len() >= limit {
                            return hits;
                        }
                    }
                }
            } else {
                for (line_idx, raw_line) in doc.source.lines().enumerate() {
                    if raw_line.to_ascii_lowercase().contains(&needle) {
                        hits.push(GlobalSearchHit {
                            path: path.clone(),
                            command_index: None,
                            line: Some(line_idx + 1),
                            preview: raw_line.trim().to_string(),
                        });
                        if hits.len() >= limit {
                            return hits;
                        }
                    }
                }
            }
        }
        hits
    }

    pub fn move_selected_command(&mut self, delta: isize) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        let Some(sel) = self.selected_command else {
            return;
        };
        let result = {
            let Some(doc) = self.documents.get(&path) else {
                return;
            };
            move_top_level_command(&doc.source, &doc.commands, sel, delta)
        };
        let Some((next_source, next_sel)) = result else {
            self.log_warn("Move applies to top-level statements");
            return;
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            self.selected_command = Some(next_sel.min(doc.commands.len().saturating_sub(1)));
        }
        self.rebuild_graph();
        self.bump();
    }

    pub fn format_active_script(&mut self) {
        let Some(path) = self.active_tab.clone() else {
            return;
        };
        let formatted = {
            let Some(doc) = self.documents.get(&path) else {
                return;
            };
            hiraku_script::format::format_source(
                &doc.source,
                hiraku_script::format::FormatOptions::default(),
            )
        };
        match formatted {
            Ok(text) => {
                self.replace_active_source(text);
                self.log_info(format!("Formatted {path}"));
            }
            Err(err) => {
                self.log_error(format!("Format failed: {err:?}"));
                self.bump();
            }
        }
    }

    pub fn create_new_script(&mut self, folder: Option<&str>) {
        let prefix = match folder {
            Some(f) if !f.is_empty() => format!("scripts/{f}"),
            _ => "scripts".to_string(),
        };
        let mut idx = 1usize;
        let path = loop {
            let candidate = format!("{prefix}/scene_{idx}.hks");
            if !self.documents.contains_key(&candidate) {
                break candidate;
            }
            idx += 1;
        };
        let initial = format!(
            "// New scene created in Hiraku Editor.\n\"Narrator\": \"Scene {idx} begins.\"\n"
        );
        self.documents
            .insert(path.clone(), ScriptDocument::from_source(path.clone(), initial, true));
        self.rebuild_graph();
        self.open_script(&path);
        self.log_info(format!("Created {path} (unsaved)"));
        self.bump();
    }

    pub fn create_new_folder_script(&mut self) {
        let mut idx = 1usize;
        let folder = loop {
            let candidate = format!("route_{idx}");
            let prefix = format!("scripts/{candidate}/");
            if !self.documents.keys().any(|k| k.starts_with(&prefix)) {
                break candidate;
            }
            idx += 1;
        };
        self.create_new_script(Some(&folder));
    }

    pub fn undo_active(&mut self) -> bool {
        let Some(path) = self.active_tab.clone() else {
            return false;
        };
        let changed = self.documents.get_mut(&path).is_some_and(ScriptDocument::undo);
        if changed {
            self.rebuild_graph();
            self.log_info(format!("Undo in {path}"));
            self.bump();
        }
        changed
    }

    pub fn redo_active(&mut self) -> bool {
        let Some(path) = self.active_tab.clone() else {
            return false;
        };
        let changed = self.documents.get_mut(&path).is_some_and(ScriptDocument::redo);
        if changed {
            self.rebuild_graph();
            self.log_info(format!("Redo in {path}"));
            self.bump();
        }
        changed
    }

    pub fn save_all_dirty(&mut self) -> Result<usize, String> {
        let mut saved = 0usize;
        let dirty_paths: Vec<String> = self
            .documents
            .values()
            .filter(|d| d.dirty)
            .map(|d| d.path.clone())
            .collect();

        for rel in dirty_paths {
            let full = self.root.join(&rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed creating {}: {e}", parent.display()))?;
            }
            if let Some(doc) = self.documents.get_mut(&rel) {
                fs::write(&full, &doc.source)
                    .map_err(|e| format!("Failed writing {}: {e}", full.display()))?;
                doc.disk_source = doc.source.clone();
                doc.dirty = false;
                saved += 1;
            }
        }
        if saved == 0 {
            self.log_info("All scripts already saved");
        } else {
            self.log_info(format!("Saved {saved} script(s)"));
        }
        self.bump();
        Ok(saved)
    }

    pub fn run_diagnostics(&mut self) {
        let all_sources: Vec<ScriptSource> = self
            .documents
            .values()
            .map(|d| ScriptSource {
                path: d.path.clone(),
                namespace: None,
                source: d.source.clone(),
            })
            .collect();

        let mut diags = hiraku_engine::authoring::check_story_sources(all_sources.clone());
        diags.extend(hiraku_engine::authoring::check_ui_sources(all_sources));
        self.diagnostics = diags
            .into_iter()
            .map(|d| {
                let first = d.labels.first();
                let path = first
                    .map(|l| l.source.as_str().to_string())
                    .unwrap_or_else(|| self.startup_script.clone());
                let (line, column) = first
                    .and_then(|l| {
                        self.documents
                            .get(&path)
                            .map(|doc| byte_offset_to_line_col(&doc.source, l.span.start))
                    })
                    .map_or((None, None), |(l, c)| (Some(l), Some(c)));
                EditorDiagnostic {
                    path,
                    line,
                    column,
                    message: d.message,
                }
            })
            .collect();

        if self.diagnostics.is_empty() {
            self.log_info("Check passed: 0 issues");
        } else {
            let count = self.diagnostics.len();
            self.log_error(format!("Check found {count} issue(s)"));
            let items: Vec<(String, Option<usize>, String)> = self
                .diagnostics
                .iter()
                .map(|d| (d.path.clone(), d.line, format!("{} — {}", d.display_location(), d.message)))
                .collect();
            for (path, line, msg) in items {
                self.push_log(LogLevel::Error, msg, Some(path), line);
            }
        }
        self.bump();
    }

    pub fn apply_runtime_diagnostics(
        &mut self,
        diags: &[hiraku_engine::runtime_control::RuntimeDiagnostic],
        last_error: Option<&str>,
    ) {
        self.diagnostics = diags
            .iter()
            .map(|d| EditorDiagnostic {
                path: if d.path.is_empty() {
                    self.startup_script.clone()
                } else {
                    d.path.clone()
                },
                line: d.line,
                column: d.column,
                message: d.message.clone(),
            })
            .collect();
        if self.diagnostics.is_empty()
            && let Some(err) = last_error
        {
            self.diagnostics.push(EditorDiagnostic {
                path: self.startup_script.clone(),
                line: None,
                column: None,
                message: err.to_string(),
            });
        }
        if !self.diagnostics.is_empty() {
            let count = self.diagnostics.len();
            self.log_error(format!("Runtime error ({count} issue(s))"));
            let items: Vec<(String, Option<usize>, String)> = self
                .diagnostics
                .iter()
                .map(|d| (d.path.clone(), d.line, format!("{} — {}", d.display_location(), d.message)))
                .collect();
            for (path, line, msg) in items {
                self.push_log(LogLevel::Error, msg, Some(path), line);
            }
        }
        self.bump();
    }

    pub fn rebuild_graph(&mut self) {
        let snapshot = source_snapshot(&self.documents);
        self.graph = build_story_graph(&snapshot, &self.startup_script, &self.node_positions);
        for node in &self.graph.nodes {
            self.node_positions
                .entry(node.id.clone())
                .or_insert(node.position);
        }
        self.graph_revision = self.graph_revision.wrapping_add(1);
    }

    pub fn auto_layout_graph(&mut self) {
        compute_auto_layout(&mut self.graph, &self.startup_script);
        self.node_positions.clear();
        for node in &self.graph.nodes {
            self.node_positions.insert(node.id.clone(), node.position);
        }
        self.log_info("Auto-arranged Story Graph");
        self.bump_graph();
    }
}

fn source_snapshot(docs: &BTreeMap<String, ScriptDocument>) -> BTreeMap<String, String> {
    docs.iter()
        .map(|(k, v)| (k.clone(), v.source.clone()))
        .collect()
}

#[derive(Default)]
struct SettingsHints {
    name: Option<String>,
    startup: Option<String>,
}

fn read_settings_hints(root: &Path) -> SettingsHints {
    let Ok(settings_text) = fs::read_to_string(root.join("settings.hson")) else {
        return SettingsHints::default();
    };
    if let Ok(map) = hiraku_script::hson::from_str::<hiraku_script::hson::HsonMap>(&settings_text) {
        let take_str = |key: &str| match map.get(key) {
            Some(hiraku_script::hson::HsonValue::String(s)) => {
                let t = s.trim();
                (!t.is_empty()).then(|| t.to_string())
            }
            _ => None,
        };
        return SettingsHints {
            name: take_str("name"),
            startup: take_str("startup"),
        };
    }
    let mut hints = SettingsHints::default();
    for line in settings_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("startup:") {
            let val = rest.trim().trim_end_matches(',').trim().trim_matches('"');
            if !val.is_empty() {
                hints.startup = Some(val.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("name:") {
            let val = rest.trim().trim_end_matches(',').trim().trim_matches('"');
            if !val.is_empty() {
                hints.name = Some(val.to_string());
            }
        }
    }
    hints
}

fn byte_offset_to_line_col(source: &str, byte_offset: usize) -> (usize, usize) {
    let clamped = byte_offset.min(source.len());
    let prefix = &source[..clamped];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = prefix
        .rsplit_once('\n')
        .map_or(prefix.chars().count(), |(_, tail)| tail.chars().count())
        + 1;
    (line, col)
}

fn collect_project_files(
    root: &Path,
    dir: &Path,
    docs: &mut BTreeMap<String, ScriptDocument>,
    assets: &mut AssetCatalogIndex,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        if name.starts_with('.') || name == "target" {
            continue;
        }
        if path.is_dir() {
            collect_project_files(root, &path, docs, assets);
            continue;
        }
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel_str = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");

        if rel_str.ends_with(".hks") {
            if let Ok(source) = fs::read_to_string(&path) {
                if hiraku_ui::is_ui_source_path(&rel_str) {
                    assets.ui_scripts.push(rel_str.clone());
                }
                docs.insert(
                    rel_str.clone(),
                    ScriptDocument::from_source_lazy(rel_str, source, false),
                );
            }
        } else if rel_str.ends_with(".texture.hson") {
            assets.textures.push(rel_str);
        } else if rel_str.ends_with(".char.hson") {
            assets.characters.push(rel_str);
        } else if rel_str.ends_with(".ogg")
            || rel_str.ends_with(".wav")
            || rel_str.ends_with(".flac")
            || rel_str.ends_with(".mp3")
        {
            assets.audio.push(rel_str);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_demo_project_and_passes_engine_diagnostics() {
        let demo_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("demo_project");
        let mut project = EditorProject::load_directory(&demo_dir);
        assert!(project.documents.contains_key("startup.hks"));
        assert!(project.documents.contains_key("scripts/entry.hks"));
        assert!(project.graph.nodes.len() >= 5);
        project.run_diagnostics();
        assert!(
            project.diagnostics.is_empty(),
            "demo_project diagnostics: {:?}",
            project.diagnostics
        );
        hiraku_engine::validate_configured_story_project(&demo_dir, "settings.hson", "startup.hks")
            .expect("demo_project should pass full hiraku_engine validation");
    }

    #[test]
    fn edit_command_updates_graph_and_supports_undo_redo() {
        let demo_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("demo_project");
        let mut project = EditorProject::load_directory(&demo_dir);
        project.open_script("scripts/entry.hks");
        let orig = project.active_doc().unwrap().source.clone();

        project.insert_command(NewCommandPreset::Dialogue);
        assert!(project.has_dirty_documents());
        assert_ne!(project.active_doc().unwrap().source, orig);

        assert!(project.undo_active());
        assert_eq!(project.active_doc().unwrap().source, orig);
        assert!(!project.has_dirty_documents());

        assert!(project.redo_active());
        assert!(project.has_dirty_documents());
    }
}
