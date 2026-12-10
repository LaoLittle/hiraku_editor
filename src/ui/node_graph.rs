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
use hiraku_engine::runtime_control::RuntimeControlStatus;

use crate::icons::{self, Icon};
use crate::layout::Tooltip;
use crate::model::{
    EditorProject, GraphNodeData, GraphNodeKind, StoryGraph,
    graph::{build_folder_subgraph, display_script_name},
};
use crate::theme::{color_to_linear_vec4, colors};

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

#[derive(Component, Default, Clone, Copy)]
struct ShowCallWiresIcon;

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
}

#[derive(Resource, Default)]
struct GraphSyncState {
    last_graph_revision: u64,
    last_selected_node: Option<String>,
    last_active_tab: Option<String>,
    last_runtime_script: Option<String>,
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
        .add_systems(
            Update,
            (
                ensure_grid_material,
                rebuild_graph_ui_on_change,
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
    let state = if project.show_call_wires { "shown" } else { "hidden" };
    project.log_info(format!("Graph call wires {state}"));
    project.bump_graph();
}

fn on_zoom_in(_: On<Activate>, mut view: ResMut<GraphCanvasView>) {
    view.target_zoom = (view.target_zoom * 1.20).clamp(MIN_ZOOM, MAX_ZOOM);
}

fn on_zoom_out(_: On<Activate>, mut view: ResMut<GraphCanvasView>) {
    view.target_zoom = (view.target_zoom / 1.20).clamp(MIN_ZOOM, MAX_ZOOM);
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
    mut view: ResMut<GraphCanvasView>,
) {
    if press.button == PointerButton::Primary || press.button == PointerButton::Middle {
        view.panning = true;
    }
}

fn on_node_card_press(
    mut press: On<PointerPress>,
    cards: Query<&GraphNodeCard>,
    q_vp: Query<&ComputedNode, With<GraphViewport>>,
    time: Res<Time>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(card) = cards.get(press.event_target()) {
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
                // Double-click a Folder card to smoothly drill down into `Home > Folder`.
                project.graph_folder_scope = Some(folder.clone());
                project.log_info(format!("Opened folder: Home > {folder}"));
                view.target_offset = Vec2::new(32.0, 58.0);
                view.target_zoom = 0.96;
                project.bump_graph();
            } else {
                // Double-click a Script card to smoothly center and zoom onto it.
                if let Some(node) = project.graph.node(&card.node_id) {
                    let vp_size = q_vp
                        .single()
                        .map(|c| c.size() * c.inverse_scale_factor())
                        .unwrap_or(Vec2::new(720.0, 340.0));
                    view.target_zoom = 1.05;
                    let center_world = node.position + Vec2::new(118.0, 64.0);
                    view.target_offset = vp_size * 0.5 - center_world * view.target_zoom;
                }
                if let Some(script_path) = &card.primary_script {
                    project.open_script(script_path);
                }
            }
            press.propagate(false);
            return;
        }

        view.last_click = Some((card.node_id.clone(), now));
        view.dragging_node = Some(card.node_id.clone());
        view.panning = false;
        project.select_graph_node(Some(card.node_id.clone()));
        if let Some(script_path) = &card.primary_script {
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
    let resolved_node_id = if project.graph.node(&badge.target_node_id).is_some() {
        Some(badge.target_node_id.clone())
    } else {
        project
            .graph
            .node_for_script(&target_script)
            .map(ToString::to_string)
    };

    // If the target node lives at top level, ensure we exit folder scope when needed.
    if let Some(target_node_id) = resolved_node_id {
        if project.graph_folder_scope.is_some()
            && active_display_graph(&project)
                .node(&target_node_id)
                .is_none()
        {
            project.graph_folder_scope = None;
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
    project.graph_folder_scope = None;
    project.log_info("Graph scope: Home");
    view.target_offset = Vec2::new(24.0, 20.0);
    view.target_zoom = 0.92;
    project.bump_graph();
    press.propagate(false);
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
    keys: Res<ButtonInput<KeyCode>>,
    focus: Res<InputFocus>,
    editable: Query<(), With<EditableText>>,
    mut project: ResMut<EditorProject>,
    mut view: ResMut<GraphCanvasView>,
) {
    if focus.get().is_some_and(|e| editable.contains(e)) {
        return;
    }
    if keys.just_pressed(KeyCode::Escape) && project.graph_folder_scope.is_some() {
        project.graph_folder_scope = None;
        project.log_info("Graph scope: Home");
        view.target_offset = Vec2::new(24.0, 20.0);
        view.target_zoom = 0.92;
        project.bump_graph();
    }
}

fn handle_graph_pan_zoom_and_node_drag(
    hover_map: Res<HoverMap>,
    mouse_buttons: Res<ButtonInput<MouseButton>>,
    mut motion: MessageReader<MouseMotion>,
    mut wheel: MessageReader<MouseWheel>,
    parents: Query<&ChildOf>,
    q_vp: Query<(Entity, &ComputedNode, &UiGlobalTransform), With<GraphViewport>>,
    mut view: ResMut<GraphCanvasView>,
    mut project: ResMut<EditorProject>,
    mut sync: ResMut<GraphSyncState>,
    mut q_cards: Query<(&GraphNodeCard, &mut Node, &mut GraphNodeAnim)>,
) {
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
            let zoom = view.zoom.max(MIN_ZOOM);
            let scale = view.drag_minimap_scale.max(0.0005);
            let world_delta = mouse_delta / scale;
            view.offset -= world_delta * zoom;
            view.target_offset = view.offset;
        }
    } else if let Some(node_id) = view.dragging_node.clone() {
        if mouse_delta != Vec2::ZERO {
            let world_delta = mouse_delta / view.zoom.max(MIN_ZOOM);
            if let Some(node) = project.graph.node_mut(&node_id) {
                node.position += world_delta;
                let new_pos = node.position;
                project.node_positions.insert(node_id.clone(), new_pos);
                sync.last_rendered_positions.insert(node_id.clone(), new_pos);
                sync.pending_camera_sync = sync.pending_camera_sync.max(1);
                for (card, mut style, mut anim) in &mut q_cards {
                    if card.node_id == node_id {
                        anim.current = new_pos;
                        anim.target = new_pos;
                        style.left = px(new_pos.x);
                        style.top = px(new_pos.y);
                    }
                }
            }
        }
    } else if view.panning && mouse_delta != Vec2::ZERO {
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

    let old_zoom = view.target_zoom;
    let new_zoom = (old_zoom * (1.0 + scroll_y * 0.12)).clamp(MIN_ZOOM, MAX_ZOOM);
    if (new_zoom - old_zoom).abs() > f32::EPSILON {
        let (_s, _a, center) = vp_tf.to_scale_angle_translation();
        let inv = vp_computed.inverse_scale_factor();
        let vp_half = vp_computed.size() * inv * 0.5;
        let _ = center;
        let world_center = (vp_half - view.target_offset) / old_zoom;
        view.target_zoom = new_zoom;
        view.target_offset = vp_half - world_center * new_zoom;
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
    let mut animating = false;

    if view.offset.distance(view.target_offset) > 0.25 {
        view.offset = view.offset.lerp(view.target_offset, factor);
        animating = true;
    } else if view.offset != view.target_offset {
        view.offset = view.target_offset;
    }

    if (view.zoom - view.target_zoom).abs() > 0.0015 {
        view.zoom += (view.target_zoom - view.zoom) * factor;
        animating = true;
    } else if view.zoom != view.target_zoom {
        view.zoom = view.target_zoom;
    }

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
    time: Res<Time>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    mut q_cards: Query<(&GraphNodeCard, &Visibility, &mut BorderColor)>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut last_tick: Local<f32>,
) {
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
    if let Some(folder) = project.graph_folder_scope.as_deref() {
        let docs: std::collections::BTreeMap<String, String> = project
            .documents
            .iter()
            .filter(|(k, _)| crate::model::graph::nested_story_folder(k).as_deref() == Some(folder))
            .map(|(k, v)| (k.clone(), v.source.clone()))
            .collect();
        build_folder_subgraph(&docs, folder, &project.startup_script)
    } else {
        project.graph.clone()
    }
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
    mut q_call_toggle_icon: Query<&mut TextColor, With<ShowCallWiresIcon>>,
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
    sync.last_graph_revision = project.graph_revision;
    sync.last_selected_node = project.selected_graph_node.clone();
    sync.last_active_tab = project.active_tab.clone();
    sync.last_runtime_script = runtime_script.clone();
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

    let display_graph = active_display_graph(&project);

    // 0. Update floating Breadcrumbs bar (`Home > RouteA`).
    if let Ok((bc_entity, mut bc_node)) = q_breadcrumbs.single_mut() {
        commands.entity(bc_entity).despawn_children();
        if let Some(folder) = project.graph_folder_scope.as_deref() {
            bc_node.display = Display::Flex;
            let home_btn = commands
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
                .id();
            let sep = commands
                .spawn_scene(bsn! {
                    @{icons::icon(Icon::ChevronRight, 11.5, colors::TEXT_MUTED)}
                })
                .id();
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
                        Text({folder.to_string()})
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
        } else {
            bc_node.display = Display::None;
        }
    }

    commands.entity(world_entity).despawn_children();
    commands.entity(wire_layer_entity).despawn_children();

    // 1. Spawn Script & Folder node cards inside GraphWorldLayer (with smooth transition from previous pos).
    for node in &display_graph.nodes {
        let is_selected = project.selected_graph_node.as_deref() == Some(node.id.as_str());
        let is_playing = runtime_script.as_deref().is_some_and(|rs| match &node.kind {
            GraphNodeKind::Script { path } => path == rs,
            GraphNodeKind::Folder { scripts, .. } => scripts.iter().any(|s| s == rs),
        });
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
            project.show_call_wires,
        );
        commands.entity(world_entity).add_child(card);
    }

    // 2. Spawn GPU cubic Bezier wire nodes inside GraphWireLayer.
    for edge in &display_graph.edges {
        if edge.is_call && !project.show_call_wires {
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
                },
            ))
            .id();
        commands.entity(wire_layer_entity).add_child(wire);
    }

    // 3. Rebuild bottom-right interactive Minimap silhouettes + inverted dark mask + viewport frame.
    if let Ok(minimap_entity) = q_minimap.single() {
        view.minimap_frame_hovered = false;
        commands.entity(minimap_entity).despawn_children();
        if !display_graph.nodes.is_empty() {
            for node in &display_graph.nodes {
                let is_selected = project.selected_graph_node.as_deref() == Some(node.id.as_str());
                let is_playing = runtime_script.as_deref().is_some_and(|rs| match &node.kind {
                    GraphNodeKind::Script { path } => path == rs,
                    GraphNodeKind::Folder { scripts, .. } => scripts.iter().any(|s| s == rs),
                });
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

/// Fast in-place highlight sync when only selection, active tab, or currently playing script changes.
/// Avoids despawning & respawning all 80+ graph cards and wires on every click!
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
    if sync.last_selected_node == project.selected_graph_node
        && sync.last_active_tab == project.active_tab
        && sync.last_runtime_script.as_deref() == runtime_script
    {
        return;
    }
    sync.last_selected_node = project.selected_graph_node.clone();
    sync.last_active_tab = project.active_tab.clone();
    sync.last_runtime_script = runtime_script.map(ToString::to_string);

    let mut playing_node_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (mut card, mut style, mut border) in &mut q_cards {
        let is_selected = project.selected_graph_node.as_deref() == Some(card.node_id.as_str());
        let is_playing = runtime_script
            .is_some_and(|rs| card.member_scripts.iter().any(|s| s == rs));
        if is_playing {
            playing_node_ids.insert(card.node_id.clone());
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
        let is_selected = project.selected_graph_node.as_deref() == Some(mm_rect.node_id.as_str());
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
    };
    let member_scripts = match &node.kind {
        GraphNodeKind::Script { path } => vec![path.clone()],
        GraphNodeKind::Folder { scripts, .. } => scripts.clone(),
    };
    let folder_name = match &node.kind {
        GraphNodeKind::Folder { folder, .. } => Some(folder.clone()),
        GraphNodeKind::Script { .. } => None,
    };
    let is_folder = folder_name.is_some();
    let card_bg = if is_folder {
        colors::GRAPH_FOLDER_BG
    } else {
        colors::GRAPH_NODE_BG
    };
    let title = node.title.clone();
    let header_icon = if is_folder {
        Icon::Folder
    } else if is_playing {
        Icon::Play
    } else {
        Icon::FileText
    };
    let header_icon_color = if is_playing {
        colors::GRAPH_NODE_ACTIVE_BORDER
    } else if is_folder {
        colors::PAUSE_AMBER
    } else if is_selected {
        colors::GRAPH_NODE_SELECTED_BORDER
    } else {
        colors::TEXT_MUTED
    };
    let desc = if is_folder {
        format!("{} · double-click", node.description)
    } else {
        node.description.clone()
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
        if port.is_entry_target || (port.is_call && !show_call_wires) {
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
            } else {
                colors::TEXT_MUTED
            };
            let badge_border = if port.is_call {
                colors::CALL_CYAN.with_alpha(0.35)
            } else {
                colors::PANEL_BORDER
            };
            let badge_row = commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        display: Display::Flex,
                        flex_direction: FlexDirection::Column,
                        align_items: AlignItems::End,
                        row_gap: px(2),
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
                    Tooltip("Jump to Target Node")
                    EntityCursor::System(SystemCursorIcon::Pointer)
                    on(on_portal_badge_press)
                    Children [
                        Node {
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            column_gap: px(4),
                        }
                        Children [
                            @{icons::icon(badge_glyph, 11.0, badge_accent)}
                            --
                            Text({badge_text})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::REGULAR),
                                font_size: FontSize::Px(11.0),
                            }
                            TextColor({badge_accent})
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
                })
                .id();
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
        let target_text = if port.is_call {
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

        // Prefer matching the specific script row anchor inside a Folder node; fall back to node header anchor.
        let dst_center = inputs_map
            .get(&(wire.target_node_id.as_str(), Some(wire.target_script.as_str())))
            .or_else(|| inputs_map.get(&(wire.target_node_id.as_str(), None)))
            .copied();

        let Some(dst_center) = dst_center else {
            if *vis != Visibility::Hidden {
                *vis = Visibility::Hidden;
            }
            continue;
        };

        let p0_vp = src_center - vp_top_left;
        let p3_vp = dst_center - vp_top_left;
        let dx = ((p3_vp.x - p0_vp.x).abs() * 0.5).clamp(56.0 * scale_factor, 220.0 * scale_factor);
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

        // Avoid mutating Assets<ConnectionMaterial> (and triggering GPU re-upload) when unchanged.
        if let Some(existing) = materials.get(&mat_node.0) {
            let same = existing.p0.distance_squared(p0) < 0.01
                && existing.p1.distance_squared(p1) < 0.01
                && existing.p2.distance_squared(p2) < 0.01
                && existing.p3.distance_squared(p3) < 0.01
                && existing.color.distance_squared(color) < 1e-5
                && (existing.width - width).abs() < 0.01
                && (existing.dash_count - dash_count).abs() < 0.01
                && (existing.dash_offset - dash_offset).abs() < 0.005;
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
}
