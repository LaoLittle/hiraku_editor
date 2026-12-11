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
    insert_command_after, insert_command_into_block, insert_else_into_if,
    insert_option_into_choice, move_top_level_command, parse_command_list,
};
use super::graph::{
    StoryGraph, build_story_graph, compute_auto_layout, compute_script_may_return,
    display_script_name, find_unreachable_after_navigation, nested_story_folder,
};
use super::workspace::{
    ProjectMetadata, ProjectStructure, WorkspaceSession, load_project_metadata,
    load_workspace_session, read_runtime_settings_summary, save_project_metadata,
    save_workspace_session, scope_key,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum GraphScope {
    #[default]
    Root,
    Folder(String),
    Script(String),
}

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
    /// Runtime assets directory (`<workspace>/project/` for Workspace projects, or `<dir>` for legacy projects).
    pub root: PathBuf,
    /// Top-level workspace directory (`<workspace>/` for Workspace projects, or `<dir>` for legacy projects).
    pub workspace_root: PathBuf,
    pub structure: ProjectStructure,
    pub metadata: ProjectMetadata,
    /// Per-scope user-arranged graph node positions (`"root"`, `"folder:..."`, `"script:..."`).
    pub scoped_positions: BTreeMap<String, BTreeMap<String, Vec2>>,
    pub initial_session: WorkspaceSession,
    pub metadata_dirty: bool,
    pub session_dirty: bool,
    pub name: String,
    pub settings_icon: Option<String>,
    pub canvas_size: (u32, u32),
    pub startup_script: String,
    pub documents: BTreeMap<String, ScriptDocument>,
    pub open_tabs: Vec<String>,
    pub active_tab: Option<String>,
    pub selected_command: Option<usize>,
    pub selected_graph_node: Option<String>,
    pub graph_scope: GraphScope,
    pub expand_all_if_blocks: bool,
    pub show_call_wires: bool,
    pub show_line_numbers: bool,
    pub pending_scroll_to_command: Option<usize>,
    pub script_view_mode: ScriptViewMode,
    pub layout_preset: LayoutPreset,
    pub search_query: String,
    pub graph: StoryGraph,
    pub script_may_return: BTreeMap<String, bool>,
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
    pub fn load_directory(dir: impl AsRef<Path>) -> Self {
        let dir_path = dir.as_ref();
        let canonical = fs::canonicalize(dir_path).unwrap_or_else(|_| dir_path.to_path_buf());
        let structure = ProjectStructure::detect(&canonical).unwrap_or_else(|| {
            ProjectStructure {
                workspace_root: canonical.clone(),
                assets_dir: canonical.join("project"),
                temp_dir: canonical.join("temp"),
                build_dir: canonical.join("build"),
            }
        });
        let workspace_root = structure.display_root().to_path_buf();
        let root = structure.assets_dir().to_path_buf();

        let metadata = load_project_metadata(&structure.project_manifest_path()).unwrap_or_default();
        let scoped_positions = metadata.graph_positions.clone();

        let session = load_workspace_session(&structure.workspace_session_path()).unwrap_or_default();
        let settings_summary = read_runtime_settings_summary(&root.join("settings.hson"));
        let name = settings_summary
            .name
            .or_else(|| {
                workspace_root
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "Untitled Project".to_string());
        let settings_icon = settings_summary.icon;
        let canvas_size = settings_summary.canvas_size.unwrap_or((1920, 1080));
        let startup_script = settings_summary
            .startup
            .unwrap_or_else(|| "startup.hks".into());

        let mut documents = BTreeMap::new();
        let mut assets = AssetCatalogIndex::default();
        collect_project_files(&root, &root, &mut documents, &mut assets);
        assets.textures.sort();
        assets.characters.sort();
        assets.audio.sort();
        assets.ui_scripts.sort();

        // Restore previously open tabs from `temp/workspace.hson` when still valid;
        // otherwise open startup + first non-module story script.
        let mut open_tabs: Vec<String> = session
            .open_tabs
            .iter()
            .filter(|p| documents.contains_key(p.as_str()))
            .cloned()
            .collect();
        if open_tabs.is_empty() {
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
        }
        let active_tab = session
            .active_tab
            .as_ref()
            .filter(|p| open_tabs.iter().any(|t| t == *p))
            .cloned()
            .or_else(|| open_tabs.last().cloned())
            .or_else(|| open_tabs.first().cloned());

        // Validate restored graph scope against loaded documents.
        let graph_scope = match &session.graph_scope {
            GraphScope::Root => GraphScope::Root,
            GraphScope::Folder(f) => {
                let exists = documents
                    .keys()
                    .any(|k| nested_story_folder(k).as_deref() == Some(f.as_str()));
                if exists {
                    GraphScope::Folder(f.clone())
                } else {
                    GraphScope::Root
                }
            }
            GraphScope::Script(s) => {
                if documents.contains_key(s.as_str()) && !hiraku_ui::is_ui_source_path(s) {
                    GraphScope::Script(s.clone())
                } else {
                    GraphScope::Root
                }
            }
        };

        // Lazily parse only the active tab on startup so 100+ script projects open instantaneously.
        if let Some(active) = active_tab.as_deref()
            && let Some(doc) = documents.get_mut(active)
        {
            doc.ensure_parsed();
        }

        let source_map = source_snapshot(&documents);
        let script_may_return = compute_script_may_return(&source_map);
        let saved_root_positions = scoped_positions
            .get("root")
            .cloned()
            .unwrap_or_default();
        let graph = build_story_graph(&source_map, &startup_script, &saved_root_positions);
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
            workspace_root,
            structure,
            metadata,
            scoped_positions,
            metadata_dirty: false,
            session_dirty: false,
            name,
            settings_icon,
            canvas_size,
            startup_script,
            documents,
            open_tabs,
            active_tab,
            selected_command,
            selected_graph_node,
            graph_scope,
            expand_all_if_blocks: session.expand_all_if_blocks,
            show_call_wires: session.show_call_wires,
            show_line_numbers: session.show_line_numbers,
            pending_scroll_to_command: None,
            script_view_mode: ScriptViewMode::Commands,
            layout_preset: session.layout_preset,
            initial_session: session,
            search_query: String::new(),
            graph,
            script_may_return,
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
        self.selected_graph_node = match &self.graph_scope {
            GraphScope::Root => self.graph.node_for_script(path).map(ToString::to_string),
            GraphScope::Folder(_) => Some(path.to_string()),
            GraphScope::Script(scope_path) if scope_path == path => {
                self.selected_graph_node.clone()
            }
            GraphScope::Script(_) => self.selected_graph_node.clone(),
        };
        self.session_dirty = true;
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
        self.session_dirty = true;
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

    pub fn enter_folder_scope(&mut self, folder: String) {
        self.log_info(format!("Opened folder: Home > {folder}"));
        if self
            .active_tab
            .as_deref()
            .is_some_and(|p| nested_story_folder(p).as_deref() == Some(folder.as_str()))
        {
            self.selected_graph_node = self.active_tab.clone();
        } else {
            self.selected_graph_node = None;
        }
        self.graph_scope = GraphScope::Folder(folder);
        self.session_dirty = true;
        self.bump_graph();
    }

    pub fn enter_script_scope(&mut self, path: String) {
        if !self.documents.contains_key(&path) || hiraku_ui::is_ui_source_path(&path) {
            return;
        }
        self.open_script(&path);
        let name = display_script_name(&path);
        if let Some(folder) = nested_story_folder(&path) {
            self.log_info(format!("Script CFG: Home > {folder} > {name}"));
        } else {
            self.log_info(format!("Script CFG: Home > {name}"));
        }
        self.selected_graph_node = None;
        self.graph_scope = GraphScope::Script(path);
        self.session_dirty = true;
        self.bump_graph();
    }

    /// Steps up one level in the 3-level Story Graph hierarchy (`Script -> Folder -> Root`).
    pub fn step_up_graph_scope(&mut self) -> bool {
        match self.graph_scope.clone() {
            GraphScope::Root => false,
            GraphScope::Folder(_) => {
                self.graph_scope = GraphScope::Root;
                self.session_dirty = true;
                self.log_info("Graph scope: Home");
                self.bump_graph();
                true
            }
            GraphScope::Script(path) => {
                if let Some(folder) = nested_story_folder(&path) {
                    self.log_info(format!("Graph scope: Home > {folder}"));
                    self.graph_scope = GraphScope::Folder(folder);
                } else {
                    self.log_info("Graph scope: Home");
                    self.graph_scope = GraphScope::Root;
                }
                self.session_dirty = true;
                self.bump_graph();
                true
            }
        }
    }

    /// Selects the first command covering `line` in `script_path` and requests Command List auto-scroll.
    pub fn jump_to_script_line(&mut self, script_path: &str, line: usize) {
        if self.active_tab.as_deref() != Some(script_path) {
            self.open_script(script_path);
        }
        if let Some(doc) = self.documents.get(script_path) {
            let best = doc
                .commands
                .iter()
                .find(|c| c.line >= line)
                .or_else(|| doc.commands.iter().filter(|c| c.line <= line).max_by_key(|c| c.line))
                .or_else(|| doc.commands.first());
            if let Some(cmd) = best {
                self.selected_command = Some(cmd.id);
                self.pending_scroll_to_command = Some(cmd.id);
                self.bump();
            }
        }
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
                | CommandFields::If { .. }
                | CommandFields::Else
                | CommandFields::Raw { .. }
                | CommandFields::Comment { .. }
        );
        if affects_graph {
            self.rebuild_graph();
        } else if matches!(&self.graph_scope, GraphScope::Script(p) if p == &path) {
            // Keep Level-3 Basic Block preview lines & line ranges live while editing.
            self.graph_revision = self.graph_revision.wrapping_add(1);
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

    pub fn add_else_to_selected_if(&mut self) {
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
            insert_else_into_if(&doc.source, item)
        };
        let Some(next_source) = next_source else {
            return;
        };
        if let Some(doc) = self.documents.get_mut(&path) {
            doc.apply_new_source(next_source);
            if let Some(else_cmd) = doc
                .commands
                .iter()
                .skip(sel + 1)
                .find(|c| c.fields == CommandFields::Else)
            {
                self.selected_command = Some(else_cmd.id);
            }
        }
        self.save_path_silent(&path);
        self.rebuild_graph();
        self.log_info("Added else branch");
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
        self.create_new_script_at(folder, None);
    }

    pub fn create_new_script_at(&mut self, folder: Option<&str>, position: Option<Vec2>) -> String {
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
        // Write new script directly to disk so live preview & diagnostics see it immediately.
        let full = self.root.join(&path);
        let mut wrote_disk = false;
        if let Some(parent) = full.parent()
            && fs::create_dir_all(parent).is_ok()
            && fs::write(&full, &initial).is_ok()
        {
            wrote_disk = true;
        }
        self.documents.insert(
            path.clone(),
            ScriptDocument::from_source(path.clone(), initial, !wrote_disk),
        );
        if let Some(pos) = position {
            match (&self.graph_scope, folder) {
                (GraphScope::Folder(active_f), Some(f)) if active_f == f => {
                    let key = scope_key(&self.graph_scope);
                    self.scoped_positions
                        .entry(key)
                        .or_default()
                        .insert(format!("script:{path}"), pos);
                }
                (_, Some(f)) if !f.is_empty() => {
                    let node_id = format!("folder:{f}");
                    self.scoped_positions
                        .entry("root".to_string())
                        .or_default()
                        .insert(node_id.clone(), pos);
                    self.node_positions.insert(node_id, pos);
                }
                _ => {
                    let node_id = format!("script:{path}");
                    self.scoped_positions
                        .entry("root".to_string())
                        .or_default()
                        .insert(node_id.clone(), pos);
                    self.node_positions.insert(node_id, pos);
                }
            }
            self.metadata_dirty = true;
        }
        self.rebuild_graph();
        self.open_script(&path);
        self.log_info(format!("Created {path}"));
        self.bump_graph();
        path
    }

    pub fn create_new_folder_script(&mut self) {
        self.create_new_folder_script_at(None);
    }

    pub fn create_new_folder_script_at(&mut self, position: Option<Vec2>) -> String {
        let mut idx = 1usize;
        let folder = loop {
            let candidate = format!("route_{idx}");
            let prefix = format!("scripts/{candidate}/");
            if !self.documents.keys().any(|k| k.starts_with(&prefix)) {
                break candidate;
            }
            idx += 1;
        };
        self.create_new_script_at(Some(&folder), position)
    }

    pub fn delete_script(&mut self, path: &str) -> bool {
        if path == self.startup_script {
            self.log_warn(format!("Cannot delete startup script `{path}`"));
            self.bump();
            return false;
        }
        if self.documents.remove(path).is_none() {
            return false;
        }
        let full = self.root.join(path);
        if full.is_file()
            && let Err(err) = fs::remove_file(&full)
        {
            self.log_warn(format!("Could not remove {} from disk: {err}", full.display()));
        }
        // Clean up empty nested story folder on disk if all scripts inside it were deleted.
        if let Some(folder) = nested_story_folder(path) {
            let folder_dir = self.root.join("scripts").join(&folder);
            if folder_dir.is_dir()
                && fs::read_dir(&folder_dir).is_ok_and(|mut it| it.next().is_none())
            {
                let _ = fs::remove_dir(&folder_dir);
            }
        }
        self.open_tabs.retain(|t| t != path);
        if self.active_tab.as_deref() == Some(path) {
            if self.open_tabs.is_empty()
                && let Some(fallback) = self
                    .documents
                    .contains_key(&self.startup_script)
                    .then(|| self.startup_script.clone())
                    .or_else(|| self.documents.keys().next().cloned())
            {
                self.open_tabs.push(fallback);
            }
            self.active_tab = self.open_tabs.last().cloned();
            if let Some(doc) = self.active_doc_mut() {
                doc.ensure_parsed();
            }
            self.selected_command = self
                .active_doc()
                .and_then(|d| (!d.commands.is_empty()).then_some(0));
        }
        if matches!(&self.graph_scope, GraphScope::Script(p) if p == path) {
            self.step_up_graph_scope();
        }
        let node_id = format!("script:{path}");
        self.node_positions.remove(&node_id);
        for scope_map in self.scoped_positions.values_mut() {
            scope_map.remove(&node_id);
        }
        self.scoped_positions.remove(&format!("script:{path}"));
        if self.selected_graph_node.as_deref() == Some(node_id.as_str()) {
            self.selected_graph_node = None;
        }
        self.metadata_dirty = true;
        self.session_dirty = true;
        self.rebuild_graph();
        self.log_info(format!("Deleted {path}"));
        self.bump_graph();
        true
    }

    pub fn delete_folder(&mut self, folder: &str) -> usize {
        let targets: Vec<String> = self
            .documents
            .keys()
            .filter(|p| {
                nested_story_folder(p).as_deref() == Some(folder)
                    && p.as_str() != self.startup_script
            })
            .cloned()
            .collect();
        let mut deleted = 0usize;
        for path in targets {
            if self.delete_script(&path) {
                deleted += 1;
            }
        }
        if deleted > 0 {
            let folder_node_id = format!("folder:{folder}");
            self.node_positions.remove(&folder_node_id);
            for scope_map in self.scoped_positions.values_mut() {
                scope_map.remove(&folder_node_id);
            }
            self.scoped_positions.remove(&folder_node_id);
            if matches!(&self.graph_scope, GraphScope::Folder(f) if f == folder) {
                self.graph_scope = GraphScope::Root;
            }
            self.metadata_dirty = true;
            self.session_dirty = true;
            self.rebuild_graph();
            self.log_info(format!("Deleted folder `{folder}` ({deleted} script(s))"));
            self.bump_graph();
        }
        deleted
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

        let snapshot = source_snapshot(&self.documents);
        let unreachable_warnings =
            find_unreachable_after_navigation(&snapshot, &self.script_may_return);
        for w in &unreachable_warnings {
            self.push_log(
                LogLevel::Warn,
                format!("{}:{} — {}", w.path, w.line, w.message),
                Some(w.path.clone()),
                Some(w.line),
            );
        }

        if self.diagnostics.is_empty() {
            if unreachable_warnings.is_empty() {
                self.log_info("Check passed: 0 issues");
            } else {
                self.log_warn(format!(
                    "Check passed: 0 errors, {} unreachable warning(s)",
                    unreachable_warnings.len()
                ));
            }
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

    pub fn set_node_position(&mut self, node_id: String, pos: Vec2) {
        let key = scope_key(&self.graph_scope);
        self.scoped_positions
            .entry(key)
            .or_default()
            .insert(node_id.clone(), pos);
        if self.graph_scope == GraphScope::Root {
            self.node_positions.insert(node_id.clone(), pos);
            if let Some(node) = self.graph.node_mut(&node_id) {
                node.position = pos;
            }
        }
        self.metadata_dirty = true;
    }

    pub fn positions_for_scope(&self, scope: &GraphScope) -> Option<&BTreeMap<String, Vec2>> {
        self.scoped_positions.get(&scope_key(scope))
    }

    pub fn persist_metadata_and_session(
        &mut self,
        left_width: f32,
        right_width: f32,
        viewport_ratio: f32,
    ) {
        if self.metadata_dirty {
            self.metadata.graph_positions = self.scoped_positions.clone();
            let target = self.structure.project_manifest_path();
            if let Err(err) = save_project_metadata(&target, &self.metadata) {
                self.log_warn(format!("Could not save editor metadata: {err}"));
            } else {
                self.metadata_dirty = false;
            }
        }
        if self.session_dirty {
            let session = WorkspaceSession {
                open_tabs: self.open_tabs.clone(),
                active_tab: self.active_tab.clone(),
                graph_scope: self.graph_scope.clone(),
                show_call_wires: self.show_call_wires,
                expand_all_if_blocks: self.expand_all_if_blocks,
                show_line_numbers: self.show_line_numbers,
                layout_preset: self.layout_preset,
                left_width,
                right_width,
                viewport_ratio,
            };
            let target = self.structure.workspace_session_path();
            if let Err(err) = save_workspace_session(&target, &session) {
                self.log_warn(format!("Could not save workspace session: {err}"));
            } else {
                self.session_dirty = false;
            }
        }
    }

    pub fn flush_metadata_and_session(
        &mut self,
        left_width: f32,
        right_width: f32,
        viewport_ratio: f32,
    ) {
        self.session_dirty = true;
        self.persist_metadata_and_session(left_width, right_width, viewport_ratio);
    }

    pub fn rebuild_graph(&mut self) {
        let snapshot = source_snapshot(&self.documents);
        self.script_may_return = compute_script_may_return(&snapshot);
        self.graph = build_story_graph(&snapshot, &self.startup_script, &self.node_positions);
        for node in &self.graph.nodes {
            self.node_positions
                .entry(node.id.clone())
                .or_insert(node.position);
        }
        self.graph_revision = self.graph_revision.wrapping_add(1);
    }

    pub fn auto_layout_graph(&mut self) {
        let key = scope_key(&self.graph_scope);
        self.scoped_positions.remove(&key);
        if self.graph_scope == GraphScope::Root {
            compute_auto_layout(&mut self.graph, &self.startup_script);
            self.node_positions.clear();
            for node in &self.graph.nodes {
                self.node_positions.insert(node.id.clone(), node.position);
            }
        }
        self.metadata_dirty = true;
        self.log_info("Auto-arranged Story Graph");
        self.bump_graph();
    }
}

fn source_snapshot(docs: &BTreeMap<String, ScriptDocument>) -> BTreeMap<String, String> {
    docs.iter()
        .map(|(k, v)| (k.clone(), v.source.clone()))
        .collect()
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
        assert_eq!(project.root, demo_dir.join("project"));
        assert!(project.documents.contains_key("startup.hks"));
        assert!(project.documents.contains_key("scripts/entry.hks"));
        assert!(project.graph.nodes.len() >= 5);
        project.run_diagnostics();
        assert!(
            project.diagnostics.is_empty(),
            "demo_project diagnostics: {:?}",
            project.diagnostics
        );
        hiraku_engine::validate_configured_story_project(
            &project.root,
            "settings.hson",
            "startup.hks",
        )
        .expect("demo_project/project should pass full hiraku_engine validation");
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

    #[test]
    fn scaffolded_workspace_validates_with_engine_and_persists_node_positions() {
        let tmp = std::env::temp_dir().join(format!(
            "hiraku_editor_scaffold_engine_test_{}",
            super::super::workspace::unix_now_secs()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let ws_root =
            super::super::workspace::scaffold_new_project(&tmp, "Moonlit Tale", (1920, 1080))
                .expect("scaffold project");
        let mut project = EditorProject::load_directory(&ws_root);
        assert_eq!(project.workspace_root, ws_root);
        assert_eq!(project.root, ws_root.join("project"));
        assert_eq!(project.name, "Moonlit Tale");
        assert_eq!(project.canvas_size, (1920, 1080));

        project.run_diagnostics();
        assert!(
            project.diagnostics.is_empty(),
            "scaffolded project diagnostics: {:?}",
            project.diagnostics
        );
        hiraku_engine::validate_configured_story_project(
            &project.root,
            "settings.hson",
            "startup.hks",
        )
        .expect("scaffolded project/ should pass full hiraku_engine validation");

        // Drag a node in Root scope and one in Script scope, then persist & reload.
        project.set_node_position("script:startup.hks".into(), Vec2::new(412.0, 228.0));
        project.enter_script_scope("scripts/entry.hks".into());
        project.set_node_position("block:0".into(), Vec2::new(64.0, 96.0));
        project.persist_metadata_and_session(360.0, 320.0, 0.45);

        let reloaded = EditorProject::load_directory(&ws_root);
        assert_eq!(
            reloaded.node_positions.get("script:startup.hks").copied(),
            Some(Vec2::new(412.0, 228.0))
        );
        assert_eq!(
            reloaded.graph_scope,
            GraphScope::Script("scripts/entry.hks".into())
        );
        assert_eq!(
            reloaded
                .positions_for_scope(&GraphScope::Script("scripts/entry.hks".into()))
                .and_then(|m| m.get("block:0").copied()),
            Some(Vec2::new(64.0, 96.0))
        );
        assert_eq!(reloaded.initial_session.left_width, 360.0);

        // Create script at specific world position, then delete it (and verify startup is protected).
        let mut p2 = EditorProject::load_directory(&ws_root);
        let created = p2.create_new_script_at(None, Some(Vec2::new(777.0, 333.0)));
        assert!(p2.root.join(&created).is_file());
        assert_eq!(
            p2.node_positions.get(&format!("script:{created}")).copied(),
            Some(Vec2::new(777.0, 333.0))
        );
        assert!(!p2.delete_script("startup.hks"), "startup script must be protected");
        assert!(p2.delete_script(&created));
        assert!(!p2.documents.contains_key(&created));
        assert!(!p2.root.join(&created).exists());

        let _ = fs::remove_dir_all(&tmp);
    }
}
