//! Center-bottom panel: Interactive Story Flow Node Graph.
//!
//! Architecture adapts `jackdaw_node_graph`:
//! - Clipped viewport + GPU procedural grid background (`GraphGridMaterial`)
//! - Inner pan/zoom transformed world (`UiTransform`) hosting draggable Script & Folder cards
//! - Full-viewport GPU SDF cubic Bezier wires (`ConnectionMaterial`) updated in `PostUpdate`
//!   after `UiSystems::Layout` for zero-lag endpoint tracking.
//! - Conditional branches render as dashed green wires; direct `goto`/`call` as solid grey wires.

use bevy::{
    feathers::{
        constants::{fonts, size},
        controls::{ButtonVariant, FeathersToolButton},
    },
    input::mouse::{MouseMotion, MouseScrollUnit, MouseWheel},
    input_focus::InputFocus,
    picking::{cursor::EntityCursor, hover::HoverMap},
    prelude::*,
    reflect::TypePath,
    render::render_resource::AsBindGroup,
    shader::ShaderRef,
    text::{EditableText, FontSourceTemplate},
    ui::{UiGlobalTransform, UiSystems},
    ui_widgets::Activate,
    window::{RequestRedraw, SystemCursorIcon},
};
use hiraku_engine::runtime_control::{RuntimeControl, RuntimeControlStatus};

use crate::icons::{self, Icon};
use crate::layout::Tooltip;
use crate::model::{
    BasicBlockKind, EditorProject, GraphNodeData, GraphNodeKind, GraphScope, StoryGraph,
    graph::{build_folder_subgraph, build_script_cfg_graph, display_script_name, nested_story_folder},
};
use crate::theme::{color_to_linear_vec4, colors};
use crate::ui::viewport::ViewportPlaybackState;

const MIN_ZOOM: f32 = 0.15;
const MAX_ZOOM: f32 = 2.5;
const MINIMAP_W: f32 = 188.0;
const MINIMAP_H: f32 = 118.0;
const MINIMAP_PAD: f32 = 10.0;
const MINIMAP_NODE_W: f32 = 236.0;
const MINIMAP_NODE_H: f32 = 120.0;
const MAX_FOLDER_PREVIEW_SCRIPTS: usize = 6;
const MAX_COLLAPSED_BADGES: usize = 6;

#[derive(AsBindGroup, Asset, TypePath, Debug, Clone)]
pub struct ConnectionMaterial {
    #[uniform(0)]
    pub p0: Vec2,
    #[uniform(0)]
    pub p1: Vec2,
    #[uniform(0)]
    pub p2: Vec2,
    #[uniform(0)]
    pub p3: Vec2,
    #[uniform(0)]
    pub color: Vec4,
    #[uniform(0)]
    pub width: f32,
    #[uniform(0)]
    pub feather: f32,
    #[uniform(0)]
    pub dash_count: f32,
    #[uniform(0)]
    pub dash_ratio: f32,
    #[uniform(0)]
    pub dash_offset: f32,
    #[uniform(0)]
    pub fade_end: f32,
}

impl Default for ConnectionMaterial {
    fn default() -> Self {
        Self {
            p0: Vec2::ZERO,
            p1: Vec2::ZERO,
            p2: Vec2::ZERO,
            p3: Vec2::ZERO,
            color: color_to_linear_vec4(colors::WIRE_DIRECT),
            width: 2.2,
            feather: 1.0,
            dash_count: 0.0,
            dash_ratio: 0.55,
            dash_offset: 0.0,
            fade_end: 0.0,
        }
    }
}

impl UiMaterial for ConnectionMaterial {
    fn fragment_shader() -> ShaderRef {
        "embedded://hiraku_editor/shaders/connection.wesl".into()
    }
}

#[derive(AsBindGroup, Asset, TypePath, Debug, Clone)]
pub struct GraphGridMaterial {
    #[uniform(0)]
    pub offset: Vec2,
    #[uniform(0)]
    pub zoom: f32,
    #[uniform(0)]
    pub spacing: f32,
    #[uniform(0)]
    pub bg_color: Vec4,
    #[uniform(0)]
    pub minor_color: Vec4,
    #[uniform(0)]
    pub major_color: Vec4,
}

impl Default for GraphGridMaterial {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            zoom: 1.0,
            spacing: 24.0,
            bg_color: color_to_linear_vec4(colors::GRAPH_BG),
            minor_color: color_to_linear_vec4(colors::GRAPH_GRID_MINOR),
            major_color: color_to_linear_vec4(colors::GRAPH_GRID_MAJOR),
        }
    }
}

impl UiMaterial for GraphGridMaterial {
    fn fragment_shader() -> ShaderRef {
        "embedded://hiraku_editor/shaders/graph_grid.wesl".into()
    }
}

#[derive(Resource, Clone, Debug)]
pub struct GraphCanvasView {
    pub offset: Vec2,
    pub zoom: f32,
    pub target_offset: Vec2,
    pub target_zoom: f32,
    pub panning: bool,
    pub dragging_node: Option<String>,
    pub dragging_minimap: bool,
    pub drag_minimap_scale: f32,
    pub minimap_frame_hovered: bool,
    pub last_click: Option<(String, f64)>,
    pub minimap_origin: Vec2,
    pub minimap_scale: f32,
}

impl Default for GraphCanvasView {
    fn default() -> Self {
        let initial_offset = Vec2::new(24.0, 20.0);
        let initial_zoom = 0.92;
        Self {
            offset: initial_offset,
            zoom: initial_zoom,
            target_offset: initial_offset,
            target_zoom: initial_zoom,
            panning: false,
            dragging_node: None,
            dragging_minimap: false,
            drag_minimap_scale: 0.12,
            minimap_frame_hovered: false,
            last_click: None,
            minimap_origin: Vec2::ZERO,
            minimap_scale: 0.12,
        }
    }
}

#[derive(Component, Default, Clone, Copy)]
pub struct GraphViewport;

#[derive(Component, Default, Clone, Copy)]
pub struct GraphGridSurface;

#[derive(Component, Default, Clone, Copy)]
pub struct GraphWorldLayer;

#[derive(Component, Default, Clone, Copy)]
pub struct GraphWireLayer;

#[derive(Component, Default, Clone, Copy)]
pub struct GraphBreadcrumbBar;

#[derive(Component, Default, Clone, Copy)]
pub struct GraphMinimapSurface;

#[derive(Component, Default, Clone, Copy)]
struct GraphMinimapViewportFrame;

#[derive(Component, Clone, Default)]
struct MinimapNodeRect {
    node_id: String,
    fallback_pos: Vec2,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
enum MinimapMaskStrip {
    Top,
    Bottom,
    Left,
    Right,
}

impl Default for MinimapMaskStrip {
    fn default() -> Self {
        Self::Top
    }
}

#[derive(Component, Default, Clone, Copy)]
struct BreadcrumbHomeButton;

#[derive(Component, Clone, Default)]
struct BreadcrumbFolderButton(String);

#[derive(Component, Default, Clone, Copy)]
struct ShowCallWiresIcon;

#[derive(Component, Default, Clone, Copy)]
struct ScriptCfgToggleIcon;

#[derive(Component, Default, Clone, Copy)]
struct ExpandIfsToggleIcon;

#[derive(Component, Clone, Default)]
struct GraphPortalBadge {
    target_node_id: String,
    target_script: String,
}

#[derive(Component, Clone, Default)]
struct GraphNodeCard {
    node_id: String,
    primary_script: Option<String>,
    member_scripts: Vec<String>,
    folder_name: Option<String>,
    block_line_range: Option<(usize, usize)>,
    is_folder: bool,
    is_selected: bool,
    is_playing: bool,
}

#[derive(Component, Clone, Copy, Default)]
struct GraphNodeAnim {
    current: Vec2,
    target: Vec2,
}

#[derive(Component, Clone, Default)]
struct FolderScriptItem {
    script_path: String,
}

#[derive(Component, Clone, Default)]
struct GraphOutputPortAnchor {
    node_id: String,
    port_index: usize,
}

#[derive(Component, Clone, Default)]
struct GraphInputPortAnchor {
    node_id: String,
    script_path: Option<String>,
}

#[derive(Component, Clone)]
struct GraphWireView {
    source_node_id: String,
    source_port_index: usize,
    target_node_id: String,
    target_script: String,
    conditional: bool,
    is_call: bool,
    fade_exit: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ContextMenuTarget {
    #[default]
    Canvas,
    ScriptNode {
        path: String,
    },
    FolderNode {
        folder: String,
    },
}

#[derive(Resource, Default)]
struct GraphContextMenuState {
    open: bool,
    screen_pos: Vec2,
    world_pos: Vec2,
    target: ContextMenuTarget,
    revision: u64,
    last_built_revision: u64,
}

impl GraphContextMenuState {
    fn open_at(&mut self, screen_pos: Vec2, world_pos: Vec2, target: ContextMenuTarget) {
        self.open = true;
        self.screen_pos = screen_pos;
        self.world_pos = world_pos;
        self.target = target;
        self.revision = self.revision.wrapping_add(1);
    }

    fn close(&mut self) {
        if self.open {
            self.open = false;
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

#[derive(Component, Default, Clone, Copy)]
struct GraphContextMenuOverlay;

#[derive(Component, Default, Clone)]
enum GraphContextAction {
    #[default]
    AutoArrange,
    NewScriptHere,
    NewFolderHere,
    FitGraph,
    StepUpScope,
    OpenScript(String),
    InspectScriptCfg(String),
    RunScript(String),
    DeleteScript(String),
    OpenFolder(String),
    NewScriptInFolder(String),
    DeleteFolder(String),
}

#[derive(Resource, Default)]
struct GraphSyncState {
    last_graph_revision: u64,
    last_selected_node: Option<String>,
    last_selected_cmd: Option<usize>,
    last_active_tab: Option<String>,
    last_runtime_script: Option<String>,
    last_runtime_line: Option<usize>,
    last_rendered_positions: std::collections::BTreeMap<String, Vec2>,
    pending_camera_sync: u8,
    last_card_count: usize,
    last_offset: Vec2,
    last_zoom: f32,
    last_vp_logical: Vec2,
    last_scale_factor: f32,
    last_mm_hovered: bool,
    last_mm_dragging: bool,
}

pub struct StoryGraphPlugin;

impl Plugin for StoryGraphPlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins((
            UiMaterialPlugin::<ConnectionMaterial>::default(),
            UiMaterialPlugin::<GraphGridMaterial>::default(),
        ))
        .init_resource::<GraphCanvasView>()
        .init_resource::<GraphSyncState>()
        .init_resource::<GraphContextMenuState>()
        .add_systems(
            Update,
            (
                ensure_grid_material,
                rebuild_graph_ui_on_change,
                rebuild_context_menu_on_change,
                sync_graph_selection_and_playing_styles,
                handle_graph_shortcuts,
                handle_graph_pan_zoom_and_node_drag,
                animate_graph_camera_and_nodes,
                apply_canvas_transform_and_grid,
                animate_playing_node_pulse,
            )
                .chain(),
        )
        .add_systems(
            PostUpdate,
            update_wire_endpoints.after(UiSystems::Layout),
        );
    }
}

pub fn node_graph_panel_scene() -> impl Scene {
    bsn! {
        Node {
            width: percent(100),
            height: percent(100),
            min_height: px(0),
            display: Display::Flex,
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Stretch,
            border: UiRect::all(px(1)),
            border_radius: BorderRadius::all(px(6)),
        }
        BackgroundColor({colors::PANEL_BG})
        BorderColor::all(colors::PANEL_BORDER)
        Children [
            // Panel header
            Node {
                width: percent(100),
                height: px(30),
                flex_shrink: 0.0,
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::horizontal(px(10)),
                column_gap: px(8),
                border: UiRect::bottom(px(1)),
            }
            BackgroundColor({colors::PANEL_HEADER_BG})
            BorderColor::all(colors::PANEL_BORDER)
            Children [
                Node {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(7),
                }
                Children [
                    @{icons::icon(Icon::Workflow, 14.0, colors::GRAPH_NODE_SELECTED_BORDER)}
                    --
                    Text("Graph")
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::REGULAR),
                        font_size: size::MEDIUM_FONT,
                    }
                    TextColor({colors::TEXT_PRIMARY})
                ]
                --
                Node {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(6),
                }
                Children [
                    @FeathersToolButton {
                        @caption: bsn! {
                            @{icons::button_icon_colored(Icon::Layers, 13.5, colors::TEXT_MUTED)}
                            ScriptCfgToggleIcon
                        },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Toggle Script Basic Block Graph (Level 3)")
                    on(on_toggle_script_cfg)
                    --
                    @FeathersToolButton {
                        @caption: bsn! {
                            @{icons::button_icon_colored(Icon::GitFork, 13.5, colors::TEXT_MUTED)}
                            ExpandIfsToggleIcon
                        },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Expand / Fold Micro If Blocks")
                    on(on_toggle_expand_ifs)
                    --
                    @FeathersToolButton {
                        @caption: bsn! {
                            @{icons::button_icon_colored(Icon::Cable, 13.5, colors::TEXT_MUTED)}
                            ShowCallWiresIcon
                        },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Show / Hide Call Wires")
                    on(on_toggle_call_wires)
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::FilePlus, 13.5)} },
                        @variant: ButtonVariant::Normal,
                    }
                    Tooltip("New Script Node")
                    on(on_new_script_node)
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::FolderPlus, 13.5)} },
                        @variant: ButtonVariant::Normal,
                    }
                    Tooltip("New Folder Node")
                    on(on_new_folder_node)
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::LayoutGrid, 13.5)} },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Auto-Arrange Graph Layout")
                    on(on_auto_layout_clicked)
                ]
            ]
            --
            // Interactive clipped canvas viewport
            Node {
                width: percent(100),
                flex_grow: 1.0,
                flex_basis: px(0),
                min_height: px(0),
                position_type: PositionType::Relative,
                overflow: Overflow::clip(),
            }
            GraphViewport
            BackgroundColor({colors::GRAPH_BG})
            Pickable::default()
            on(on_viewport_press)
            Children [
                // GPU procedural pan/zoom grid surface
                Node {
                    position_type: PositionType::Absolute,
                    left: px(0),
                    top: px(0),
                    width: percent(100),
                    height: percent(100),
                }
                GraphGridSurface
                Pickable::IGNORE
                --
                // Full-viewport wire layer (sits behind or over cards, non-pickable)
                Node {
                    position_type: PositionType::Absolute,
                    left: px(0),
                    top: px(0),
                    width: percent(100),
                    height: percent(100),
                }
                GraphWireLayer
                Pickable::IGNORE
                --
                // Transformed graph world holding script & folder cards
                Node {
                    position_type: PositionType::Absolute,
                    left: px(0),
                    top: px(0),
                }
                UiTransform::IDENTITY
                GraphWorldLayer
                --
                // Floating top-center Breadcrumbs bar (shown when drilled into a folder: Home > RouteA)
                Node {
                    position_type: PositionType::Absolute,
                    top: px(10),
                    left: px(10),
                    display: Display::None,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(6),
                    padding: UiRect::axes(px(10), px(4)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(6)),
                }
                BackgroundColor({colors::PANEL_HEADER_BG.with_alpha(0.94)})
                BorderColor::all(colors::PANEL_BORDER)
                GraphBreadcrumbBar
                --
                // Floating bottom-right interactive Minimap (matching Naninovel / ReactFlow)
                Node {
                    position_type: PositionType::Absolute,
                    right: px(10),
                    bottom: px(10),
                    width: px(MINIMAP_W),
                    height: px(MINIMAP_H),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(6)),
                    overflow: Overflow::clip(),
                }
                BackgroundColor({colors::PANEL_BG.with_alpha(0.92)})
                BorderColor::all(colors::PANEL_BORDER)
                GraphMinimapSurface
                Pickable::default()
                EntityCursor::System(SystemCursorIcon::Pointer)
                on(on_minimap_surface_press)
                --
                // Floating bottom-left zoom / center / fit / layout cluster (matching Naninovel)
                Node {
                    position_type: PositionType::Absolute,
                    left: px(10),
                    bottom: px(10),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Column,
                    row_gap: px(4),
                    padding: UiRect::all(px(4)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(6)),
                }
                BackgroundColor({colors::PANEL_HEADER_BG.with_alpha(0.92)})
                BorderColor::all(colors::PANEL_BORDER)
                Children [
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::ZoomIn, 13.5)} },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Zoom In")
                    on(on_zoom_in)
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::RotateCcw, 13.0)} },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Reset View (1:1)")
                    on(on_zoom_reset)
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::ZoomOut, 13.5)} },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Zoom Out")
                    on(on_zoom_out)
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::Maximize, 13.0)} },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Fit Graph to View")
                    on(on_fit_graph)
                ]
                --
                // Right-click secondary context menu overlay (canvas / script / folder actions)
                Node {
                    position_type: PositionType::Absolute,
                    left: px(0),
                    top: px(0),
                    min_width: px(190),
                    display: Display::None,
                    flex_direction: FlexDirection::Column,
                    padding: UiRect::all(px(5)),
                    row_gap: px(2),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(7)),
                }
                ZIndex(80)
                GraphContextMenuOverlay
                BackgroundColor({Color::srgba(0.105, 0.112, 0.128, 0.98)})
                BorderColor::all(Color::srgb(0.24, 0.26, 0.31))
                Pickable::default()
                on(on_context_menu_backdrop_press)
            ]
        ]
    }
}

fn ensure_grid_material(
    q_grid: Query<Entity, (With<GraphGridSurface>, Without<MaterialNode<GraphGridMaterial>>)>,
    mut materials: ResMut<Assets<GraphGridMaterial>>,
    mut commands: Commands,
) {
    for entity in &q_grid {
        let handle = materials.add(GraphGridMaterial::default());
        commands.entity(entity).insert(MaterialNode(handle));
    }
}

fn on_new_script_node(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.create_new_script(None);
}

fn on_new_folder_node(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.create_new_folder_script();
}

fn on_auto_layout_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.auto_layout_graph();
}

fn on_toggle_call_wires(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.show_call_wires = !project.show_call_wires;
    project.session_dirty = true;
    let state = if project.show_call_wires { "shown" } else { "hidden" };
    project.log_info(format!("Graph call wires {state}"));
    project.bump_graph();
}

fn on_toggle_script_cfg(
    _: On<Activate>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
) {
    match project.graph_scope {
        GraphScope::Script(_) => {
            if project.step_up_graph_scope() {
                view.target_offset = Vec2::new(24.0, 48.0);
                view.target_zoom = 0.92;
            }
        }
        GraphScope::Root | GraphScope::Folder(_) => {
            if let Some(active) = project.active_tab.clone()
                && !hiraku_ui::is_ui_source_path(&active)
            {
                project.enter_script_scope(active);
                view.target_offset = Vec2::new(32.0, 58.0);
                view.target_zoom = 0.96;
            } else {
                project.log_warn("Open a story .hks script to inspect its Basic Block CFG");
            }
        }
    }
}

fn on_toggle_expand_ifs(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.expand_all_if_blocks = !project.expand_all_if_blocks;
    project.session_dirty = true;
    let state = if project.expand_all_if_blocks {
        "expanded (all ifs)"
    } else {
        "compact (micro ifs folded)"
    };
    project.log_info(format!("Script CFG mode: {state}"));
    project.bump_graph();
}

fn on_zoom_in(
    _: On<Activate>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut view: ResMut<GraphCanvasView>,
) {
    let old_zoom = view.target_zoom;
    let new_zoom = (old_zoom * 1.20).clamp(MIN_ZOOM, MAX_ZOOM);
    zoom_around_anchor(&mut view, &q_vp, None, old_zoom, new_zoom);
}

fn on_zoom_out(
    _: On<Activate>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut view: ResMut<GraphCanvasView>,
) {
    let old_zoom = view.target_zoom;
    let new_zoom = (old_zoom / 1.20).clamp(MIN_ZOOM, MAX_ZOOM);
    zoom_around_anchor(&mut view, &q_vp, None, old_zoom, new_zoom);
}

fn zoom_around_anchor(
    view: &mut GraphCanvasView,
    q_vp: &Query<&ComputedNode, With<GraphViewport>>,
    anchor_override: Option<Vec2>,
    old_zoom: f32,
    new_zoom: f32,
) {
    if (new_zoom - old_zoom).abs() <= f32::EPSILON {
        return;
    }
    let vp_logical = q_vp
        .single()
        .map(|c| c.size() * c.inverse_scale_factor())
        .unwrap_or(Vec2::new(720.0, 340.0));
    let anchor = anchor_override.unwrap_or(vp_logical * 0.5);
    let world_anchor = (anchor - view.target_offset) / old_zoom.max(MIN_ZOOM);
    view.target_zoom = new_zoom;
    view.target_offset = anchor - world_anchor * new_zoom;
}

fn on_zoom_reset(_: On<Activate>, mut view: ResMut<GraphCanvasView>) {
    view.target_zoom = 1.0;
    view.target_offset = Vec2::new(24.0, 20.0);
}

fn on_fit_graph(
    _: On<Activate>,
    project: Res<EditorProject>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut view: ResMut<GraphCanvasView>,
) {
    let graph = active_display_graph(&project);
    if graph.nodes.is_empty() {
        return;
    }
    let mut min_pt = Vec2::splat(f32::MAX);
    let mut max_pt = Vec2::splat(f32::MIN);
    for node in &graph.nodes {
        min_pt = min_pt.min(node.position);
        max_pt = max_pt.max(node.position + Vec2::new(240.0, 160.0));
    }
    let bounds = (max_pt - min_pt).max(Vec2::splat(100.0));
    let vp_size = q_vp
        .single()
        .map(|c| c.size() * c.inverse_scale_factor())
        .unwrap_or(Vec2::new(720.0, 340.0));
    let scale_x = (vp_size.x - 48.0) / bounds.x;
    let scale_y = (vp_size.y - 48.0) / bounds.y;
    view.target_zoom = scale_x.min(scale_y).clamp(MIN_ZOOM, 1.25);
    let center_world = (min_pt + max_pt) * 0.5;
    view.target_offset = vp_size * 0.5 - center_world * view.target_zoom;
}

fn on_viewport_press(
    press: On<PointerPress>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    q_vp: Query<(&ComputedNode, &UiGlobalTransform), With<GraphViewport>>,
    mut view: ResMut<GraphCanvasView>,
    mut menu: ResMut<GraphContextMenuState>,
) {
    match press.button {
        PointerButton::Primary | PointerButton::Middle => {
            menu.close();
            view.panning = true;
        }
        PointerButton::Secondary => {
            view.panning = false;
            view.dragging_node = None;
            if let Some((local_pos, world_pos)) = cursor_graph_positions(&windows, &q_vp, &view) {
                menu.open_at(local_pos, world_pos, ContextMenuTarget::Canvas);
            }
        }
    }
}

fn on_context_menu_backdrop_press(mut press: On<PointerPress>) {
    // Prevent clicks inside the context menu container from starting canvas pan.
    press.propagate(false);
}

fn cursor_graph_positions(
    windows: &Query<&Window, With<bevy::window::PrimaryWindow>>,
    q_vp: &Query<(&ComputedNode, &UiGlobalTransform), With<GraphViewport>>,
    view: &GraphCanvasView,
) -> Option<(Vec2, Vec2)> {
    let window = windows.single().ok()?;
    let cursor_logical = window.cursor_position()?;
    let (vp_computed, vp_tf) = q_vp.single().ok()?;
    let inv = vp_computed.inverse_scale_factor();
    let vp_top_left = (vp_tf.to_scale_angle_translation().2 - vp_computed.size() * 0.5) * inv;
    let local_pos = cursor_logical - vp_top_left;
    let world_pos = (local_pos - view.offset) / view.zoom.max(MIN_ZOOM);
    Some((local_pos, world_pos))
}

fn on_node_card_press(
    mut press: On<PointerPress>,
    cards: Query<(&GraphNodeCard, &GraphNodeAnim)>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    q_vp: Query<(&ComputedNode, &UiGlobalTransform), With<GraphViewport>>,
    time: Res<Time>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
    mut menu: ResMut<GraphContextMenuState>,
) {
    if press.button == PointerButton::Secondary {
        if let Ok((card, _)) = cards.get(press.event_target()) {
            project.select_graph_node(Some(card.node_id.clone()));
            if let Some((local_pos, world_pos)) = cursor_graph_positions(&windows, &q_vp, &view) {
                if let Some(folder) = &card.folder_name {
                    menu.open_at(
                        local_pos,
                        world_pos,
                        ContextMenuTarget::FolderNode {
                            folder: folder.clone(),
                        },
                    );
                } else if card.block_line_range.is_none()
                    && let Some(path) = &card.primary_script
                {
                    menu.open_at(
                        local_pos,
                        world_pos,
                        ContextMenuTarget::ScriptNode { path: path.clone() },
                    );
                } else {
                    menu.open_at(local_pos, world_pos, ContextMenuTarget::Canvas);
                }
            }
            press.propagate(false);
        }
        return;
    }
    if press.button != PointerButton::Primary {
        return;
    }
    menu.close();
    if let Ok((card, anim)) = cards.get(press.event_target()) {
        let now = time.elapsed_secs_f64();
        let is_double_click = view
            .last_click
            .as_ref()
            .is_some_and(|(prev_id, prev_t)| prev_id == &card.node_id && (now - *prev_t) < 0.36);

        if is_double_click {
            view.last_click = None;
            view.dragging_node = None;
            view.panning = false;

            if let Some(folder) = &card.folder_name {
                // Level 1 -> Level 2: drill into `Home > Folder`.
                project.enter_folder_scope(folder.clone());
                view.target_offset = Vec2::new(32.0, 58.0);
                view.target_zoom = 0.96;
            } else if let Some((start_line, _end_line)) = card.block_line_range {
                // Level 3: double-click a Basic Block to focus camera & jump Command List to its start.
                let vp_size = q_vp
                    .single()
                    .map(|(c, _)| c.size() * c.inverse_scale_factor())
                    .unwrap_or(Vec2::new(720.0, 340.0));
                view.target_zoom = 1.05;
                let center_world = anim.current + Vec2::new(118.0, 64.0);
                view.target_offset = vp_size * 0.5 - center_world * view.target_zoom;
                if let Some(script_path) = &card.primary_script {
                    project.jump_to_script_line(script_path, start_line);
                }
            } else if let Some(script_path) = &card.primary_script {
                // Level 1/2 -> Level 3: drill into Script Semantic Basic Block CFG (`Home > ... > Script`).
                project.enter_script_scope(script_path.clone());
                view.target_offset = Vec2::new(32.0, 58.0);
                view.target_zoom = 0.96;
            }
            press.propagate(false);
            return;
        }

        view.last_click = Some((card.node_id.clone(), now));
        view.dragging_node = Some(card.node_id.clone());
        view.panning = false;
        project.select_graph_node(Some(card.node_id.clone()));
        if let Some((start_line, _end_line)) = card.block_line_range {
            if let Some(script_path) = &card.primary_script {
                project.jump_to_script_line(script_path, start_line);
            }
        } else if let Some(script_path) = &card.primary_script {
            project.open_script(script_path);
        }
        press.propagate(false);
    }
}

fn on_node_card_over(
    over: On<PointerOver>,
    mut cards: Query<(&GraphNodeCard, &mut BackgroundColor, &mut BorderColor)>,
) {
    if let Ok((card, mut bg, mut border)) = cards.get_mut(over.event_target()) {
        if !card.is_playing && !card.is_selected {
            *border = BorderColor::all(Color::srgb(0.42, 0.45, 0.50));
        }
        bg.0 = if card.is_folder {
            Color::srgb(0.165, 0.175, 0.192)
        } else {
            Color::srgb(0.18, 0.19, 0.208)
        };
    }
}

fn on_node_card_out(
    out: On<PointerOut>,
    mut cards: Query<(&GraphNodeCard, &mut BackgroundColor, &mut BorderColor)>,
) {
    if let Ok((card, mut bg, mut border)) = cards.get_mut(out.event_target()) {
        let base_border = if card.is_playing {
            colors::GRAPH_NODE_ACTIVE_BORDER
        } else if card.is_selected {
            colors::GRAPH_NODE_SELECTED_BORDER
        } else {
            colors::GRAPH_NODE_BORDER
        };
        *border = BorderColor::all(base_border);
        bg.0 = if card.is_folder {
            colors::GRAPH_FOLDER_BG
        } else {
            colors::GRAPH_NODE_BG
        };
    }
}

fn on_folder_script_press(
    mut press: On<PointerPress>,
    items: Query<&FolderScriptItem>,
    mut project: ResMut<EditorProject>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(item) = items.get(press.event_target()) {
        project.open_script(&item.script_path);
        press.propagate(false);
    }
}

fn on_portal_badge_press(
    mut press: On<PointerPress>,
    badges: Query<&GraphPortalBadge>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    let Ok(badge) = badges.get(press.event_target()) else {
        return;
    };
    press.propagate(false);
    let target_script = badge.target_script.clone();
    // Inside Level-3 Script CFG, clicking a cross-script `goto`/`call` portal opens that target script's CFG!
    if matches!(project.graph_scope, GraphScope::Script(_))
        && project.documents.contains_key(&target_script)
        && !hiraku_ui::is_ui_source_path(&target_script)
    {
        project.enter_script_scope(target_script);
        view.target_offset = Vec2::new(32.0, 58.0);
        view.target_zoom = 0.96;
        return;
    }

    let resolved_node_id = if project.graph.node(&badge.target_node_id).is_some() {
        Some(badge.target_node_id.clone())
    } else {
        project
            .graph
            .node_for_script(&target_script)
            .map(ToString::to_string)
    };

    // If the target node lives at top level, ensure we exit folder/script scope when needed.
    if let Some(target_node_id) = resolved_node_id {
        if project.graph_scope != GraphScope::Root
            && active_display_graph(&project)
                .node(&target_node_id)
                .is_none()
        {
            project.graph_scope = GraphScope::Root;
            project.bump_graph();
        }
        if let Some(node) = project.graph.node(&target_node_id) {
            let vp_size = q_vp
                .single()
                .map(|c| c.size() * c.inverse_scale_factor())
                .unwrap_or(Vec2::new(720.0, 340.0));
            view.target_zoom = 1.0;
            let center_world = node.position + Vec2::new(118.0, 64.0);
            view.target_offset = vp_size * 0.5 - center_world * view.target_zoom;
        }
        project.select_graph_node(Some(target_node_id));
    }
    if project.documents.contains_key(&target_script) {
        project.open_script(&target_script);
    }
}

fn on_breadcrumb_home_press(
    mut press: On<PointerPress>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    project.graph_scope = GraphScope::Root;
    project.log_info("Graph scope: Home");
    view.target_offset = Vec2::new(24.0, 20.0);
    view.target_zoom = 0.92;
    project.bump_graph();
    press.propagate(false);
}

fn on_breadcrumb_folder_press(
    mut press: On<PointerPress>,
    q_btn: Query<&BreadcrumbFolderButton>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(folder_btn) = q_btn.get(press.event_target()) {
        project.enter_folder_scope(folder_btn.0.clone());
        view.target_offset = Vec2::new(32.0, 58.0);
        view.target_zoom = 0.96;
        press.propagate(false);
    }
}

fn on_minimap_frame_press(
    mut press: On<PointerPress>,
    mut view: ResMut<GraphCanvasView>,
) {
    press.propagate(false);
    if press.button != PointerButton::Primary {
        return;
    }
    view.dragging_minimap = true;
    view.drag_minimap_scale = view.minimap_scale.max(0.0005);
    view.panning = false;
    view.dragging_node = None;
    view.target_offset = view.offset;
}

fn on_minimap_frame_over(_: On<PointerOver>, mut view: ResMut<GraphCanvasView>) {
    view.minimap_frame_hovered = true;
}

fn on_minimap_frame_out(_: On<PointerOut>, mut view: ResMut<GraphCanvasView>) {
    view.minimap_frame_hovered = false;
}

fn on_minimap_surface_press(
    mut press: On<PointerPress>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    q_minimap: Query<(&ComputedNode, &UiGlobalTransform), With<GraphMinimapSurface>>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut view: ResMut<GraphCanvasView>,
) {
    press.propagate(false);
    if press.button != PointerButton::Primary {
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let Some(cursor_logical) = window.cursor_position() else {
        return;
    };
    let Ok((mm_computed, mm_tf)) = q_minimap.single() else {
        return;
    };
    let vp_size = q_vp
        .single()
        .map(|c| c.size() * c.inverse_scale_factor())
        .unwrap_or(Vec2::new(720.0, 340.0));

    let (_s, _a, mm_center_phys) = mm_tf.to_scale_angle_translation();
    let mm_top_left_logical =
        (mm_center_phys - mm_computed.size() * 0.5) * mm_computed.inverse_scale_factor();
    let local_pos = cursor_logical - mm_top_left_logical;

    let scale = view.minimap_scale.max(0.0005);
    let world_target = view.minimap_origin + local_pos / scale;
    let zoom = view.zoom.max(MIN_ZOOM);
    let new_offset = vp_size * 0.5 - world_target * zoom;
    view.offset = new_offset;
    view.target_offset = new_offset;
    view.dragging_minimap = true;
    view.drag_minimap_scale = scale;
    view.panning = false;
    view.dragging_node = None;
}

fn handle_graph_shortcuts(
    view_mode: Option<Res<crate::ui::start_screen::AppViewMode>>,
    keys: Res<ButtonInput<KeyCode>>,
    focus: Res<InputFocus>,
    editable: Query<(), With<EditableText>>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
    mut menu: ResMut<GraphContextMenuState>,
) {
    if view_mode.as_deref() == Some(&crate::ui::start_screen::AppViewMode::Hub) {
        return;
    }
    if keys.just_pressed(KeyCode::Escape) && menu.open {
        menu.close();
        return;
    }
    if focus.get().is_some_and(|e| editable.contains(e)) {
        return;
    }
    if keys.just_pressed(KeyCode::Escape) && project.step_up_graph_scope() {
        view.target_offset = Vec2::new(24.0, 48.0);
        view.target_zoom = 0.92;
    }
}

fn handle_graph_pan_zoom_and_node_drag(
    view_mode: Option<Res<crate::ui::start_screen::AppViewMode>>,
    hover_map: Res<HoverMap>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mut motion: MessageReader<MouseMotion>,
    mut wheel: MessageReader<MouseWheel>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    parents: Query<&ChildOf>,
    q_vp: Query<(Entity, &ComputedNode, &UiGlobalTransform), With<GraphViewport>>,
    mut view: ResMut<GraphCanvasView>,
    mut project: ResMut<EditorProject>,
    mut sync: ResMut<GraphSyncState>,
    mut menu: ResMut<GraphContextMenuState>,
    mut q_cards: Query<(&GraphNodeCard, &mut Node, &mut GraphNodeAnim)>,
) {
    if view_mode.as_deref() == Some(&crate::ui::start_screen::AppViewMode::Hub) {
        motion.clear();
        wheel.clear();
        return;
    }
    let mut mouse_delta = Vec2::ZERO;
    for ev in motion.read() {
        mouse_delta += ev.delta;
    }

    if !mouse_buttons.pressed(MouseButton::Left) && !mouse_buttons.pressed(MouseButton::Middle) {
        view.panning = false;
        view.dragging_node = None;
        view.dragging_minimap = false;
    } else if !mouse_buttons.pressed(MouseButton::Left) {
        view.dragging_node = None;
        view.dragging_minimap = false;
    }

    // Minimap viewport frame dragging (steady world-space pan using scale locked at press).
    if view.dragging_minimap {
        if mouse_delta != Vec2::ZERO {
            menu.close();
            let zoom = view.zoom.max(MIN_ZOOM);
            let scale = view.drag_minimap_scale.max(0.0005);
            let world_delta = mouse_delta / scale;
            view.offset -= world_delta * zoom;
            view.target_offset = view.offset;
        }
    } else if let Some(node_id) = view.dragging_node.clone() {
        if mouse_delta != Vec2::ZERO {
            menu.close();
            let world_delta = mouse_delta / view.zoom.max(MIN_ZOOM);
            let mut updated_pos = None;
            for (card, mut style, mut anim) in &mut q_cards {
                if card.node_id == node_id {
                    let new_pos = anim.current + world_delta;
                    anim.current = new_pos;
                    anim.target = new_pos;
                    style.left = px(new_pos.x);
                    style.top = px(new_pos.y);
                    updated_pos = Some(new_pos);
                }
            }
            if let Some(new_pos) = updated_pos {
                project.set_node_position(node_id.clone(), new_pos);
                sync.last_rendered_positions.insert(node_id.clone(), new_pos);
                sync.pending_camera_sync = sync.pending_camera_sync.max(1);
            }
        }
    } else if view.panning && mouse_delta != Vec2::ZERO {
        menu.close();
        view.offset += mouse_delta;
        view.target_offset = view.offset;
    }

    // Wheel zoom when cursor hovers inside GraphViewport (smoothly damped toward target).
    let Ok((vp_entity, vp_computed, vp_tf)) = q_vp.single() else {
        return;
    };
    let mut scroll_y = 0.0f32;
    for ev in wheel.read() {
        scroll_y += match ev.unit {
            MouseScrollUnit::Line => ev.y,
            MouseScrollUnit::Pixel => ev.y / 40.0,
        };
    }
    if scroll_y.abs() < f32::EPSILON {
        return;
    }

    let hovered = hover_map.values().any(|map| {
        map.keys().any(|&ent| {
            ent == vp_entity || parents.iter_ancestors(ent).any(|a| a == vp_entity)
        })
    });
    if !hovered {
        return;
    }

    menu.close();
    let old_zoom = view.target_zoom;
    let new_zoom = (old_zoom * (1.0 + scroll_y * 0.12)).clamp(MIN_ZOOM, MAX_ZOOM);
    if (new_zoom - old_zoom).abs() > f32::EPSILON {
        let inv = vp_computed.inverse_scale_factor();
        let vp_logical = vp_computed.size() * inv;
        let anchor = windows
            .single()
            .ok()
            .and_then(|w| w.cursor_position())
            .map(|cursor| {
                let vp_top_left =
                    (vp_tf.to_scale_angle_translation().2 - vp_computed.size() * 0.5) * inv;
                (cursor - vp_top_left).clamp(Vec2::ZERO, vp_logical)
            })
            .unwrap_or(vp_logical * 0.5);
        let world_anchor = (anchor - view.target_offset) / old_zoom.max(MIN_ZOOM);
        view.target_zoom = new_zoom;
        view.target_offset = anchor - world_anchor * new_zoom;
    }
}

/// Steps coupled camera `(offset, zoom)` damping by `factor`, guaranteeing both components
/// stay linearly coupled and snap together only when screen-space error is sub-pixel everywhere
/// (eliminating the end-of-zoom jump when far away from the origin / entry block).
fn step_coupled_camera_damping(view: &mut GraphCanvasView, factor: f32) -> bool {
    let offset_err = view.offset.distance(view.target_offset);
    let zoom_err = (view.zoom - view.target_zoom).abs();
    let world_dist = (view.offset.length() / view.zoom.max(MIN_ZOOM))
        .max(view.target_offset.length() / view.target_zoom.max(MIN_ZOOM))
        .max(400.0);
    let zoom_pixel_err = zoom_err * world_dist;

    if offset_err > 0.12 || zoom_pixel_err > 0.12 {
        view.offset = view.offset.lerp(view.target_offset, factor);
        view.zoom += (view.target_zoom - view.zoom) * factor;
        true
    } else if view.offset != view.target_offset || view.zoom != view.target_zoom {
        view.offset = view.target_offset;
        view.zoom = view.target_zoom;
        true
    } else {
        false
    }
}

/// Smoothly damps graph camera pan/zoom and auto-layout node card positions at 60/120fps.
fn animate_graph_camera_and_nodes(
    time: Res<Time>,
    mut view: ResMut<GraphCanvasView>,
    mut sync: ResMut<GraphSyncState>,
    mut q_cards: Query<(&GraphNodeCard, &mut Node, &mut GraphNodeAnim)>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let dt = time.delta_secs().clamp(0.0, 0.05);
    let factor = 1.0 - (-16.0 * dt).exp();
    let mut animating = step_coupled_camera_damping(&mut view, factor);

    for (card, mut style, mut anim) in &mut q_cards {
        if anim.current.distance(anim.target) > 0.25 {
            anim.current = anim.current.lerp(anim.target, factor);
            style.left = px(anim.current.x);
            style.top = px(anim.current.y);
            sync.last_rendered_positions
                .insert(card.node_id.clone(), anim.current);
            sync.pending_camera_sync = sync.pending_camera_sync.max(1);
            animating = true;
        } else if anim.current != anim.target {
            anim.current = anim.target;
            style.left = px(anim.current.x);
            style.top = px(anim.current.y);
            sync.last_rendered_positions
                .insert(card.node_id.clone(), anim.current);
            sync.pending_camera_sync = sync.pending_camera_sync.max(1);
        }
    }

    if animating {
        redraw.write(RequestRedraw);
    }
}

#[derive(Clone, Copy, Debug)]
struct MinimapProjection {
    world_origin: Vec2,
    scale: f32,
}

/// Computes the ReactFlow-style dynamic union bounding box projection combining
/// all visible graph nodes AND the active camera viewport rectangle.
///
/// - Zooming out expands `vp_world`, causing the union to expand and nodes to shrink proportionally.
/// - Zooming in clamps the union to the node cluster so nodes stay crisp while the viewport cutout shrinks.
/// - Panning far away expands the union to keep both the node cluster and off-canvas viewport visible.
fn compute_minimap_projection(
    nodes_min: Vec2,
    nodes_max: Vec2,
    vp_world_min: Vec2,
    vp_world_max: Vec2,
) -> MinimapProjection {
    let union_min = nodes_min.min(vp_world_min);
    let union_max = nodes_max.max(vp_world_max);
    let union_size = (union_max - union_min).max(Vec2::splat(120.0));
    let inner_w = (MINIMAP_W - MINIMAP_PAD * 2.0).max(20.0);
    let inner_h = (MINIMAP_H - MINIMAP_PAD * 2.0).max(20.0);
    let scale = (inner_w / union_size.x)
        .min(inner_h / union_size.y)
        .clamp(0.0005, 0.35);
    let union_center = (union_min + union_max) * 0.5;
    let minimap_center = Vec2::new(MINIMAP_W * 0.5, MINIMAP_H * 0.5);
    let world_origin = union_center - minimap_center / scale;
    MinimapProjection {
        world_origin,
        scale,
    }
}

fn apply_canvas_transform_and_grid(
    mut view: ResMut<GraphCanvasView>,
    mut sync: ResMut<GraphSyncState>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut q_world: Query<&mut UiTransform, With<GraphWorldLayer>>,
    q_grid: Query<&MaterialNode<GraphGridMaterial>, With<GraphGridSurface>>,
    mut grid_mats: ResMut<Assets<GraphGridMaterial>>,
    mut q_cards_vis: Query<(&GraphNodeCard, &GraphNodeAnim, &ComputedNode, &mut Visibility)>,
    mut q_minimap_nodes: Query<
        (&MinimapNodeRect, &mut Node),
        (Without<GraphMinimapViewportFrame>, Without<MinimapMaskStrip>),
    >,
    mut q_minimap_masks: Query<
        (&MinimapMaskStrip, &mut Node),
        (Without<GraphMinimapViewportFrame>, Without<MinimapNodeRect>),
    >,
    mut q_minimap_vp: Query<
        (
            &mut Node,
            &mut BackgroundColor,
            &mut BorderColor,
            &mut EntityCursor,
        ),
        (
            With<GraphMinimapViewportFrame>,
            Without<MinimapNodeRect>,
            Without<MinimapMaskStrip>,
        ),
    >,
) {
    let (scale_factor, vp_logical) = q_vp
        .single()
        .map(|c| {
            let inv = c.inverse_scale_factor();
            let sf = if inv > 0.0 { 1.0 / inv } else { 1.0 };
            (sf, c.size() * inv)
        })
        .unwrap_or((1.0, Vec2::new(720.0, 340.0)));

    let card_count = q_cards_vis.iter().len();
    let changed = sync.pending_camera_sync > 0
        || sync.last_card_count != card_count
        || (sync.last_offset - view.offset).length_squared() > 1e-4
        || (sync.last_zoom - view.zoom).abs() > 1e-5
        || (sync.last_vp_logical - vp_logical).length_squared() > 0.25
        || (sync.last_scale_factor - scale_factor).abs() > 1e-4
        || sync.last_mm_hovered != view.minimap_frame_hovered
        || sync.last_mm_dragging != view.dragging_minimap;

    if !changed {
        return;
    }

    sync.pending_camera_sync = sync.pending_camera_sync.saturating_sub(1);
    sync.last_card_count = card_count;
    sync.last_offset = view.offset;
    sync.last_zoom = view.zoom;
    sync.last_vp_logical = vp_logical;
    sync.last_scale_factor = scale_factor;
    sync.last_mm_hovered = view.minimap_frame_hovered;
    sync.last_mm_dragging = view.dragging_minimap;

    if let Ok(mut tf) = q_world.single_mut() {
        let desired_trans = Val2::px(view.offset.x, view.offset.y);
        let desired_scale = Vec2::splat(view.zoom);
        if tf.translation != desired_trans {
            tf.translation = desired_trans;
        }
        if tf.scale != desired_scale {
            tf.scale = desired_scale;
        }
    }

    if let Ok(mat_node) = q_grid.single()
        && let Some(mut mat) = grid_mats.get_mut(&mat_node.0)
    {
        let desired_off = view.offset * scale_factor;
        let desired_spacing = 24.0 * scale_factor;
        if mat.offset.distance_squared(desired_off) > 1e-4
            || (mat.zoom - view.zoom).abs() > 1e-5
            || (mat.spacing - desired_spacing).abs() > 1e-4
        {
            mat.offset = desired_off;
            mat.zoom = view.zoom;
            mat.spacing = desired_spacing;
        }
    }

    // Dynamic union bounding box Minimap update + viewport frustum culling of offscreen cards.
    // Hiding offscreen cards via `Visibility::Hidden` keeps their layout & `UiGlobalTransform`
    // valid for wire endpoint tracking while eliminating ~90% of `prepare_uinodes` / `clip_polygon`
    // CPU & GPU work on large 80+ node graphs.
    let zoom = view.zoom.max(MIN_ZOOM);
    let vp_world_min = -view.offset / zoom;
    let vp_world_sz = vp_logical / zoom;
    let vp_world_max = vp_world_min + vp_world_sz;
    let can_cull = vp_logical.x > 16.0 && vp_logical.y > 16.0;
    let cull_margin = 160.0f32;

    let mut live_positions: std::collections::HashMap<String, Vec2> =
        std::collections::HashMap::new();
    let mut nodes_min = Vec2::splat(f32::MAX);
    let mut nodes_max = Vec2::splat(f32::MIN);
    for (card, anim, computed, mut vis) in &mut q_cards_vis {
        live_positions.insert(card.node_id.clone(), anim.current);
        nodes_min = nodes_min.min(anim.current);
        nodes_max = nodes_max.max(anim.current + Vec2::new(MINIMAP_NODE_W, MINIMAP_NODE_H));

        if can_cull {
            let card_logical = computed.size() * computed.inverse_scale_factor();
            let card_w = if card_logical.x > 10.0 { card_logical.x } else { 244.0 };
            let card_h = if card_logical.y > 10.0 { card_logical.y } else { 240.0 };
            let screen_min = anim.current * view.zoom + view.offset;
            let screen_max = screen_min + Vec2::new(card_w, card_h) * view.zoom;
            let is_dragging = view.dragging_node.as_deref() == Some(card.node_id.as_str());
            let visible = is_dragging
                || (screen_max.x >= -cull_margin
                    && screen_max.y >= -cull_margin
                    && screen_min.x <= vp_logical.x + cull_margin
                    && screen_min.y <= vp_logical.y + cull_margin);
            let desired_vis = if visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            if *vis != desired_vis {
                *vis = desired_vis;
            }
        }
    }
    if nodes_min.x > nodes_max.x {
        nodes_min = vp_world_min;
        nodes_max = vp_world_max;
    }

    let proj = compute_minimap_projection(nodes_min, nodes_max, vp_world_min, vp_world_max);
    view.minimap_origin = proj.world_origin;
    view.minimap_scale = proj.scale;

    // 1. Live-reposition & rescale every node silhouette in the Minimap (mutating only if changed).
    for (mm_rect, mut style) in &mut q_minimap_nodes {
        let world_pos = live_positions
            .get(mm_rect.node_id.as_str())
            .copied()
            .unwrap_or(mm_rect.fallback_pos);
        let mm_pos = (world_pos - proj.world_origin) * proj.scale;
        let w = (MINIMAP_NODE_W * proj.scale).max(3.0);
        let h = (MINIMAP_NODE_H * proj.scale).max(2.0);
        let dl = px(mm_pos.x);
        let dt = px(mm_pos.y);
        let dw = px(w);
        let dh = px(h);
        if style.left != dl || style.top != dt || style.width != dw || style.height != dh {
            style.left = dl;
            style.top = dt;
            style.width = dw;
            style.height = dh;
        }
    }

    // 2. Compute exact viewport cutout rectangle inside the Minimap.
    let raw_tl = (vp_world_min - proj.world_origin) * proj.scale;
    let raw_sz = vp_world_sz * proj.scale;
    let rw = raw_sz.x.clamp(12.0, MINIMAP_W);
    let rh = raw_sz.y.clamp(8.0, MINIMAP_H);
    let rx = raw_tl.x.clamp(0.0, (MINIMAP_W - rw).max(0.0));
    let ry = raw_tl.y.clamp(0.0, (MINIMAP_H - rh).max(0.0));

    // 3. Position the 4 inverted dark mask strips around the clear viewport cutout.
    for (&strip, mut style) in &mut q_minimap_masks {
        let (dl, dt, dw, dh) = match strip {
            MinimapMaskStrip::Top => (px(0.0), px(0.0), px(MINIMAP_W), px(ry.max(0.0))),
            MinimapMaskStrip::Bottom => {
                let top = (ry + rh).min(MINIMAP_H);
                (px(0.0), px(top), px(MINIMAP_W), px((MINIMAP_H - top).max(0.0)))
            }
            MinimapMaskStrip::Left => (px(0.0), px(ry), px(rx.max(0.0)), px(rh)),
            MinimapMaskStrip::Right => {
                let left = (rx + rw).min(MINIMAP_W);
                (px(left), px(ry), px((MINIMAP_W - left).max(0.0)), px(rh))
            }
        };
        if style.left != dl || style.top != dt || style.width != dw || style.height != dh {
            style.left = dl;
            style.top = dt;
            style.width = dw;
            style.height = dh;
        }
    }

    // 4. Update the draggable viewport cutout frame sitting cleanly over the clear region.
    if let Ok((mut frame, mut bg, mut border, mut cursor)) = q_minimap_vp.single_mut() {
        let dl = px(rx);
        let dt = px(ry);
        let dw = px(rw);
        let dh = px(rh);
        if frame.left != dl || frame.top != dt || frame.width != dw || frame.height != dh {
            frame.left = dl;
            frame.top = dt;
            frame.width = dw;
            frame.height = dh;
        }

        let (desired_bg, desired_border, desired_cursor) = if view.dragging_minimap {
            (
                Color::srgba(0.95, 0.97, 1.0, 0.10),
                BorderColor::all(Color::srgba(1.0, 1.0, 1.0, 0.85)),
                EntityCursor::System(SystemCursorIcon::Grabbing),
            )
        } else if view.minimap_frame_hovered {
            (
                Color::srgba(0.95, 0.97, 1.0, 0.05),
                BorderColor::all(Color::srgba(0.88, 0.94, 1.0, 0.65)),
                EntityCursor::System(SystemCursorIcon::Grab),
            )
        } else {
            (
                Color::NONE,
                BorderColor::all(Color::srgba(0.78, 0.84, 0.94, 0.35)),
                EntityCursor::System(SystemCursorIcon::Grab),
            )
        };
        if bg.0 != desired_bg {
            bg.0 = desired_bg;
        }
        if *border != desired_border {
            *border = desired_border;
        }
        if *cursor != desired_cursor {
            *cursor = desired_cursor;
        }
    }
}

/// Subtle breathing border pulse on the currently executing Story Graph node
/// and smooth wire dash animation ticking while the window is focused.
fn animate_playing_node_pulse(
    view_mode: Option<Res<crate::ui::start_screen::AppViewMode>>,
    time: Res<Time>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    mut q_cards: Query<(&GraphNodeCard, &Visibility, &mut BorderColor)>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut last_tick: Local<f32>,
) {
    if view_mode.as_deref() == Some(&crate::ui::start_screen::AppViewMode::Hub) {
        return;
    }
    let focused = windows.single().is_ok_and(|w| w.focused);
    if !focused {
        return;
    }
    let now = time.elapsed_secs();
    // Pace idle breathing pulse to ~20 Hz instead of pinning the GPU on huge graphs.
    if (now - *last_tick) < (1.0 / 20.0) {
        return;
    }
    let pulse = 0.72 + 0.28 * (now * 3.0).sin();
    let mut has_visible_playing = false;
    for (card, vis, mut border) in &mut q_cards {
        if card.is_playing && *vis != Visibility::Hidden {
            has_visible_playing = true;
            let c = colors::GRAPH_NODE_ACTIVE_BORDER.to_srgba();
            *border = BorderColor::all(Color::srgba(
                (c.red * (0.85 + 0.20 * pulse)).min(1.0),
                (c.green * (0.85 + 0.20 * pulse)).min(1.0),
                (c.blue * (0.85 + 0.20 * pulse)).min(1.0),
                0.78 + 0.22 * pulse,
            ));
        }
    }
    if has_visible_playing {
        *last_tick = now;
        redraw.write(RequestRedraw);
    }
}

fn active_display_graph(project: &EditorProject) -> StoryGraph {
    let mut graph = match &project.graph_scope {
        GraphScope::Root => project.graph.clone(),
        GraphScope::Folder(folder) => {
            let docs: std::collections::BTreeMap<String, String> = project
                .documents
                .iter()
                .filter(|(k, _)| nested_story_folder(k).as_deref() == Some(folder.as_str()))
                .map(|(k, v)| (k.clone(), v.source.clone()))
                .collect();
            build_folder_subgraph(
                &docs,
                folder,
                &project.startup_script,
                &project.script_may_return,
            )
        }
        GraphScope::Script(path) => {
            let src = project
                .documents
                .get(path)
                .map(|d| d.source.as_str())
                .unwrap_or("");
            build_script_cfg_graph(
                path,
                src,
                project.expand_all_if_blocks,
                &project.script_may_return,
            )
        }
    };
    if project.graph_scope != GraphScope::Root
        && let Some(saved) = project.positions_for_scope(&project.graph_scope)
    {
        for node in &mut graph.nodes {
            if let Some(&pos) = saved.get(&node.id) {
                node.position = pos;
            }
        }
    }
    graph
}

fn rebuild_graph_ui_on_change(
    project: Res<EditorProject>,
    runtime_status: Option<Res<RuntimeControlStatus>>,
    mut sync: ResMut<GraphSyncState>,
    mut view: ResMut<GraphCanvasView>,
    q_world: Query<Entity, With<GraphWorldLayer>>,
    q_wires: Query<Entity, With<GraphWireLayer>>,
    mut q_breadcrumbs: Query<(Entity, &mut Node), With<GraphBreadcrumbBar>>,
    q_minimap: Query<Entity, With<GraphMinimapSurface>>,
    mut q_call_toggle_icon: Query<
        &mut TextColor,
        (
            With<ShowCallWiresIcon>,
            Without<ScriptCfgToggleIcon>,
            Without<ExpandIfsToggleIcon>,
        ),
    >,
    mut q_cfg_toggle_icon: Query<
        &mut TextColor,
        (
            With<ScriptCfgToggleIcon>,
            Without<ShowCallWiresIcon>,
            Without<ExpandIfsToggleIcon>,
        ),
    >,
    mut q_ifs_toggle_icon: Query<
        &mut TextColor,
        (
            With<ExpandIfsToggleIcon>,
            Without<ShowCallWiresIcon>,
            Without<ScriptCfgToggleIcon>,
        ),
    >,
    mut wire_materials: ResMut<Assets<ConnectionMaterial>>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut commands: Commands,
) {
    if sync.last_graph_revision == project.graph_revision {
        return;
    }
    let Ok(world_entity) = q_world.single() else {
        return;
    };
    let Ok(wire_layer_entity) = q_wires.single() else {
        return;
    };
    let runtime_script = runtime_status
        .as_deref()
        .and_then(|s| s.current_script.clone());
    let runtime_line = runtime_status.as_deref().and_then(|s| s.current_line);
    let in_script_scope = matches!(project.graph_scope, GraphScope::Script(_));

    sync.last_graph_revision = project.graph_revision;
    sync.last_selected_node = project.selected_graph_node.clone();
    sync.last_selected_cmd = project.selected_command;
    sync.last_active_tab = project.active_tab.clone();
    sync.last_runtime_script = runtime_script.clone();
    sync.last_runtime_line = runtime_line;
    // Run camera/cull sync for 3 frames so it executes both after Commands flush AND after layout.
    sync.pending_camera_sync = 3;
    redraw.write(RequestRedraw);

    if let Ok(mut icon_color) = q_call_toggle_icon.single_mut() {
        icon_color.0 = if project.show_call_wires {
            colors::CALL_CYAN
        } else {
            colors::TEXT_MUTED
        };
    }
    if let Ok(mut icon_color) = q_cfg_toggle_icon.single_mut() {
        icon_color.0 = if in_script_scope {
            colors::GRAPH_NODE_SELECTED_BORDER
        } else {
            colors::TEXT_MUTED
        };
    }
    if let Ok(mut icon_color) = q_ifs_toggle_icon.single_mut() {
        icon_color.0 = if project.expand_all_if_blocks {
            colors::PAUSE_AMBER
        } else {
            colors::TEXT_MUTED
        };
    }

    let display_graph = active_display_graph(&project);

    // 0. Update floating 3-level Breadcrumbs bar (`Home > Folder > Script`).
    if let Ok((bc_entity, mut bc_node)) = q_breadcrumbs.single_mut() {
        commands.entity(bc_entity).despawn_children();
        match &project.graph_scope {
            GraphScope::Root => {
                bc_node.display = Display::None;
            }
            GraphScope::Folder(folder) => {
                bc_node.display = Display::Flex;
                let home_btn = spawn_breadcrumb_home(&mut commands);
                let sep = spawn_breadcrumb_sep(&mut commands);
                let folder_lbl = commands
                    .spawn_scene(bsn! {
                        Node {
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            column_gap: px(4),
                        }
                        Children [
                            @{icons::icon(Icon::FolderOpen, 11.5, colors::GRAPH_NODE_SELECTED_BORDER)}
                            --
                            Text({folder.clone()})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::BOLD),
                                font_size: FontSize::Px(11.0),
                            }
                            TextColor({colors::GRAPH_NODE_SELECTED_BORDER})
                        ]
                    })
                    .id();
                commands
                    .entity(bc_entity)
                    .add_children(&[home_btn, sep, folder_lbl]);
            }
            GraphScope::Script(path) => {
                bc_node.display = Display::Flex;
                let home_btn = spawn_breadcrumb_home(&mut commands);
                commands.entity(bc_entity).add_child(home_btn);

                if let Some(folder) = nested_story_folder(path) {
                    let sep1 = spawn_breadcrumb_sep(&mut commands);
                    let folder_btn = commands
                        .spawn_scene(bsn! {
                            Node {
                                display: Display::Flex,
                                flex_direction: FlexDirection::Row,
                                align_items: AlignItems::Center,
                                column_gap: px(4),
                                padding: UiRect::axes(px(5), px(2)),
                                border_radius: BorderRadius::all(px(3)),
                            }
                            BackgroundColor({colors::GRAPH_PORT_BG})
                            BreadcrumbFolderButton({folder.clone()})
                            Tooltip("Up to Folder Graph (Esc)")
                            EntityCursor::System(SystemCursorIcon::Pointer)
                            on(on_breadcrumb_folder_press)
                            Children [
                                @{icons::icon(Icon::Folder, 11.0, colors::PAUSE_AMBER)}
                                --
                                Text({folder})
                                TextFont {
                                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                                    font_size: FontSize::Px(11.0),
                                }
                                TextColor({colors::TEXT_PRIMARY})
                            ]
                        })
                        .id();
                    commands.entity(bc_entity).add_children(&[sep1, folder_btn]);
                }

                let sep2 = spawn_breadcrumb_sep(&mut commands);
                let script_name = display_script_name(path);
                let script_lbl = commands
                    .spawn_scene(bsn! {
                        Node {
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            column_gap: px(4),
                        }
                        Children [
                            @{icons::icon(Icon::Layers, 11.5, colors::GRAPH_NODE_SELECTED_BORDER)}
                            --
                            Text({script_name})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::BOLD),
                                font_size: FontSize::Px(11.0),
                            }
                            TextColor({colors::GRAPH_NODE_SELECTED_BORDER})
                        ]
                    })
                    .id();
                commands.entity(bc_entity).add_children(&[sep2, script_lbl]);
            }
        }
    }

    commands.entity(world_entity).despawn_children();
    commands.entity(wire_layer_entity).despawn_children();

    let active_cmd_line = if let GraphScope::Script(ref scope_path) = project.graph_scope
        && project.active_tab.as_deref() == Some(scope_path.as_str())
    {
        project.selected_command_item().map(|c| c.line)
    } else {
        None
    };
    let selected_block_from_cmd = active_cmd_line.and_then(|l| display_graph.block_for_line(l));
    let playing_block_from_rt = if let GraphScope::Script(ref scope_path) = project.graph_scope
        && runtime_script.as_deref() == Some(scope_path.as_str())
    {
        runtime_line.and_then(|l| display_graph.block_for_line(l))
    } else {
        None
    };

    // 1. Spawn Script, Folder, or Level-3 Basic Block node cards inside GraphWorldLayer.
    for node in &display_graph.nodes {
        let is_selected = if in_script_scope {
            selected_block_from_cmd == Some(node.id.as_str())
                || project.selected_graph_node.as_deref() == Some(node.id.as_str())
        } else {
            project.selected_graph_node.as_deref() == Some(node.id.as_str())
        };
        let is_playing = match &node.kind {
            GraphNodeKind::Script { path } => runtime_script.as_deref() == Some(path.as_str()),
            GraphNodeKind::Folder { scripts, .. } => runtime_script
                .as_deref()
                .is_some_and(|rs| scripts.iter().any(|s| s == rs)),
            GraphNodeKind::Block { .. } => playing_block_from_rt == Some(node.id.as_str()),
        };
        let start_pos = sync
            .last_rendered_positions
            .get(&node.id)
            .copied()
            .unwrap_or(node.position);
        sync.last_rendered_positions
            .insert(node.id.clone(), start_pos);
        let card = spawn_graph_node_card(
            &mut commands,
            node,
            start_pos,
            project.active_tab.as_deref(),
            is_selected,
            is_playing,
            project.show_call_wires || in_script_scope,
        );
        commands.entity(world_entity).add_child(card);
    }

    // 2. Spawn GPU cubic Bezier wire nodes inside GraphWireLayer.
    for edge in &display_graph.edges {
        if !in_script_scope && edge.is_call && !edge.is_sequence_chain && !project.show_call_wires {
            continue;
        }
        let highlighted = project.selected_graph_node.as_deref().is_some_and(|sel| {
            sel == edge.source_node_id || sel == edge.target_node_id
        });
        let (color, width, dash_count, dash_ratio) =
            wire_style_params(edge.is_call, edge.conditional, highlighted, 220.0, 1.0);
        let mat_handle = wire_materials.add(ConnectionMaterial {
            color,
            width,
            dash_count,
            dash_ratio,
            ..default()
        });
        let wire = commands
            .spawn((
                Node {
                    position_type: PositionType::Absolute,
                    left: px(0),
                    top: px(0),
                    width: px(2),
                    height: px(2),
                    ..default()
                },
                Visibility::Hidden,
                MaterialNode(mat_handle),
                Pickable::IGNORE,
                GraphWireView {
                    source_node_id: edge.source_node_id.clone(),
                    source_port_index: edge.source_port_index,
                    target_node_id: edge.target_node_id.clone(),
                    target_script: edge.target_script.clone(),
                    conditional: edge.conditional,
                    is_call: edge.is_call,
                    fade_exit: false,
                },
            ))
            .id();
        commands.entity(wire_layer_entity).add_child(wire);
    }

    // 2b. In Level-3 Script CFG, spawn fading outward exit rays for blocks that jump/call external scripts.
    if in_script_scope {
        for node in &display_graph.nodes {
            for port in &node.outgoing_ports {
                if !port.is_entry_target {
                    continue;
                }
                let highlighted = project.selected_graph_node.as_deref() == Some(node.id.as_str());
                let (color, width, dash_count, dash_ratio) =
                    wire_style_params(port.is_call, port.conditional, highlighted, 140.0, 1.0);
                let mat_handle = wire_materials.add(ConnectionMaterial {
                    color,
                    width,
                    dash_count,
                    dash_ratio,
                    fade_end: 1.0,
                    ..default()
                });
                let wire = commands
                    .spawn((
                        Node {
                            position_type: PositionType::Absolute,
                            left: px(0),
                            top: px(0),
                            width: px(2),
                            height: px(2),
                            ..default()
                        },
                        Visibility::Hidden,
                        MaterialNode(mat_handle),
                        Pickable::IGNORE,
                        GraphWireView {
                            source_node_id: node.id.clone(),
                            source_port_index: port.port_index,
                            target_node_id: port.target_node_id.clone(),
                            target_script: port.target_script.clone(),
                            conditional: port.conditional,
                            is_call: port.is_call,
                            fade_exit: true,
                        },
                    ))
                    .id();
                commands.entity(wire_layer_entity).add_child(wire);
            }
        }
    }

    // 3. Rebuild bottom-right interactive Minimap silhouettes + inverted dark mask + viewport frame.
    if let Ok(minimap_entity) = q_minimap.single() {
        view.minimap_frame_hovered = false;
        commands.entity(minimap_entity).despawn_children();
        if !display_graph.nodes.is_empty() {
            for node in &display_graph.nodes {
                let is_selected = if in_script_scope {
                    selected_block_from_cmd == Some(node.id.as_str())
                        || project.selected_graph_node.as_deref() == Some(node.id.as_str())
                } else {
                    project.selected_graph_node.as_deref() == Some(node.id.as_str())
                };
                let is_playing = match &node.kind {
                    GraphNodeKind::Script { path } => runtime_script.as_deref() == Some(path.as_str()),
                    GraphNodeKind::Folder { scripts, .. } => runtime_script
                        .as_deref()
                        .is_some_and(|rs| scripts.iter().any(|s| s == rs)),
                    GraphNodeKind::Block { .. } => playing_block_from_rt == Some(node.id.as_str()),
                };
                let fill = if is_playing {
                    colors::GRAPH_NODE_ACTIVE_BORDER.with_alpha(0.88)
                } else if is_selected {
                    colors::GRAPH_NODE_SELECTED_BORDER.with_alpha(0.88)
                } else {
                    Color::srgba(0.62, 0.66, 0.74, 0.78)
                };
                let rect = commands
                    .spawn_scene(bsn! {
                        Node {
                            position_type: PositionType::Absolute,
                            left: px(0),
                            top: px(0),
                            width: px(16),
                            height: px(10),
                            border_radius: BorderRadius::all(px(2)),
                        }
                        BackgroundColor({fill})
                        MinimapNodeRect {
                            node_id: {node.id.clone()},
                            fallback_pos: {node.position},
                        }
                        Pickable::IGNORE
                    })
                    .id();
                commands.entity(minimap_entity).add_child(rect);
            }

            // Inverted dark mask strips dimming everything outside the active viewport cutout.
            let mask_color = Color::srgba(0.035, 0.04, 0.05, 0.64);
            for strip in [
                MinimapMaskStrip::Top,
                MinimapMaskStrip::Bottom,
                MinimapMaskStrip::Left,
                MinimapMaskStrip::Right,
            ] {
                let mask_ent = commands
                    .spawn_scene(bsn! {
                        Node {
                            position_type: PositionType::Absolute,
                            left: px(0),
                            top: px(0),
                            width: px(0),
                            height: px(0),
                        }
                        BackgroundColor({mask_color})
                        strip
                        Pickable::IGNORE
                    })
                    .id();
                commands.entity(minimap_entity).add_child(mask_ent);
            }

            // Draggable viewport cutout frame sitting cleanly over the bright clear region.
            let vp_frame = commands
                .spawn_scene(bsn! {
                    Node {
                        position_type: PositionType::Absolute,
                        left: px(8),
                        top: px(8),
                        width: px(60),
                        height: px(36),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(2)),
                    }
                    BackgroundColor({Color::NONE})
                    BorderColor::all(Color::srgba(0.78, 0.84, 0.94, 0.35))
                    GraphMinimapViewportFrame
                    Pickable::default()
                    EntityCursor::System(SystemCursorIcon::Grab)
                    on(on_minimap_frame_press)
                    on(on_minimap_frame_over)
                    on(on_minimap_frame_out)
                })
                .id();
            commands.entity(minimap_entity).add_child(vp_frame);
        }
    }
}

fn spawn_breadcrumb_home(commands: &mut Commands) -> Entity {
    commands
        .spawn_scene(bsn! {
            Node {
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                padding: UiRect::axes(px(5), px(3)),
                border_radius: BorderRadius::all(px(3)),
            }
            BackgroundColor({colors::GRAPH_PORT_BG})
            BreadcrumbHomeButton
            Tooltip("Back to Graph Root (Esc)")
            EntityCursor::System(SystemCursorIcon::Pointer)
            on(on_breadcrumb_home_press)
            Children [
                @{icons::icon(Icon::House, 12.5, colors::TEXT_PRIMARY)}
            ]
        })
        .id()
}

fn spawn_breadcrumb_sep(commands: &mut Commands) -> Entity {
    commands
        .spawn_scene(bsn! {
            @{icons::icon(Icon::ChevronRight, 11.5, colors::TEXT_MUTED)}
        })
        .id()
}

/// Fast in-place highlight sync when only selection, active tab, or currently playing script/line changes.
/// Avoids despawning & respawning graph cards and wires on every click, AND provides live
/// Command List <-> Basic Block and Runtime Line -> Basic Block sync in Level-3 Script CFG!
fn sync_graph_selection_and_playing_styles(
    project: Res<EditorProject>,
    runtime_status: Option<Res<RuntimeControlStatus>>,
    mut sync: ResMut<GraphSyncState>,
    mut q_cards: Query<(&mut GraphNodeCard, &mut Node, &mut BorderColor)>,
    mut q_folder_items: Query<
        (&FolderScriptItem, &mut BackgroundColor, &mut BorderColor),
        Without<GraphNodeCard>,
    >,
    mut q_minimap_nodes: Query<
        (&MinimapNodeRect, &mut BackgroundColor),
        (Without<GraphNodeCard>, Without<FolderScriptItem>),
    >,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let runtime_script = runtime_status
        .as_deref()
        .and_then(|s| s.current_script.as_deref());
    let in_script_scope = matches!(project.graph_scope, GraphScope::Script(_));
    let effective_rt_line = if let GraphScope::Script(ref scope_path) = project.graph_scope
        && runtime_script == Some(scope_path.as_str())
    {
        runtime_status.as_deref().and_then(|s| s.current_line)
    } else {
        None
    };

    if sync.last_selected_node == project.selected_graph_node
        && sync.last_selected_cmd == project.selected_command
        && sync.last_active_tab == project.active_tab
        && sync.last_runtime_script.as_deref() == runtime_script
        && sync.last_runtime_line == effective_rt_line
    {
        return;
    }
    sync.last_selected_node = project.selected_graph_node.clone();
    sync.last_selected_cmd = project.selected_command;
    sync.last_active_tab = project.active_tab.clone();
    sync.last_runtime_script = runtime_script.map(ToString::to_string);
    sync.last_runtime_line = effective_rt_line;

    // In Level-3 Script CFG, resolve the narrowest Basic Block covering the selected command line
    // and the currently executing runtime line (O(blocks), zero re-parsing!).
    let selected_cmd_line = if let GraphScope::Script(ref scope_path) = project.graph_scope
        && project.active_tab.as_deref() == Some(scope_path.as_str())
    {
        project.selected_command_item().map(|c| c.line)
    } else {
        None
    };

    let mut narrowest_sel_block: Option<(usize, String)> = None;
    let mut narrowest_rt_block: Option<(usize, String)> = None;
    if in_script_scope {
        for (card, _, _) in &q_cards {
            if let Some((start_line, end_line)) = card.block_line_range {
                let span_len = end_line.saturating_sub(start_line);
                if let Some(sel_line) = selected_cmd_line
                    && sel_line >= start_line
                    && sel_line <= end_line
                    && narrowest_sel_block
                        .as_ref()
                        .is_none_or(|(best, _)| span_len < *best)
                {
                    narrowest_sel_block = Some((span_len, card.node_id.clone()));
                }
                if let Some(rt_line) = effective_rt_line
                    && rt_line >= start_line
                    && rt_line <= end_line
                    && narrowest_rt_block
                        .as_ref()
                        .is_none_or(|(best, _)| span_len < *best)
                {
                    narrowest_rt_block = Some((span_len, card.node_id.clone()));
                }
            }
        }
    }
    let active_sel_block_id = narrowest_sel_block.map(|(_, id)| id);
    let active_rt_block_id = narrowest_rt_block.map(|(_, id)| id);

    let mut playing_node_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut selected_node_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (mut card, mut style, mut border) in &mut q_cards {
        let is_selected = if in_script_scope {
            active_sel_block_id.as_deref() == Some(card.node_id.as_str())
                || (active_sel_block_id.is_none()
                    && project.selected_graph_node.as_deref() == Some(card.node_id.as_str()))
        } else {
            project.selected_graph_node.as_deref() == Some(card.node_id.as_str())
        };
        let is_playing = if in_script_scope {
            active_rt_block_id.as_deref() == Some(card.node_id.as_str())
        } else {
            runtime_script.is_some_and(|rs| card.member_scripts.iter().any(|s| s == rs))
        };
        if is_playing {
            playing_node_ids.insert(card.node_id.clone());
        }
        if is_selected {
            selected_node_ids.insert(card.node_id.clone());
        }
        if card.is_selected != is_selected || card.is_playing != is_playing {
            card.is_selected = is_selected;
            card.is_playing = is_playing;
            let desired_border_px = UiRect::all(px(if is_playing || is_selected { 2 } else { 1 }));
            if style.border != desired_border_px {
                style.border = desired_border_px;
            }
            let desired_border_col = BorderColor::all(if is_playing {
                colors::GRAPH_NODE_ACTIVE_BORDER
            } else if is_selected {
                colors::GRAPH_NODE_SELECTED_BORDER
            } else {
                colors::GRAPH_NODE_BORDER
            });
            if *border != desired_border_col {
                *border = desired_border_col;
            }
        }
    }

    for (item, mut bg, mut border) in &mut q_folder_items {
        let is_active = project.active_tab.as_deref() == Some(item.script_path.as_str());
        let desired_bg = if is_active {
            colors::ROW_SELECTED_BG
        } else {
            colors::GRAPH_PORT_BG
        };
        let desired_border = BorderColor::all(if is_active {
            colors::ROW_SELECTED_BORDER
        } else {
            colors::PANEL_BORDER
        });
        if bg.0 != desired_bg {
            bg.0 = desired_bg;
        }
        if *border != desired_border {
            *border = desired_border;
        }
    }

    for (mm_rect, mut bg) in &mut q_minimap_nodes {
        let is_playing = playing_node_ids.contains(&mm_rect.node_id);
        let is_selected = selected_node_ids.contains(&mm_rect.node_id);
        let desired_fill = if is_playing {
            colors::GRAPH_NODE_ACTIVE_BORDER.with_alpha(0.88)
        } else if is_selected {
            colors::GRAPH_NODE_SELECTED_BORDER.with_alpha(0.88)
        } else {
            Color::srgba(0.62, 0.66, 0.74, 0.78)
        };
        if bg.0 != desired_fill {
            bg.0 = desired_fill;
        }
    }

    redraw.write(RequestRedraw);
}

/// Computes wire color, physical-pixel stroke width, dash count, and dash fill ratio.
///
/// - Direct `story.goto` -> solid silver-grey curve (`dash_count = 0.0`)
/// - Conditional `story.goto` (`choice`/`option`/`if`/`else`/`when`) -> dashed green curve
/// - `story.call` (subroutine call, direct or conditional) -> dashed cyan curve
/// - Connected to selected node -> highlighted in crisp blue (mirrors Naninovel)
fn wire_style_params(
    is_call: bool,
    conditional: bool,
    highlighted: bool,
    approx_len_px: f32,
    scale_factor: f32,
) -> (Vec4, f32, f32, f32) {
    let base_width = if highlighted { 2.7 } else { 2.1 } * scale_factor;
    if is_call {
        let dash_period = (11.0 * scale_factor).max(6.0);
        let dashes = (approx_len_px / dash_period).clamp(4.0, 80.0);
        let col = if highlighted {
            colors::GRAPH_NODE_SELECTED_BORDER
        } else {
            colors::WIRE_CALL
        };
        (color_to_linear_vec4(col), base_width, dashes, 0.48)
    } else if conditional {
        let dash_period = (14.0 * scale_factor).max(8.0);
        let dashes = (approx_len_px / dash_period).clamp(4.0, 64.0);
        let col = if highlighted {
            colors::GRAPH_NODE_SELECTED_BORDER
        } else {
            colors::WIRE_CONDITIONAL
        };
        (color_to_linear_vec4(col), base_width, dashes, 0.58)
    } else {
        let col = if highlighted {
            colors::GRAPH_NODE_SELECTED_BORDER
        } else {
            colors::WIRE_DIRECT
        };
        (color_to_linear_vec4(col), base_width, 0.0, 1.0)
    }
}

fn spawn_graph_node_card(
    commands: &mut Commands,
    node: &GraphNodeData,
    start_pos: Vec2,
    active_script: Option<&str>,
    is_selected: bool,
    is_playing: bool,
    show_call_wires: bool,
) -> Entity {
    let border_color = if is_playing {
        colors::GRAPH_NODE_ACTIVE_BORDER
    } else if is_selected {
        colors::GRAPH_NODE_SELECTED_BORDER
    } else {
        colors::GRAPH_NODE_BORDER
    };

    let primary_script = match &node.kind {
        GraphNodeKind::Script { path } => Some(path.clone()),
        GraphNodeKind::Folder { scripts, .. } => scripts.first().cloned(),
        GraphNodeKind::Block { script_path, .. } => Some(script_path.clone()),
    };
    let member_scripts = match &node.kind {
        GraphNodeKind::Script { path } => vec![path.clone()],
        GraphNodeKind::Folder { scripts, .. } => scripts.clone(),
        GraphNodeKind::Block { script_path, .. } => vec![script_path.clone()],
    };
    let folder_name = match &node.kind {
        GraphNodeKind::Folder { folder, .. } => Some(folder.clone()),
        GraphNodeKind::Script { .. } | GraphNodeKind::Block { .. } => None,
    };
    let block_line_range = match &node.kind {
        GraphNodeKind::Block {
            start_line,
            end_line,
            ..
        } => Some((*start_line, *end_line)),
        _ => None,
    };
    let is_folder = folder_name.is_some();
    let card_bg = if is_folder {
        colors::GRAPH_FOLDER_BG
    } else {
        colors::GRAPH_NODE_BG
    };
    let title = node.title.clone();
    let (header_icon, header_icon_color) = match &node.kind {
        GraphNodeKind::Folder { .. } => (
            Icon::Folder,
            if is_playing {
                colors::GRAPH_NODE_ACTIVE_BORDER
            } else {
                colors::PAUSE_AMBER
            },
        ),
        GraphNodeKind::Script { .. } => (
            if is_playing { Icon::Play } else { Icon::FileText },
            if is_playing {
                colors::GRAPH_NODE_ACTIVE_BORDER
            } else if is_selected {
                colors::GRAPH_NODE_SELECTED_BORDER
            } else {
                colors::TEXT_MUTED
            },
        ),
        GraphNodeKind::Block { block_kind, .. } => {
            let (ic, col) = match block_kind {
                BasicBlockKind::Sequence => (Icon::List, colors::TEXT_MUTED),
                BasicBlockKind::Branch => (Icon::GitFork, colors::PAUSE_AMBER),
                BasicBlockKind::Choice => (Icon::GitBranch, colors::PLAY_GREEN),
                BasicBlockKind::Loop => (Icon::Repeat, colors::CALL_CYAN),
                BasicBlockKind::Exit => (Icon::LogOut, colors::GRAPH_NODE_SELECTED_BORDER),
            };
            (
                if is_playing { Icon::Play } else { ic },
                if is_playing {
                    colors::GRAPH_NODE_ACTIVE_BORDER
                } else {
                    col
                },
            )
        }
    };
    let desc = match &node.kind {
        GraphNodeKind::Folder { .. } => format!("{} · double-click", node.description),
        GraphNodeKind::Script { .. } => {
            if node.description.is_empty() {
                "double-click for blocks".to_string()
            } else {
                node.description.clone()
            }
        }
        GraphNodeKind::Block { .. } => node.description.clone(),
    };
    let node_id = node.id.clone();

    let card = commands
        .spawn_scene(bsn! {
            Node {
                position_type: PositionType::Absolute,
                left: px({start_pos.x}),
                top: px({start_pos.y}),
                width: px(236),
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                row_gap: px(5),
                padding: UiRect::all(px(10)),
                border: UiRect::all(px(if is_playing || is_selected { 2 } else { 1 })),
                border_radius: BorderRadius::all(px(7)),
            }
            BackgroundColor({card_bg})
            BorderColor::all(border_color)
            GraphNodeCard {
                node_id: {node_id.clone()},
                primary_script: {primary_script},
                member_scripts: {member_scripts},
                folder_name: {folder_name},
                block_line_range: {block_line_range},
                is_folder: {is_folder},
                is_selected: {is_selected},
                is_playing: {is_playing},
            }
            GraphNodeAnim {
                current: {start_pos},
                target: {node.position},
            }
            EntityCursor::System(SystemCursorIcon::Grab)
            on(on_node_card_press)
            on(on_node_card_over)
            on(on_node_card_out)
            Children [
                // Header row with left input anchor dot + node title
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(6),
                }
                Children [
                    Node {
                        width: px(9),
                        height: px(9),
                        border: UiRect::all(px(1.5)),
                        border_radius: BorderRadius::all(px(5)),
                        flex_shrink: 0.0,
                    }
                    BackgroundColor({colors::GRAPH_BG})
                    BorderColor::all(border_color)
                    GraphInputPortAnchor {
                        node_id: {node_id.clone()},
                        script_path: None,
                    }
                    --
                    @{icons::icon(header_icon, 13.0, header_icon_color)}
                    --
                    Text({title})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::BOLD),
                        font_size: FontSize::Px(13.0),
                    }
                    TextColor({colors::TEXT_PRIMARY})
                ]
                --
                Text({desc})
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                    font_size: FontSize::Px(11.0),
                }
                TextColor({colors::TEXT_MUTED})
            ]
        })
        .id();

    // Level-3 Basic Block statement preview lines (dialogues / conditions / key cues)
    if let GraphNodeKind::Block { preview_lines, .. } = &node.kind
        && !preview_lines.is_empty()
    {
        let preview_box = commands
            .spawn_scene(bsn! {
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Column,
                    row_gap: px(2),
                    padding: UiRect::axes(px(7), px(5)),
                    border_radius: BorderRadius::all(px(4)),
                    overflow: Overflow::clip(),
                }
                BackgroundColor({colors::GRAPH_BG.with_alpha(0.75)})
                Pickable::IGNORE
            })
            .id();
        for line in preview_lines {
            let lbl = commands
                .spawn_scene(bsn! {
                    Text({line.clone()})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::MONO),
                        font_size: FontSize::Px(10.0),
                    }
                    TextColor({colors::TEXT_PRIMARY.with_alpha(0.88)})
                    TextLayout { linebreak: LineBreak::NoWrap }
                    Pickable::IGNORE
                })
                .id();
            commands.entity(preview_box).add_child(lbl);
        }
        commands.entity(card).add_child(preview_box);
    }

    // Folder scripts preview (capped to MAX_FOLDER_PREVIEW_SCRIPTS so 60-script chapters stay
    // compact & non-overlapping; double-click card to drill into the full folder subgraph).
    if let GraphNodeKind::Folder { scripts, .. } = &node.kind {
        let mut ordered: Vec<&String> = Vec::with_capacity(scripts.len());
        // Prioritize active script and `entry.hks` at the top of the preview.
        if let Some(act) = active_script
            && let Some(s) = scripts.iter().find(|p| p.as_str() == act)
        {
            ordered.push(s);
        }
        if let Some(entry) = scripts.iter().find(|p| {
            std::path::Path::new(p)
                .file_stem()
                .and_then(|st| st.to_str())
                .is_some_and(|st| st.eq_ignore_ascii_case("entry"))
        }) && !ordered.contains(&entry)
        {
            ordered.push(entry);
        }
        for s in scripts {
            if !ordered.contains(&s) {
                ordered.push(s);
            }
        }
        let preview_count = ordered.len().min(MAX_FOLDER_PREVIEW_SCRIPTS);
        for script_path in &ordered[..preview_count] {
            let is_active = active_script == Some(script_path.as_str());
            let label = display_script_name(script_path);
            let script_row = commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::SpaceBetween,
                        padding: UiRect::axes(px(8), px(4)),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(4)),
                    }
                    BackgroundColor({if is_active { colors::ROW_SELECTED_BG } else { colors::GRAPH_PORT_BG }})
                    BorderColor::all(if is_active { colors::ROW_SELECTED_BORDER } else { colors::PANEL_BORDER })
                    FolderScriptItem {
                        script_path: {(*script_path).clone()},
                    }
                    EntityCursor::System(SystemCursorIcon::Pointer)
                    on(on_folder_script_press)
                    Children [
                        Node {
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            column_gap: px(6),
                        }
                        Children [
                            Node {
                                width: px(8),
                                height: px(8),
                                border: UiRect::all(px(1.5)),
                                border_radius: BorderRadius::all(px(4)),
                            }
                            BackgroundColor({colors::GRAPH_BG})
                            BorderColor::all(colors::PLAY_GREEN)
                            GraphInputPortAnchor {
                                node_id: {node_id.clone()},
                                script_path: {Some((*script_path).clone())},
                            }
                            --
                            Text({label})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::REGULAR),
                                font_size: FontSize::Px(11.5),
                            }
                            TextColor({colors::TEXT_PRIMARY})
                        ]
                    ]
                })
                .id();
            commands.entity(card).add_child(script_row);
        }
        let remaining = scripts.len().saturating_sub(preview_count);
        if remaining > 0 {
            let more_row = commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::Center,
                        padding: UiRect::axes(px(6), px(3)),
                        border_radius: BorderRadius::all(px(4)),
                    }
                    BackgroundColor({colors::GRAPH_BG.with_alpha(0.65)})
                    Pickable::IGNORE
                    Children [
                        Text({format!("+{remaining} more scripts (double-click)")})
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::REGULAR),
                            font_size: FontSize::Px(10.0),
                        }
                        TextColor({colors::TEXT_MUTED})
                    ]
                })
                .id();
            commands.entity(card).add_child(more_row);
        }
    }

    // Outgoing transition port rows (matching Naninovel's conditional branch rows).
    // Collapsed portal/call badges are capped to MAX_COLLAPSED_BADGES so hub scripts don't balloon.
    let mut rendered_collapsed_badges = 0usize;
    let mut hidden_collapsed_badges = 0usize;
    for port in &node.outgoing_ports {
        let cond_text = port.condition_summary.clone().unwrap_or_default();
        let has_cond = !cond_text.is_empty();
        let via_text = if port.via_calls.is_empty() {
            String::new()
        } else {
            format!("via: {}", port.via_calls.join(", "))
        };
        let has_via = !via_text.is_empty();

        // Render entry/portal hubs AND collapsed `story.call` ports as clickable compact badges.
        // Sequential call-chain hops (`port.is_sequence_chain`) always keep their live output port dot.
        if port.is_entry_target || (port.is_call && !port.is_sequence_chain && !show_call_wires) {
            if rendered_collapsed_badges >= MAX_COLLAPSED_BADGES {
                hidden_collapsed_badges += 1;
                continue;
            }
            rendered_collapsed_badges += 1;
            let badge_text = if port.is_call {
                format!("call {}", port.target_label)
            } else {
                format!("goto {}", port.target_label)
            };
            let badge_glyph = if port.is_call {
                Icon::CornerUpRight
            } else {
                Icon::ExternalLink
            };
            let badge_accent = if port.is_call {
                colors::CALL_CYAN
            } else if port.conditional {
                colors::PLAY_GREEN
            } else {
                colors::TEXT_MUTED
            };
            let badge_border = if port.is_call {
                colors::CALL_CYAN.with_alpha(0.35)
            } else if port.conditional {
                colors::PLAY_GREEN.with_alpha(0.35)
            } else {
                colors::PANEL_BORDER
            };
            let badge_row = commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::SpaceBetween,
                        column_gap: px(6),
                        padding: UiRect::axes(px(7), px(4)),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(4)),
                    }
                    BackgroundColor({colors::GRAPH_PORT_BG})
                    BorderColor::all(badge_border)
                    GraphPortalBadge {
                        target_node_id: {port.target_node_id.clone()},
                        target_script: {port.target_script.clone()},
                    }
                    Tooltip("Jump to Target Script")
                    EntityCursor::System(SystemCursorIcon::Pointer)
                    on(on_portal_badge_press)
                    Children [
                        Node {
                            flex_grow: 1.0,
                            min_width: px(0),
                            display: Display::Flex,
                            flex_direction: FlexDirection::Column,
                            align_items: AlignItems::End,
                            row_gap: px(2),
                        }
                        Pickable::IGNORE
                        Children [
                            Node {
                                display: Display::Flex,
                                flex_direction: FlexDirection::Row,
                                align_items: AlignItems::Center,
                                column_gap: px(4),
                            }
                            Pickable::IGNORE
                            Children [
                                @{icons::icon(badge_glyph, 11.0, badge_accent)}
                                --
                                Text({badge_text})
                                TextFont {
                                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                                    font_size: FontSize::Px(11.0),
                                }
                                TextColor({badge_accent})
                                Pickable::IGNORE
                            ]
                            --
                            Text({cond_text})
                            Node {
                                display: {if has_cond { Display::Flex } else { Display::None }},
                            }
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::REGULAR),
                                font_size: FontSize::Px(10.0),
                            }
                            TextColor({colors::TEXT_COMMENT})
                            Pickable::IGNORE
                            --
                            Text({via_text})
                            Node {
                                display: {if has_via { Display::Flex } else { Display::None }},
                            }
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::MONO),
                                font_size: FontSize::Px(9.5),
                            }
                            TextColor({colors::CALL_CYAN.with_alpha(0.8)})
                            Pickable::IGNORE
                        ]
                    ]
                })
                .id();
            // In Level-3 Script CFG blocks, attach a live right-side output dot so a fading exit wire
            // radiates outward from this external script portal.
            if matches!(node.kind, GraphNodeKind::Block { .. }) {
                let exit_dot = commands
                    .spawn_scene(bsn! {
                        Node {
                            width: px(9),
                            height: px(9),
                            flex_shrink: 0.0,
                            border: UiRect::all(px(1.5)),
                            border_radius: BorderRadius::all(px(5)),
                        }
                        BackgroundColor({colors::GRAPH_BG})
                        BorderColor::all(badge_accent)
                        GraphOutputPortAnchor {
                            node_id: {node_id.clone()},
                            port_index: {port.port_index},
                        }
                        Pickable::IGNORE
                    })
                    .id();
                commands.entity(badge_row).add_child(exit_dot);
            }
            commands.entity(card).add_child(badge_row);
            continue;
        }

        let dot_color = if port.is_call {
            colors::CALL_CYAN
        } else if port.conditional {
            colors::PLAY_GREEN
        } else {
            colors::TEXT_MUTED
        };
        let target_text = if port.is_sequence_chain {
            format!("-> {}", port.target_label)
        } else if port.is_call {
            format!("call {}", port.target_label)
        } else {
            format!("-> {}", port.target_label)
        };

        let port_row = commands
            .spawn_scene(bsn! {
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    column_gap: px(6),
                    padding: UiRect::axes(px(7), px(4)),
                    border_radius: BorderRadius::all(px(4)),
                }
                BackgroundColor({colors::GRAPH_PORT_BG})
                Children [
                    Node {
                        flex_grow: 1.0,
                        min_width: px(0),
                        display: Display::Flex,
                        flex_direction: FlexDirection::Column,
                        align_items: AlignItems::End,
                        row_gap: px(2),
                    }
                    Children [
                        Text({target_text})
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::REGULAR),
                            font_size: FontSize::Px(11.5),
                        }
                        TextColor({colors::TEXT_PRIMARY})
                        --
                        Text({cond_text})
                        Node {
                            display: {if has_cond { Display::Flex } else { Display::None }},
                        }
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::REGULAR),
                            font_size: FontSize::Px(10.0),
                        }
                        TextColor({colors::TEXT_MUTED})
                        --
                        Text({via_text})
                        Node {
                            display: {if has_via { Display::Flex } else { Display::None }},
                        }
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::MONO),
                            font_size: FontSize::Px(9.5),
                        }
                        TextColor({colors::CALL_CYAN.with_alpha(0.8)})
                    ]
                    --
                    Node {
                        width: px(9),
                        height: px(9),
                        flex_shrink: 0.0,
                        border: UiRect::all(px(1.5)),
                        border_radius: BorderRadius::all(px(5)),
                    }
                    BackgroundColor({colors::GRAPH_BG})
                    BorderColor::all(dot_color)
                    GraphOutputPortAnchor {
                        node_id: {node_id.clone()},
                        port_index: {port.port_index},
                    }
                ]
            })
            .id();

        commands.entity(card).add_child(port_row);
    }

    if hidden_collapsed_badges > 0 {
        let overflow_badge = commands
            .spawn_scene(bsn! {
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::End,
                    padding: UiRect::axes(px(7), px(3)),
                    border_radius: BorderRadius::all(px(4)),
                }
                BackgroundColor({colors::GRAPH_BG.with_alpha(0.65)})
                Pickable::IGNORE
                Children [
                    Text({format!("+{hidden_collapsed_badges} more calls / portals")})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::MONO),
                        font_size: FontSize::Px(10.0),
                    }
                    TextColor({colors::TEXT_MUTED})
                ]
            })
            .id();
        commands.entity(card).add_child(overflow_badge);
    }

    card
}

/// Runs in `PostUpdate` right after `UiSystems::Layout` so every Bezier wire matches
/// the exact physical-pixel centers of its output and input port dots on the same frame,
/// while culling offscreen wires and shrinking each wire quad to its tight Bezier bounding box.
fn update_wire_endpoints(
    project: Res<EditorProject>,
    view: Res<GraphCanvasView>,
    runtime_status: Option<Res<RuntimeControlStatus>>,
    time: Res<Time>,
    mut materials: ResMut<Assets<ConnectionMaterial>>,
    mut q_wires: Query<
        (
            &GraphWireView,
            &MaterialNode<ConnectionMaterial>,
            &mut Node,
            &mut Visibility,
            &ComputedNode,
            &UiGlobalTransform,
        ),
        Without<GraphViewport>,
    >,
    q_outputs: Query<(&GraphOutputPortAnchor, &UiGlobalTransform)>,
    q_inputs: Query<(&GraphInputPortAnchor, &UiGlobalTransform)>,
    q_vp: Query<(&ComputedNode, &UiGlobalTransform), With<GraphViewport>>,
) {
    let Ok((vp_computed, vp_tf)) = q_vp.single() else {
        return;
    };
    let (_s, _a, vp_center) = vp_tf.to_scale_angle_translation();
    let vp_size = vp_computed.size();
    if vp_size.x <= 1.0 || vp_size.y <= 1.0 {
        return;
    }
    let vp_top_left = vp_center - vp_size * 0.5;
    let inv = vp_computed.inverse_scale_factor();
    let scale_factor = if inv > 0.0 { 1.0 / inv } else { 1.0 };
    let playing_node_id = runtime_status
        .as_deref()
        .and_then(|s| s.current_script.as_deref())
        .and_then(|script| project.graph.node_for_script(script));
    let elapsed = time.elapsed_secs();

    // Index port anchors once per frame in O(N + P) so wire tracking stays O(W) on 100+ node graphs.
    let mut outputs_map: std::collections::HashMap<(&str, usize), Vec2> =
        std::collections::HashMap::new();
    for (anchor, tf) in &q_outputs {
        outputs_map.insert(
            (anchor.node_id.as_str(), anchor.port_index),
            tf.to_scale_angle_translation().2,
        );
    }
    let mut inputs_map: std::collections::HashMap<(&str, Option<&str>), Vec2> =
        std::collections::HashMap::new();
    for (anchor, tf) in &q_inputs {
        inputs_map.insert(
            (anchor.node_id.as_str(), anchor.script_path.as_deref()),
            tf.to_scale_angle_translation().2,
        );
    }

    let pad_phys = 20.0 * scale_factor;

    for (wire, mat_node, mut style, mut vis, wire_computed, wire_tf) in &mut q_wires {
        let Some(&src_center) =
            outputs_map.get(&(wire.source_node_id.as_str(), wire.source_port_index))
        else {
            if *vis != Visibility::Hidden {
                *vis = Visibility::Hidden;
            }
            continue;
        };

        let (dst_center, dx) = if wire.fade_exit {
            // Extend an outward fading exit wire horizontally from the external portal port dot.
            let ray_len = (140.0 * view.zoom.max(MIN_ZOOM)).clamp(56.0, 260.0) * scale_factor;
            (src_center + Vec2::new(ray_len, 0.0), ray_len * 0.42)
        } else {
            // Prefer matching the specific script row anchor inside a Folder node; fall back to node header anchor.
            let dst = inputs_map
                .get(&(wire.target_node_id.as_str(), Some(wire.target_script.as_str())))
                .or_else(|| inputs_map.get(&(wire.target_node_id.as_str(), None)))
                .copied();
            let Some(dst) = dst else {
                if *vis != Visibility::Hidden {
                    *vis = Visibility::Hidden;
                }
                continue;
            };
            let dx = ((dst.x - src_center.x).abs() * 0.5)
                .clamp(56.0 * scale_factor, 220.0 * scale_factor);
            (dst, dx)
        };

        let p0_vp = src_center - vp_top_left;
        let p3_vp = dst_center - vp_top_left;
        let p1_vp = p0_vp + Vec2::new(dx, 0.0);
        let p2_vp = p3_vp - Vec2::new(dx, 0.0);

        let bb_min = p0_vp.min(p1_vp).min(p2_vp).min(p3_vp) - Vec2::splat(pad_phys);
        let bb_max = p0_vp.max(p1_vp).max(p2_vp).max(p3_vp) + Vec2::splat(pad_phys);

        // Viewport frustum culling: completely offscreen wires pay zero GPU fragment cost.
        if bb_max.x < 0.0 || bb_max.y < 0.0 || bb_min.x > vp_size.x || bb_min.y > vp_size.y {
            if *vis != Visibility::Hidden {
                *vis = Visibility::Hidden;
            }
            continue;
        }
        if *vis != Visibility::Inherited {
            *vis = Visibility::Inherited;
        }

        // Shrink the wire quad to the clamped tight bounding box inside the viewport.
        let q_min = bb_min.clamp(Vec2::ZERO, vp_size);
        let q_max = bb_max.clamp(Vec2::ZERO, vp_size);
        let desired_left = px((q_min.x * inv).floor());
        let desired_top = px((q_min.y * inv).floor());
        let desired_w = px(((q_max.x - q_min.x) * inv).ceil().max(2.0));
        let desired_h = px(((q_max.y - q_min.y) * inv).ceil().max(2.0));
        if style.left != desired_left
            || style.top != desired_top
            || style.width != desired_w
            || style.height != desired_h
        {
            style.left = desired_left;
            style.top = desired_top;
            style.width = desired_w;
            style.height = desired_h;
        }

        // Express control points relative to the wire quad's actual current-frame top-left
        // so endpoints stay pixel-locked with zero 1-frame lag even while resizing/panning.
        let quad_top_left = if wire_computed.size().x > 0.0 && wire_computed.size().y > 0.0 {
            wire_tf.to_scale_angle_translation().2 - wire_computed.size() * 0.5
        } else {
            vp_top_left + q_min
        };
        let p0 = src_center - quad_top_left;
        let p3 = dst_center - quad_top_left;
        let p1 = p0 + Vec2::new(dx, 0.0);
        let p2 = p3 - Vec2::new(dx, 0.0);

        // Approximate cubic Bezier arc length from control polygon & chord average so dashes stay uniform.
        let chord = p0.distance(p3);
        let poly = p0.distance(p1) + p1.distance(p2) + p2.distance(p3);
        let approx_len = (chord + poly) * 0.5;

        let highlighted = project.selected_graph_node.as_deref().is_some_and(|sel| {
            sel == wire.source_node_id || sel == wire.target_node_id
        });
        let connected_to_playing = playing_node_id
            .is_some_and(|p| p == wire.source_node_id || p == wire.target_node_id);
        let (color, width, dash_count, dash_ratio) = wire_style_params(
            wire.is_call,
            wire.conditional,
            highlighted,
            approx_len,
            scale_factor,
        );
        let dash_offset = if highlighted || connected_to_playing {
            elapsed * 1.45
        } else {
            0.0
        };
        let feather = 1.0 * scale_factor;
        let fade_end = if wire.fade_exit { 1.0 } else { 0.0 };

        // Avoid mutating Assets<ConnectionMaterial> (and triggering GPU re-upload) when unchanged.
        if let Some(existing) = materials.get(&mat_node.0) {
            let same = existing.p0.distance_squared(p0) < 0.01
                && existing.p1.distance_squared(p1) < 0.01
                && existing.p2.distance_squared(p2) < 0.01
                && existing.p3.distance_squared(p3) < 0.01
                && existing.color.distance_squared(color) < 1e-5
                && (existing.width - width).abs() < 0.01
                && (existing.dash_count - dash_count).abs() < 0.01
                && (existing.dash_offset - dash_offset).abs() < 0.005
                && (existing.fade_end - fade_end).abs() < 0.01;
            if same {
                continue;
            }
        }

        if let Some(mut mat) = materials.get_mut(&mat_node.0) {
            mat.p0 = p0;
            mat.p1 = p1;
            mat.p2 = p2;
            mat.p3 = p3;
            mat.color = color;
            mat.width = width;
            mat.feather = feather;
            mat.dash_count = dash_count;
            mat.dash_ratio = dash_ratio;
            mat.dash_offset = dash_offset;
            mat.fade_end = fade_end;
        }
    }
}

fn rebuild_context_menu_on_change(
    project: Res<EditorProject>,
    mut menu: ResMut<GraphContextMenuState>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut q_overlay: Query<(Entity, &mut Node), With<GraphContextMenuOverlay>>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut commands: Commands,
) {
    if menu.last_built_revision == menu.revision {
        return;
    }
    let Ok((overlay_ent, mut style)) = q_overlay.single_mut() else {
        return;
    };
    menu.last_built_revision = menu.revision;
    redraw.write(RequestRedraw);

    commands.entity(overlay_ent).despawn_children();
    if !menu.open {
        style.display = Display::None;
        return;
    }

    let vp_logical = q_vp
        .single()
        .map(|c| c.size() * c.inverse_scale_factor())
        .unwrap_or(Vec2::new(720.0, 340.0));

    enum MenuItemSpec {
        Action {
            icon: Icon,
            label: String,
            action: GraphContextAction,
            danger: bool,
        },
        Divider,
    }

    let mut items: Vec<MenuItemSpec> = Vec::new();
    match &menu.target {
        ContextMenuTarget::Canvas => match &project.graph_scope {
            GraphScope::Root => {
                items.push(MenuItemSpec::Action {
                    icon: Icon::FilePlus,
                    label: "New Script".to_string(),
                    action: GraphContextAction::NewScriptHere,
                    danger: false,
                });
                items.push(MenuItemSpec::Action {
                    icon: Icon::FolderPlus,
                    label: "New Folder".to_string(),
                    action: GraphContextAction::NewFolderHere,
                    danger: false,
                });
                items.push(MenuItemSpec::Divider);
                items.push(MenuItemSpec::Action {
                    icon: Icon::LayoutGrid,
                    label: "Auto-Arrange Layout".to_string(),
                    action: GraphContextAction::AutoArrange,
                    danger: false,
                });
                items.push(MenuItemSpec::Action {
                    icon: Icon::Maximize,
                    label: "Fit Graph to View".to_string(),
                    action: GraphContextAction::FitGraph,
                    danger: false,
                });
            }
            GraphScope::Folder(_folder) => {
                items.push(MenuItemSpec::Action {
                    icon: Icon::FilePlus,
                    label: "New Script".to_string(),
                    action: GraphContextAction::NewScriptHere,
                    danger: false,
                });
                items.push(MenuItemSpec::Divider);
                items.push(MenuItemSpec::Action {
                    icon: Icon::LayoutGrid,
                    label: "Auto-Arrange Layout".to_string(),
                    action: GraphContextAction::AutoArrange,
                    danger: false,
                });
                items.push(MenuItemSpec::Action {
                    icon: Icon::Maximize,
                    label: "Fit Graph to View".to_string(),
                    action: GraphContextAction::FitGraph,
                    danger: false,
                });
                items.push(MenuItemSpec::Action {
                    icon: Icon::ArrowLeft,
                    label: "Back to Home".to_string(),
                    action: GraphContextAction::StepUpScope,
                    danger: false,
                });
            }
            GraphScope::Script(_) => {
                items.push(MenuItemSpec::Action {
                    icon: Icon::LayoutGrid,
                    label: "Auto-Arrange Blocks".to_string(),
                    action: GraphContextAction::AutoArrange,
                    danger: false,
                });
                items.push(MenuItemSpec::Action {
                    icon: Icon::Maximize,
                    label: "Fit Graph to View".to_string(),
                    action: GraphContextAction::FitGraph,
                    danger: false,
                });
                items.push(MenuItemSpec::Action {
                    icon: Icon::ArrowLeft,
                    label: "Up to Parent Graph".to_string(),
                    action: GraphContextAction::StepUpScope,
                    danger: false,
                });
            }
        },
        ContextMenuTarget::ScriptNode { path } => {
            items.push(MenuItemSpec::Action {
                icon: Icon::FileText,
                label: "Open Script".to_string(),
                action: GraphContextAction::OpenScript(path.clone()),
                danger: false,
            });
            items.push(MenuItemSpec::Action {
                icon: Icon::Layers,
                label: "Inspect Script CFG".to_string(),
                action: GraphContextAction::InspectScriptCfg(path.clone()),
                danger: false,
            });
            items.push(MenuItemSpec::Action {
                icon: Icon::FilePlay,
                label: "Run Script".to_string(),
                action: GraphContextAction::RunScript(path.clone()),
                danger: false,
            });
            if path != &project.startup_script {
                items.push(MenuItemSpec::Divider);
                items.push(MenuItemSpec::Action {
                    icon: Icon::Trash2,
                    label: "Delete Script".to_string(),
                    action: GraphContextAction::DeleteScript(path.clone()),
                    danger: true,
                });
            }
        }
        ContextMenuTarget::FolderNode { folder } => {
            items.push(MenuItemSpec::Action {
                icon: Icon::FolderOpen,
                label: format!("Open {folder}"),
                action: GraphContextAction::OpenFolder(folder.clone()),
                danger: false,
            });
            items.push(MenuItemSpec::Action {
                icon: Icon::FilePlus,
                label: "New Script in Folder".to_string(),
                action: GraphContextAction::NewScriptInFolder(folder.clone()),
                danger: false,
            });
            items.push(MenuItemSpec::Divider);
            items.push(MenuItemSpec::Action {
                icon: Icon::Trash2,
                label: "Delete Folder Scripts".to_string(),
                action: GraphContextAction::DeleteFolder(folder.clone()),
                danger: true,
            });
        }
    }

    let approx_h = items
        .iter()
        .map(|it| match it {
            MenuItemSpec::Action { .. } => 30.0,
            MenuItemSpec::Divider => 9.0,
        })
        .sum::<f32>()
        + 12.0;
    let clamped_x = menu.screen_pos.x.clamp(6.0, (vp_logical.x - 204.0).max(6.0));
    let clamped_y = menu.screen_pos.y.clamp(6.0, (vp_logical.y - approx_h - 6.0).max(6.0));
    style.left = px(clamped_x);
    style.top = px(clamped_y);
    style.display = Display::Flex;

    for item in items {
        let child = match item {
            MenuItemSpec::Divider => commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        height: px(1),
                        margin: UiRect::vertical(px(3)),
                    }
                    BackgroundColor({colors::PANEL_BORDER})
                    Pickable::IGNORE
                })
                .id(),
            MenuItemSpec::Action {
                icon,
                label,
                action,
                danger,
            } => {
                let fg = if danger {
                    colors::ERROR_RED
                } else {
                    colors::TEXT_PRIMARY
                };
                let icon_color = if danger {
                    colors::ERROR_RED
                } else {
                    colors::TEXT_MUTED
                };
                commands
                    .spawn_scene(bsn! {
                        Node {
                            width: percent(100),
                            height: px(28),
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            padding: UiRect::horizontal(px(8)),
                            column_gap: px(8),
                            border_radius: BorderRadius::all(px(4)),
                        }
                        BackgroundColor({Color::NONE})
                        action
                        EntityCursor::System(SystemCursorIcon::Pointer)
                        on(on_context_action_press)
                        on(on_context_action_over)
                        on(on_context_action_out)
                        Children [
                            @{icons::icon(icon, 13.0, icon_color)}
                            --
                            Text({label})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::REGULAR),
                                font_size: FontSize::Px(12.0),
                            }
                            TextColor({fg})
                            Pickable::IGNORE
                        ]
                    })
                    .id()
            }
        };
        commands.entity(overlay_ent).add_child(child);
    }
}

fn on_context_action_over(
    over: On<PointerOver>,
    mut q: Query<&mut BackgroundColor, With<GraphContextAction>>,
) {
    if let Ok(mut bg) = q.get_mut(over.event_target()) {
        bg.0 = colors::ROW_HOVER;
    }
}

fn on_context_action_out(
    out: On<PointerOut>,
    mut q: Query<&mut BackgroundColor, With<GraphContextAction>>,
) {
    if let Ok(mut bg) = q.get_mut(out.event_target()) {
        bg.0 = Color::NONE;
    }
}

fn on_context_action_press(
    mut press: On<PointerPress>,
    actions: Query<&GraphContextAction>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
    mut menu: ResMut<GraphContextMenuState>,
    mut playback: ResMut<ViewportPlaybackState>,
    mut control: MessageWriter<RuntimeControl>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    let Ok(action) = actions.get(press.event_target()).cloned() else {
        return;
    };
    press.propagate(false);
    let world_pos = menu.world_pos;
    menu.close();

    match action {
        GraphContextAction::NewScriptHere => {
            let folder = match &project.graph_scope {
                GraphScope::Folder(f) => Some(f.clone()),
                _ => None,
            };
            project.create_new_script_at(folder.as_deref(), Some(world_pos));
        }
        GraphContextAction::NewFolderHere => {
            project.create_new_folder_script_at(Some(world_pos));
        }
        GraphContextAction::AutoArrange => {
            project.auto_layout_graph();
        }
        GraphContextAction::FitGraph => {
            let graph = active_display_graph(&project);
            if !graph.nodes.is_empty() {
                let mut min_pt = Vec2::splat(f32::MAX);
                let mut max_pt = Vec2::splat(f32::MIN);
                for node in &graph.nodes {
                    min_pt = min_pt.min(node.position);
                    max_pt = max_pt.max(node.position + Vec2::new(240.0, 160.0));
                }
                let bounds = (max_pt - min_pt).max(Vec2::splat(100.0));
                let vp_size = q_vp
                    .single()
                    .map(|c| c.size() * c.inverse_scale_factor())
                    .unwrap_or(Vec2::new(720.0, 340.0));
                let scale_x = (vp_size.x - 48.0) / bounds.x;
                let scale_y = (vp_size.y - 48.0) / bounds.y;
                view.target_zoom = scale_x.min(scale_y).clamp(MIN_ZOOM, 1.25);
                let center_world = (min_pt + max_pt) * 0.5;
                view.target_offset = vp_size * 0.5 - center_world * view.target_zoom;
            }
        }
        GraphContextAction::StepUpScope => {
            if project.step_up_graph_scope() {
                view.target_offset = Vec2::new(24.0, 48.0);
                view.target_zoom = 0.92;
            }
        }
        GraphContextAction::OpenScript(path) => {
            project.open_script(&path);
        }
        GraphContextAction::InspectScriptCfg(path) => {
            project.enter_script_scope(path);
            view.target_offset = Vec2::new(32.0, 58.0);
            view.target_zoom = 0.96;
        }
        GraphContextAction::RunScript(path) => {
            if project.has_dirty_documents() {
                let _ = project.save_all_dirty();
            }
            playback.paused = false;
            control.write(RuntimeControl::PlayScript { path: path.clone() });
            project.log_info(format!("Running {path}..."));
        }
        GraphContextAction::DeleteScript(path) => {
            project.delete_script(&path);
        }
        GraphContextAction::OpenFolder(folder) => {
            project.enter_folder_scope(folder);
            view.target_offset = Vec2::new(32.0, 58.0);
            view.target_zoom = 0.96;
        }
        GraphContextAction::NewScriptInFolder(folder) => {
            project.create_new_script_at(Some(&folder), None);
        }
        GraphContextAction::DeleteFolder(folder) => {
            project.delete_folder(&folder);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimap_projection_shrinks_nodes_on_zoom_out_and_tracks_far_pan() {
        let nodes_min = Vec2::new(0.0, 0.0);
        let nodes_max = Vec2::new(800.0, 400.0);

        // Zoomed-in viewport inside nodes -> union stays clamped to nodes.
        let p_in = compute_minimap_projection(
            nodes_min,
            nodes_max,
            Vec2::new(100.0, 50.0),
            Vec2::new(400.0, 200.0),
        );

        // Zoomed-out viewport much larger than nodes -> scale shrinks proportionally!
        let p_out = compute_minimap_projection(
            nodes_min,
            nodes_max,
            Vec2::new(-2000.0, -1000.0),
            Vec2::new(2800.0, 1400.0),
        );
        assert!(
            p_out.scale < p_in.scale * 0.3,
            "zooming out should shrink minimap scale: in={} out={}",
            p_in.scale,
            p_out.scale
        );
        // Both viewport and nodes remain within minimap bounds on zoom-out.
        let vp_tl_mm = (Vec2::new(-2000.0, -1000.0) - p_out.world_origin) * p_out.scale;
        let vp_br_mm = (Vec2::new(2800.0, 1400.0) - p_out.world_origin) * p_out.scale;
        assert!(vp_tl_mm.x >= 0.0 && vp_tl_mm.y >= 0.0);
        assert!(vp_br_mm.x <= MINIMAP_W + 0.5 && vp_br_mm.y <= MINIMAP_H + 0.5);

        // Far pan outside nodes -> union includes both nodes and off-canvas viewport.
        let p_pan = compute_minimap_projection(
            nodes_min,
            nodes_max,
            Vec2::new(1600.0, 900.0),
            Vec2::new(2200.0, 1200.0),
        );
        assert!(p_pan.scale < p_in.scale);
        let node_tl_mm = (nodes_min - p_pan.world_origin) * p_pan.scale;
        let pan_br_mm = (Vec2::new(2200.0, 1200.0) - p_pan.world_origin) * p_pan.scale;
        assert!(node_tl_mm.x >= 0.0 && node_tl_mm.y >= 0.0);
        assert!(pan_br_mm.x <= MINIMAP_W + 0.5 && pan_br_mm.y <= MINIMAP_H + 0.5);
    }

    #[test]
    fn coupled_zoom_animation_has_zero_anchor_drift_far_from_origin() {
        let anchor = Vec2::new(360.0, 200.0);
        let world_anchor = Vec2::new(24_000.0, 15_000.0);
        let z0 = 0.85_f32;
        let z1 = 1.15_f32;

        let mut view = GraphCanvasView {
            offset: anchor - world_anchor * z0,
            zoom: z0,
            target_offset: anchor - world_anchor * z1,
            target_zoom: z1,
            ..default()
        };

        let factor = 1.0 - (-16.0_f32 * (1.0 / 60.0)).exp();
        let mut steps = 0usize;
        let mut max_drift = 0.0_f32;
        let mut max_step_jump = 0.0_f32;
        let mut prev_screen = world_anchor * view.zoom + view.offset;

        while step_coupled_camera_damping(&mut view, factor) {
            let screen_now = world_anchor * view.zoom + view.offset;
            max_drift = max_drift.max(screen_now.distance(anchor));
            max_step_jump = max_step_jump.max(screen_now.distance(prev_screen));
            prev_screen = screen_now;
            steps += 1;
            assert!(steps < 300, "camera damping must converge cleanly");
        }

        assert_eq!(view.offset, view.target_offset);
        assert_eq!(view.zoom, view.target_zoom);
        assert!(
            max_drift < 0.05,
            "anchor drifted by {max_drift}px during far-from-origin zoom"
        );
        assert!(
            max_step_jump < 0.05,
            "anchor jumped by {max_step_jump}px on final zoom snap"
        );
    }
}
