//! Left column: Multi-tab Script Editor with Naninovel-style Visual Command List + Code view.
//!
//! Built with Bevy 0.20 `bsn!` and official `bevy_feathers` controls.

use bevy::{
    feathers::{
        constants::{fonts, size},
        controls::{ButtonVariant, FeathersToolButton},
    },
    input::mouse::{MouseScrollUnit, MouseWheel},
    picking::{cursor::EntityCursor, hover::HoverMap},
    prelude::*,
    text::FontSourceTemplate,
    ui_widgets::Activate,
    window::{PrimaryWindow, RequestRedraw, SystemCursorIcon},
};

use hiraku_engine::runtime_control::RuntimeControlStatus;

use crate::icons::{self, Icon};
use crate::layout::Tooltip;
use crate::model::{
    CommandItem, CommandKind, EditorProject, NewCommandPreset, ScriptViewMode,
    graph::display_script_name,
};
use crate::theme::{colors, command_accent};
use crate::ui::toolbar::PreviewLaunchRequest;

#[derive(Component, Default, Clone, Copy)]
pub struct ScriptTabBarContainer;

#[derive(Component, Default, Clone, Copy)]
pub struct CommandListScrollArea;

#[derive(Component, Default, Clone, Copy)]
pub struct CommandListBody;

#[derive(Component, Default, Clone, Copy)]
pub struct ViewModeToggleIcon;

#[derive(Component, Clone, Default)]
struct ScriptTabButton {
    path: String,
}

#[derive(Component, Clone, Default)]
struct CloseTabButton {
    path: String,
}

#[derive(Component, Clone, Copy, Default)]
struct CommandRowButton {
    row_position: usize,
    command_index: usize,
    selected: bool,
    playing: bool,
}

#[derive(Component, Clone, Default)]
struct SearchResultRow {
    path: String,
    command_index: Option<usize>,
    line: Option<usize>,
}

#[derive(Component, Clone, Copy)]
struct InsertPresetButton(NewCommandPreset);

impl Default for InsertPresetButton {
    fn default() -> Self {
        Self(NewCommandPreset::Dialogue)
    }
}

const CMD_ROW_HEIGHT: f32 = 26.0;
const CMD_ROW_GAP: f32 = 2.0;
const CMD_ROW_PITCH: f32 = CMD_ROW_HEIGHT + CMD_ROW_GAP;
const CODE_ROW_HEIGHT: f32 = 18.0;
const CODE_ROW_PITCH: f32 = CODE_ROW_HEIGHT + CMD_ROW_GAP;
/// Scripts with `<= VIRTUALIZE_THRESHOLD` rows render all rows once so scrolling never
/// despawns/respawns entities; larger scripts (e.g. 2,000+ lines) switch to windowed rendering.
const VIRTUALIZE_THRESHOLD: usize = 400;
const VIRTUAL_OVERSCAN_ROWS: usize = 28;
const VIRTUAL_BUCKET_ROWS: usize = 16;

#[derive(Resource, Default)]
struct CommandListSyncState {
    last_revision: u64,
    last_playing_cmd: Option<usize>,
    last_window_bucket: usize,
    last_active_tab: Option<String>,
    last_row_click: Option<(usize, f64)>,
    last_cull_scroll_y: f32,
    last_cull_viewport_h: f32,
    last_cull_row_count: usize,
}

pub struct CommandListPlugin;

impl Plugin for CommandListPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<CommandListSyncState>().add_systems(
            Update,
            (
                handle_command_list_scroll,
                rebuild_command_list_on_change,
                cull_offscreen_command_rows,
                animate_playing_command_pulse,
            )
                .chain(),
        );
    }
}

pub fn command_list_panel_scene() -> impl Scene {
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
            // Top tab strip + mode toggle
            Node {
                width: percent(100),
                min_height: px(32),
                flex_shrink: 0.0,
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::axes(px(6), px(4)),
                column_gap: px(4),
                border: UiRect::bottom(px(1)),
            }
            BackgroundColor({colors::PANEL_HEADER_BG})
            BorderColor::all(colors::PANEL_BORDER)
            Children [
                Node {
                    flex_grow: 1.0,
                    min_width: px(0),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(4),
                    overflow: Overflow::clip(),
                }
                ScriptTabBarContainer
                --
                @FeathersToolButton {
                    @caption: bsn! { @{icons::button_icon(Icon::Plus, 14.0)} },
                    @variant: ButtonVariant::Plain,
                }
                Tooltip("New Script")
                on(on_new_script_clicked)
                --
                @FeathersToolButton {
                    @caption: bsn! {
                        @{icons::button_icon(Icon::Code, 13.5)}
                        ViewModeToggleIcon
                    },
                    @variant: ButtonVariant::Normal,
                }
                Tooltip("Toggle Command List / Raw Code")
                on(on_toggle_view_mode)
            ]
            --
            // Scrollable Command List / Code body
            Node {
                width: percent(100),
                flex_grow: 1.0,
                flex_basis: px(0),
                min_height: px(0),
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                overflow: Overflow {
                    x: OverflowAxis::Clip,
                    y: OverflowAxis::Scroll,
                },
                padding: UiRect::all(px(6)),
            }
            CommandListScrollArea
            ScrollPosition::default()
            Pickable::default()
            Children [
                Node {
                    width: percent(100),
                    flex_shrink: 0.0,
                    display: Display::Flex,
                    flex_direction: FlexDirection::Column,
                    row_gap: px(2),
                }
                CommandListBody
            ]
            --
            // Footer command authoring bar (insert / reorder / format / delete)
            Node {
                width: percent(100),
                flex_shrink: 0.0,
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                row_gap: px(4),
                padding: UiRect::all(px(6)),
                border: UiRect::top(px(1)),
            }
            BackgroundColor({colors::PANEL_HEADER_BG})
            BorderColor::all(colors::PANEL_BORDER)
            Children [
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    flex_wrap: FlexWrap::Wrap,
                    column_gap: px(4),
                    row_gap: px(4),
                }
                Children [
                    @preset_button(Icon::MessageSquare, "Insert Dialogue", NewCommandPreset::Dialogue)
                    --
                    @preset_button(Icon::Image, "Insert Background", NewCommandPreset::Background)
                    --
                    @preset_button(Icon::User, "Insert Character", NewCommandPreset::Character)
                    --
                    @preset_button(Icon::Music, "Insert Audio / BGM", NewCommandPreset::Audio)
                    --
                    @preset_button(Icon::GitBranch, "Insert Choice", NewCommandPreset::Choice)
                    --
                    @preset_button(Icon::GitFork, "Insert If Branch", NewCommandPreset::If)
                    --
                    @preset_button(Icon::Clock, "Insert Wait", NewCommandPreset::Wait)
                    --
                    @preset_button(Icon::ArrowRight, "Insert Goto", NewCommandPreset::Navigate)
                    --
                    @preset_button(Icon::CornerDownRight, "Insert Call", NewCommandPreset::Call)
                    --
                    @preset_button(Icon::Hash, "Insert Comment", NewCommandPreset::Comment)
                ]
                --
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    column_gap: px(4),
                }
                Children [
                    Node {
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        column_gap: px(4),
                    }
                    Children [
                        @FeathersToolButton {
                            @caption: bsn! { @{icons::button_icon(Icon::ArrowUp, 13.5)} },
                            @variant: ButtonVariant::Normal,
                        }
                        Tooltip("Move Command Up")
                        on(on_move_up_clicked)
                        --
                        @FeathersToolButton {
                            @caption: bsn! { @{icons::button_icon(Icon::ArrowDown, 13.5)} },
                            @variant: ButtonVariant::Normal,
                        }
                        Tooltip("Move Command Down")
                        on(on_move_down_clicked)
                        --
                        @FeathersToolButton {
                            @caption: bsn! { @{icons::button_icon(Icon::Copy, 13.0)} },
                            @variant: ButtonVariant::Normal,
                        }
                        Tooltip("Duplicate Command (Cmd+D)")
                        on(on_duplicate_clicked)
                        --
                        @FeathersToolButton {
                            @caption: bsn! { @{icons::button_icon(Icon::Sparkles, 13.0)} },
                            @variant: ButtonVariant::Normal,
                        }
                        Tooltip("Format Script")
                        on(on_format_clicked)
                    ]
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon_colored(Icon::Trash2, 13.5, colors::ERROR_RED)} },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Delete Selected Command")
                    on(on_delete_clicked)
                ]
            ]
        ]
    }
}

fn preset_button(glyph: Icon, tip: &'static str, preset: NewCommandPreset) -> impl Scene {
    bsn! {
        @FeathersToolButton {
            @caption: bsn! { @{icons::button_icon(glyph, 13.0)} },
            @variant: ButtonVariant::Normal,
        }
        InsertPresetButton(preset)
        Tooltip(tip)
        on(on_insert_preset_clicked)
    }
}

fn on_new_script_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.create_new_script(None);
}

fn on_toggle_view_mode(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.script_view_mode = match project.script_view_mode {
        ScriptViewMode::Commands => ScriptViewMode::Code,
        ScriptViewMode::Code => ScriptViewMode::Commands,
    };
    project.bump();
}

fn on_insert_preset_clicked(
    activate: On<Activate>,
    q_btn: Query<&InsertPresetButton>,
    mut project: ResMut<EditorProject>,
) {
    if let Ok(preset) = q_btn.get(activate.event_target()) {
        project.insert_command(preset.0);
    }
}

fn on_move_up_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.move_selected_command(-1);
}

fn on_move_down_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.move_selected_command(1);
}

fn on_duplicate_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.duplicate_selected_command();
}

fn on_format_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.format_active_script();
}

fn on_delete_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.delete_selected_command();
}

fn on_tab_press(
    mut press: On<PointerPress>,
    tabs: Query<&ScriptTabButton>,
    mut project: ResMut<EditorProject>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(tab) = tabs.get(press.event_target()) {
        project.open_script(&tab.path);
        press.propagate(false);
    }
}

fn on_tab_close_press(
    mut press: On<PointerPress>,
    closes: Query<&CloseTabButton>,
    mut project: ResMut<EditorProject>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(btn) = closes.get(press.event_target()) {
        project.close_tab(&btn.path);
        press.propagate(false);
    }
}

fn on_command_row_press(
    mut press: On<PointerPress>,
    rows: Query<&CommandRowButton>,
    time: Res<Time>,
    mut sync: ResMut<CommandListSyncState>,
    mut project: ResMut<EditorProject>,
    mut preview_req: MessageWriter<PreviewLaunchRequest>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(row) = rows.get(press.event_target()) {
        let now = time.elapsed_secs_f64();
        let is_double_click = sync
            .last_row_click
            .is_some_and(|(prev_idx, prev_t)| prev_idx == row.command_index && (now - prev_t) < 0.36);

        project.select_command(Some(row.command_index));
        if is_double_click {
            sync.last_row_click = None;
            if let Some(path) = project.active_tab.clone()
                && !hiraku_ui::is_ui_source_path(&path)
            {
                preview_req.write(PreviewLaunchRequest {
                    script_path: Some(path),
                });
            }
        } else {
            sync.last_row_click = Some((row.command_index, now));
        }
        press.propagate(false);
    }
}

fn on_bottom_append_over(
    over: On<PointerOver>,
    mut q: Query<(&mut BackgroundColor, &mut BorderColor)>,
) {
    if let Ok((mut bg, mut border)) = q.get_mut(over.event_target()) {
        bg.0 = colors::ROW_HOVER;
        *border = BorderColor::all(colors::ROW_SELECTED_BORDER);
    }
}

fn on_bottom_append_out(
    out: On<PointerOut>,
    mut q: Query<(&mut BackgroundColor, &mut BorderColor)>,
) {
    if let Ok((mut bg, mut border)) = q.get_mut(out.event_target()) {
        bg.0 = Color::NONE;
        *border = BorderColor::all(colors::PANEL_BORDER);
    }
}

/// Gently pulses the warm amber outline on the currently playing Command List row
/// and keeps smooth animations ticking while the editor window is focused.
fn animate_playing_command_pulse(
    time: Res<Time>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut rows: Query<(&CommandRowButton, &mut BorderColor)>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut last_tick: Local<f32>,
) {
    let focused = windows.single().is_ok_and(|w| w.focused);
    if !focused {
        return;
    }
    let now = time.elapsed_secs();
    if (now - *last_tick) < (1.0 / 30.0) {
        return;
    }
    let pulse = 0.72 + 0.28 * (now * 3.0).sin();
    let mut has_playing = false;
    for (row, mut border) in &mut rows {
        if row.playing {
            has_playing = true;
            let c = colors::ROW_PLAYING_BORDER.to_srgba();
            *border = BorderColor::all(Color::srgba(
                (c.red * (0.85 + 0.20 * pulse)).min(1.0),
                (c.green * (0.85 + 0.20 * pulse)).min(1.0),
                (c.blue * (0.85 + 0.20 * pulse)).min(1.0),
                0.76 + 0.24 * pulse,
            ));
        }
    }
    if has_playing {
        *last_tick = now;
        redraw.write(RequestRedraw);
    }
}

fn on_search_hit_press(
    mut press: On<PointerPress>,
    hits: Query<&SearchResultRow>,
    mut project: ResMut<EditorProject>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(hit) = hits.get(press.event_target()) {
        if let Some(idx) = hit.command_index {
            project.open_script(&hit.path);
            project.select_command(Some(idx));
        } else {
            project.focus_playing(&hit.path, hit.line);
        }
        press.propagate(false);
    }
}

fn on_bottom_append_press(
    mut press: On<PointerPress>,
    mut project: ResMut<EditorProject>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    let last_idx = project
        .active_doc()
        .and_then(|d| (!d.commands.is_empty()).then_some(d.commands.len() - 1));
    project.selected_command = last_idx;
    project.insert_command(NewCommandPreset::Dialogue);
    press.propagate(false);
}

fn on_command_row_over(
    over: On<PointerOver>,
    mut rows: Query<(&CommandRowButton, &mut BackgroundColor)>,
) {
    if let Ok((row, mut bg)) = rows.get_mut(over.event_target())
        && !row.selected
        && !row.playing
    {
        bg.0 = colors::ROW_HOVER;
    }
}

fn on_command_row_out(
    out: On<PointerOut>,
    mut rows: Query<(&CommandRowButton, &mut BackgroundColor)>,
) {
    if let Ok((row, mut bg)) = rows.get_mut(out.event_target())
        && !row.selected
        && !row.playing
    {
        bg.0 = Color::NONE;
    }
}

fn compute_max_scroll_y(total_rows: usize, pitch: f32, viewport_h: f32, extra_h: f32) -> f32 {
    let content_h = (total_rows as f32) * pitch + extra_h;
    (content_h - viewport_h).max(0.0)
}

fn compute_virtual_window(
    total_rows: usize,
    scroll_y: f32,
    viewport_h: f32,
    pitch: f32,
) -> (usize, usize, usize) {
    if total_rows <= VIRTUALIZE_THRESHOLD {
        return (0, total_rows, 0);
    }
    let clamped_scroll = scroll_y.max(0.0);
    let bucket = ((clamped_scroll / pitch).floor() as usize) / VIRTUAL_BUCKET_ROWS;
    let anchor_row = bucket * VIRTUAL_BUCKET_ROWS;
    let visible_count = ((viewport_h / pitch).ceil() as usize) + VIRTUAL_BUCKET_ROWS + 4;
    let first = anchor_row
        .saturating_sub(VIRTUAL_OVERSCAN_ROWS)
        .min(total_rows);
    let last = (anchor_row + visible_count + VIRTUAL_OVERSCAN_ROWS).min(total_rows);
    (first, last, bucket)
}

fn active_list_metrics(project: &EditorProject) -> (usize, f32, f32) {
    if !project.search_query.trim().is_empty() {
        return (26, CMD_ROW_PITCH, 48.0);
    }
    let Some(doc) = project.active_doc() else {
        return (0, CMD_ROW_PITCH, 0.0);
    };
    match project.script_view_mode {
        ScriptViewMode::Commands => (doc.commands.len(), CMD_ROW_PITCH, 56.0),
        ScriptViewMode::Code => (doc.source.lines().count(), CODE_ROW_PITCH, 24.0),
    }
}

fn handle_command_list_scroll(
    hover_map: Res<HoverMap>,
    project: Res<EditorProject>,
    mut wheel: MessageReader<MouseWheel>,
    parents: Query<&ChildOf>,
    mut scroll_areas: Query<
        (Entity, &ComputedNode, &mut ScrollPosition),
        With<CommandListScrollArea>,
    >,
    q_body: Query<&ComputedNode, (With<CommandListBody>, Without<CommandListScrollArea>)>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let Ok((scroll_entity, scroll_computed, mut scroll_pos)) = scroll_areas.single_mut() else {
        return;
    };
    let mut delta_y = 0.0f32;
    for ev in wheel.read() {
        let step = match ev.unit {
            MouseScrollUnit::Line => ev.y * 28.0,
            MouseScrollUnit::Pixel => ev.y,
        };
        delta_y += step;
    }
    if delta_y.abs() < f32::EPSILON {
        return;
    }

    let hovered = hover_map.values().any(|map| {
        map.keys().any(|&entity| {
            entity == scroll_entity
                || parents
                    .iter_ancestors(entity)
                    .any(|anc| anc == scroll_entity)
        })
    });

    if hovered {
        let inv = scroll_computed.inverse_scale_factor();
        let viewport_h = (scroll_computed.size().y * inv - 12.0).max(120.0);
        let (total_rows, pitch, extra_h) = active_list_metrics(&project);
        let computed_max = q_body
            .single()
            .ok()
            .map(|b| (b.size().y * b.inverse_scale_factor() - viewport_h).max(0.0))
            .unwrap_or(0.0);
        let estimated_max = compute_max_scroll_y(total_rows, pitch, viewport_h, extra_h);
        let max_scroll = if total_rows > VIRTUALIZE_THRESHOLD {
            estimated_max
        } else {
            computed_max.max(estimated_max)
        };
        let next_y = (scroll_pos.y - delta_y).clamp(0.0, max_scroll);
        if (next_y - scroll_pos.y).abs() > 0.01 {
            scroll_pos.y = next_y;
            redraw.write(RequestRedraw);
        }
    }
}

/// Hides offscreen `CommandRowButton`s via `Visibility::Hidden` so scrolling normal scripts
/// never despawns/respawns entities while offscreen text glyphs skip `prepare_uinodes` / `clip_polygon`.
fn cull_offscreen_command_rows(
    mut sync: ResMut<CommandListSyncState>,
    q_scroll: Query<(&ComputedNode, &ScrollPosition), With<CommandListScrollArea>>,
    mut q_rows: Query<(&CommandRowButton, &mut Visibility)>,
) {
    let Ok((computed, scroll_pos)) = q_scroll.single() else {
        return;
    };
    let viewport_h = computed.size().y * computed.inverse_scale_factor();
    if viewport_h <= 16.0 {
        return;
    }
    let row_count = q_rows.iter().len();
    if row_count == 0 {
        sync.last_cull_row_count = 0;
        return;
    }
    let scroll_y = scroll_pos.y.max(0.0);
    if (sync.last_cull_scroll_y - scroll_y).abs() < 4.0
        && (sync.last_cull_viewport_h - viewport_h).abs() < 4.0
        && sync.last_cull_row_count == row_count
    {
        return;
    }
    sync.last_cull_scroll_y = scroll_y;
    sync.last_cull_viewport_h = viewport_h;
    sync.last_cull_row_count = row_count;

    let margin = CMD_ROW_PITCH * 8.0;
    let vis_top = (scroll_y - margin).max(0.0);
    let vis_bot = scroll_y + viewport_h + margin;

    for (row, mut vis) in &mut q_rows {
        let row_top = (row.row_position as f32) * CMD_ROW_PITCH;
        let row_bot = row_top + CMD_ROW_HEIGHT;
        let desired = if row_bot >= vis_top && row_top <= vis_bot {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        if *vis != desired {
            *vis = desired;
        }
    }
}

fn rebuild_command_list_on_change(
    mut project: ResMut<EditorProject>,
    runtime_status: Option<Res<RuntimeControlStatus>>,
    mut sync: ResMut<CommandListSyncState>,
    q_tabs: Query<Entity, With<ScriptTabBarContainer>>,
    mut q_scroll: Query<(&ComputedNode, &mut ScrollPosition), With<CommandListScrollArea>>,
    q_body: Query<Entity, With<CommandListBody>>,
    mut q_mode_icon: Query<&mut Text, With<ViewModeToggleIcon>>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut commands: Commands,
) {
    let rt_script = runtime_status
        .as_deref()
        .and_then(|s| s.current_script.as_deref());
    let rt_line = runtime_status.as_deref().and_then(|s| s.current_line);

    // Only track the playing command when the runtime is actually executing the active tab.
    // Background execution of another script (e.g. `boot.hks` while editing `b999.hks`)
    // must NEVER despawn and respawn the Command List!
    let playing_cmd_id = if rt_script == project.active_tab.as_deref() {
        project.active_doc().and_then(|doc| {
            rt_line.and_then(|line| {
                doc.commands
                    .iter()
                    .filter(|c| c.line <= line)
                    .max_by_key(|c| c.line)
                    .map(|c| c.id)
            })
        })
    } else {
        None
    };

    // Reset scroll position when switching tabs, honor block-click jump requests,
    // and clamp strictly to valid content bounds.
    let pending_scroll_cmd = if project.pending_scroll_to_command.is_some() {
        project.pending_scroll_to_command.take()
    } else {
        None
    };
    let tab_changed = sync.last_active_tab != project.active_tab;
    let (total_rows, pitch, extra_h) = active_list_metrics(&project);
    let (scroll_y, viewport_h) = if let Ok((computed, mut scroll_pos)) = q_scroll.single_mut() {
        let vp_h = (computed.size().y * computed.inverse_scale_factor()).max(420.0);
        let max_scroll = compute_max_scroll_y(total_rows, pitch, vp_h, extra_h);
        if let Some(target_cmd_id) = pending_scroll_cmd {
            let target_row = project
                .active_doc()
                .and_then(|doc| match project.script_view_mode {
                    ScriptViewMode::Commands => doc.commands.iter().position(|c| c.id == target_cmd_id),
                    ScriptViewMode::Code => doc
                        .commands
                        .iter()
                        .find(|c| c.id == target_cmd_id)
                        .map(|c| c.line.saturating_sub(1)),
                })
                .unwrap_or(0);
            let target_y = ((target_row as f32) * pitch - vp_h * 0.25).clamp(0.0, max_scroll);
            scroll_pos.y = target_y;
            sync.last_cull_row_count = usize::MAX;
            redraw.write(RequestRedraw);
        } else if tab_changed {
            scroll_pos.y = 0.0;
        } else if scroll_pos.y > max_scroll {
            scroll_pos.y = max_scroll;
        } else if scroll_pos.y < 0.0 {
            scroll_pos.y = 0.0;
        }
        (scroll_pos.y, vp_h)
    } else {
        (0.0, 600.0)
    };
    let (first_visible, last_visible, window_bucket) =
        compute_virtual_window(total_rows, scroll_y, viewport_h, pitch);

    if sync.last_revision == project.revision
        && sync.last_playing_cmd == playing_cmd_id
        && sync.last_window_bucket == window_bucket
    {
        return;
    }
    let Ok(tabs_entity) = q_tabs.single() else {
        return;
    };
    let Ok(body_entity) = q_body.single() else {
        return;
    };
    let need_tabs_rebuild = sync.last_revision != project.revision;
    sync.last_revision = project.revision;
    sync.last_playing_cmd = playing_cmd_id;
    sync.last_window_bucket = window_bucket;
    sync.last_active_tab = project.active_tab.clone();
    sync.last_cull_row_count = usize::MAX;
    redraw.write(RequestRedraw);

    if let Ok(mut icon_text) = q_mode_icon.single_mut() {
        icon_text.0 = String::from(match project.script_view_mode {
            ScriptViewMode::Commands => Icon::Code.unicode(),
            ScriptViewMode::Code => Icon::List.unicode(),
        });
    }

    // 1. Rebuild script tabs strip only when project state actually changed.
    // Keep the active tab always visible when many tabs are open (windowing around active_tab).
    if need_tabs_rebuild {
        commands.entity(tabs_entity).despawn_children();
        let max_visible_tabs = 3usize;
        let total_tabs = project.open_tabs.len();
        let active_idx = project
            .active_tab
            .as_deref()
            .and_then(|a| project.open_tabs.iter().position(|p| p == a))
            .unwrap_or(0);
        let tab_start = if total_tabs <= max_visible_tabs {
            0
        } else if active_idx + 1 >= max_visible_tabs {
            (active_idx + 1 - max_visible_tabs).min(total_tabs - max_visible_tabs)
        } else {
            0
        };
        let tab_end = (tab_start + max_visible_tabs).min(total_tabs);
        let hidden_tabs = total_tabs.saturating_sub(tab_end - tab_start);

        for path in &project.open_tabs[tab_start..tab_end] {
            let is_active = project.active_tab.as_deref() == Some(path.as_str());
            let is_dirty = project.documents.get(path).is_some_and(|d| d.dirty);
            let title = display_script_name(path);
            let bg = if is_active {
                colors::TAB_ACTIVE_BG
            } else {
                colors::TAB_INACTIVE_BG
            };
            let border = if is_active {
                colors::TAB_ACTIVE_BORDER
            } else {
                colors::PANEL_BORDER
            };
            let tab_path = path.clone();
            let close_path = path.clone();
            let show_close = project.open_tabs.len() > 1;

            let tab_entity = commands
                .spawn_scene(bsn! {
                    Node {
                        flex_shrink: 0.0,
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        column_gap: px(5),
                        padding: UiRect::axes(px(7), px(3)),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(4)),
                    }
                    BackgroundColor({bg})
                    BorderColor::all(border)
                    ScriptTabButton { path: {tab_path} }
                    EntityCursor::System(SystemCursorIcon::Pointer)
                    on(on_tab_press)
                    Children [
                        @{icons::icon(
                            if hiraku_ui::is_ui_source_path(path) { Icon::LayoutPanelTop } else { Icon::FileText },
                            11.5,
                            if is_active { colors::GRAPH_NODE_SELECTED_BORDER } else { colors::TEXT_MUTED },
                        )}
                        --
                        Text({title})
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::REGULAR),
                            font_size: size::COMPACT_FONT,
                        }
                        TextColor({if is_active { colors::TEXT_PRIMARY } else { colors::TEXT_MUTED }})
                        TextLayout { linebreak: LineBreak::NoWrap }
                    ]
                })
                .id();

            if is_dirty {
                let dot = commands
                    .spawn_scene(bsn! {
                        Node {
                            width: px(6),
                            height: px(6),
                            border_radius: BorderRadius::all(px(3)),
                        }
                        BackgroundColor({colors::DIRTY_DOT})
                        Pickable::IGNORE
                    })
                    .id();
                commands.entity(tab_entity).add_child(dot);
            }

            if show_close {
                let close_ent = commands
                    .spawn_scene(bsn! {
                        Node {
                            padding: UiRect::horizontal(px(2)),
                        }
                        CloseTabButton { path: {close_path} }
                        EntityCursor::System(SystemCursorIcon::Pointer)
                        on(on_tab_close_press)
                        Children [
                            @{icons::icon(Icon::X, 11.0, colors::TEXT_MUTED)}
                        ]
                    })
                    .id();
                commands.entity(tab_entity).add_child(close_ent);
            }

            commands.entity(tabs_entity).add_child(tab_entity);
        }

        if hidden_tabs > 0 {
            let badge = commands
                .spawn_scene(bsn! {
                    Node {
                        flex_shrink: 0.0,
                        padding: UiRect::axes(px(5), px(2)),
                        border_radius: BorderRadius::all(px(4)),
                    }
                    BackgroundColor({colors::GRAPH_PORT_BG})
                    Pickable::IGNORE
                    Children [
                        Text({format!("+{hidden_tabs}")})
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::MONO),
                            font_size: FontSize::Px(10.0),
                        }
                        TextColor({colors::TEXT_MUTED})
                    ]
                })
                .id();
            commands.entity(tabs_entity).add_child(badge);
        }
    }

    // 2. Rebuild Command List or Raw Code body
    commands.entity(body_entity).despawn_children();
    let Some(doc) = project.active_doc() else {
        let empty = commands
            .spawn_scene(bsn! {
                Text("No script open. Select a node in the Story Graph or click + to create one.")
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                    font_size: size::COMPACT_FONT,
                }
                TextColor({colors::TEXT_MUTED})
            })
            .id();
        commands.entity(body_entity).add_child(empty);
        return;
    };

    if let Some(err) = &doc.parse_error {
        let banner = commands
            .spawn_scene(bsn! {
                Node {
                    width: percent(100),
                    padding: UiRect::all(px(6)),
                    margin: UiRect::bottom(px(6)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(4)),
                }
                BackgroundColor({Color::srgba(0.45, 0.12, 0.12, 0.5)})
                BorderColor::all(colors::ERROR_RED)
                Children [
                    Text({format!("Parse error: {err}")})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::MONO),
                        font_size: FontSize::Px(11.5),
                    }
                    TextColor({colors::ERROR_RED})
                ]
            })
            .id();
        commands.entity(body_entity).add_child(banner);
    }

    match project.script_view_mode {
        ScriptViewMode::Commands => {
            let filter = project.search_query.trim();
            if !filter.is_empty() {
                // Global cross-script search results (mirrors Naninovel Spotlight search).
                let hits = project.search_project(filter, 24);
                let header = commands
                    .spawn_scene(bsn! {
                        Text({format!("Search Results ({})", hits.len())})
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::BOLD),
                            font_size: FontSize::Px(11.0),
                        }
                        TextColor({colors::TEXT_MUTED})
                    })
                    .id();
                commands.entity(body_entity).add_child(header);
                for hit in hits {
                    let loc = match hit.line {
                        Some(l) => format!("{}:{l}", display_script_name(&hit.path)),
                        None => display_script_name(&hit.path),
                    };
                    let preview = truncate_display(&hit.preview, 44);
                    let row = commands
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
                            BorderColor::all(colors::PANEL_BORDER)
                            SearchResultRow {
                                path: {hit.path},
                                command_index: {hit.command_index},
                                line: {hit.line},
                            }
                            EntityCursor::System(SystemCursorIcon::Pointer)
                            on(on_search_hit_press)
                            Children [
                                Text({preview})
                                TextFont {
                                    font: FontSourceTemplate::Handle(fonts::MONO),
                                    font_size: FontSize::Px(11.5),
                                }
                                TextColor({colors::TEXT_PRIMARY})
                                --
                                Text({loc})
                                TextFont {
                                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                                    font_size: FontSize::Px(10.0),
                                }
                                TextColor({colors::TEXT_MUTED})
                            ]
                        })
                        .id();
                    commands.entity(body_entity).add_child(row);
                }
                return;
            }

            // Compute the range of indented child rows owned by the currently selected parent block
            // so their vertical indent guides highlight bright blue (mirroring Naninovel's
            // `_line-inspected-indent-outline`).
            let selected_child_indent: Option<(usize, usize, usize)> =
                project.selected_command.and_then(|sel_id| {
                    let parent_pos = doc.commands.iter().position(|c| c.id == sel_id)?;
                    let parent_indent = doc.commands[parent_pos].indent;
                    let mut end_pos = parent_pos + 1;
                    while end_pos < doc.commands.len()
                        && doc.commands[end_pos].indent > parent_indent
                    {
                        end_pos += 1;
                    }
                    (end_pos > parent_pos + 1).then_some((parent_pos + 1, end_pos, parent_indent + 1))
                });

            let total = doc.commands.len();
            let first_visible = first_visible.min(total);
            let last_visible = last_visible.min(total);

            if first_visible > 0 {
                let top_h = (first_visible as f32) * CMD_ROW_PITCH;
                let spacer = commands
                    .spawn((
                        Node {
                            width: percent(100),
                            height: px(top_h),
                            flex_shrink: 0.0,
                            ..default()
                        },
                        Pickable::IGNORE,
                    ))
                    .id();
                commands.entity(body_entity).add_child(spacer);
            }

            for pos in first_visible..last_visible {
                let item = &doc.commands[pos];
                let selected = project.selected_command == Some(item.id);
                let playing = playing_cmd_id == Some(item.id);
                let highlighted_guide_level = selected_child_indent.and_then(|(s, e, lvl)| {
                    (pos >= s && pos < e).then_some(lvl)
                });
                let row = spawn_command_row(
                    &mut commands,
                    pos,
                    item,
                    selected,
                    playing,
                    project.show_line_numbers,
                    highlighted_guide_level,
                );
                commands.entity(body_entity).add_child(row);
            }

            if last_visible < total {
                let bot_h = ((total - last_visible) as f32) * CMD_ROW_PITCH;
                let spacer = commands
                    .spawn((
                        Node {
                            width: percent(100),
                            height: px(bot_h),
                            flex_shrink: 0.0,
                            ..default()
                        },
                        Pickable::IGNORE,
                    ))
                    .id();
                commands.entity(body_entity).add_child(spacer);
            }

            // Bottom full-width "+ Add Line" bar (mirrors Naninovel's bottom dashed `+` bar).
            let add_bar = commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        height: px(26),
                        margin: UiRect::top(px(6)),
                        justify_content: JustifyContent::Center,
                        align_items: AlignItems::Center,
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(4)),
                    }
                    BackgroundColor({Color::NONE})
                    BorderColor::all(colors::PANEL_BORDER)
                    EntityCursor::System(SystemCursorIcon::Pointer)
                    on(on_bottom_append_press)
                    on(on_bottom_append_over)
                    on(on_bottom_append_out)
                    Children [
                        @{icons::icon(Icon::Plus, 14.0, colors::TEXT_MUTED)}
                    ]
                })
                .id();
            commands.entity(body_entity).add_child(add_bar);
        }
        ScriptViewMode::Code => {
            let all_lines: Vec<&str> = doc.source.lines().collect();
            let total = all_lines.len();
            let first_visible = first_visible.min(total);
            let last_visible = last_visible.min(total);

            if first_visible > 0 {
                let spacer = commands
                    .spawn((
                        Node {
                            width: percent(100),
                            height: px((first_visible as f32) * CODE_ROW_PITCH),
                            flex_shrink: 0.0,
                            ..default()
                        },
                        Pickable::IGNORE,
                    ))
                    .id();
                commands.entity(body_entity).add_child(spacer);
            }

            for idx in first_visible..last_visible {
                let line_num = format!("{:>4}", idx + 1);
                let line_text = all_lines[idx].to_string();
                let row = commands
                    .spawn_scene(bsn! {
                        Node {
                            width: percent(100),
                            height: px(CODE_ROW_HEIGHT),
                            flex_shrink: 0.0,
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            column_gap: px(8),
                            padding: UiRect::horizontal(px(4)),
                            overflow: Overflow::clip(),
                        }
                        Children [
                            Text({line_num})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::MONO),
                                font_size: FontSize::Px(12.0),
                            }
                            TextColor({colors::TEXT_MUTED})
                            --
                            Text({line_text})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::MONO),
                                font_size: FontSize::Px(12.0),
                            }
                            TextColor({colors::TEXT_PRIMARY})
                            TextLayout { linebreak: LineBreak::NoWrap }
                        ]
                    })
                    .id();
                commands.entity(body_entity).add_child(row);
            }

            if last_visible < total {
                let spacer = commands
                    .spawn((
                        Node {
                            width: percent(100),
                            height: px(((total - last_visible) as f32) * CODE_ROW_PITCH),
                            flex_shrink: 0.0,
                            ..default()
                        },
                        Pickable::IGNORE,
                    ))
                    .id();
                commands.entity(body_entity).add_child(spacer);
            }
        }
    }
}

fn spawn_command_row(
    commands: &mut Commands,
    row_position: usize,
    item: &CommandItem,
    selected: bool,
    playing: bool,
    show_line_numbers: bool,
    highlighted_guide_level: Option<usize>,
) -> Entity {
    let accent = command_accent(item.kind);
    let cmd_glyph = icons::command_icon(item.kind);
    let is_comment = item.kind == CommandKind::Comment;
    let text_color = if is_comment {
        colors::TEXT_COMMENT
    } else {
        colors::TEXT_PRIMARY
    };
    let bg = if selected {
        colors::ROW_SELECTED_BG
    } else if playing {
        colors::ROW_PLAYING_BG
    } else {
        Color::NONE
    };
    let border = if playing {
        colors::ROW_PLAYING_BORDER
    } else if selected {
        colors::ROW_SELECTED_BORDER
    } else {
        Color::NONE
    };
    let indent_px = (item.indent as f32) * 16.0;
    let line_str = if playing {
        format!(">{:>2}", item.line)
    } else {
        format!("{:>3}", item.line)
    };
    let summary = truncate_display(&item.summary, 64);

    let row = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                height: px(CMD_ROW_HEIGHT),
                flex_shrink: 0.0,
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(6),
                padding: UiRect {
                    left: px(6.0 + indent_px),
                    right: px(6.0),
                    top: px(2.0),
                    bottom: px(2.0),
                },
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(4)),
            }
            BackgroundColor({bg})
            BorderColor::all(border)
            CommandRowButton {
                row_position: {row_position},
                command_index: {item.id},
                selected: {selected},
                playing: {playing},
            }
            EntityCursor::System(SystemCursorIcon::Pointer)
            on(on_command_row_press)
            on(on_command_row_over)
            on(on_command_row_out)
            Children [
                // Line number gutter (toggleable with Cmd/Ctrl+L)
                Text({line_str})
                Node {
                    display: {if show_line_numbers { Display::Flex } else { Display::None }},
                }
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::MONO),
                    font_size: FontSize::Px(10.5),
                }
                TextColor({if playing { colors::ROW_PLAYING_BORDER } else { colors::TEXT_MUTED }})
                --
                // Colored command type icon badge
                Node {
                    width: px(22),
                    height: px(18),
                    flex_shrink: 0.0,
                    justify_content: JustifyContent::Center,
                    align_items: AlignItems::Center,
                    border_radius: BorderRadius::all(px(3)),
                }
                BackgroundColor({accent.with_alpha(0.16)})
                Children [
                    @{icons::icon(cmd_glyph, 11.5, accent)}
                ]
                --
                // Command summary text
                Node {
                    flex_grow: 1.0,
                    min_width: px(0),
                    overflow: Overflow::clip(),
                }
                Children [
                    Text({summary})
                    TextFont {
                        font: {FontSourceTemplate::Handle((if is_comment { fonts::REGULAR } else { fonts::MONO }).into())},
                        font_size: FontSize::Px(12.0),
                    }
                    TextColor({text_color})
                    TextLayout { linebreak: LineBreak::NoWrap }
                ]
            ]
        })
        .id();

    // Render per-level vertical indent guide lines (highlighting active parent's children in blue,
    // matching Naninovel's `_line-inspected-indent-outline`).
    for level in 1..=item.indent {
        let is_active_branch = highlighted_guide_level == Some(level);
        let guide_x = (level as f32) * 16.0 - 4.0;
        let guide_color = if is_active_branch {
            colors::ROW_SELECTED_BORDER
        } else {
            colors::INDENT_GUIDE
        };
        let guide_width = if is_active_branch { 2.0 } else { 1.0 };
        let guide = commands
            .spawn_scene(bsn! {
                Node {
                    position_type: PositionType::Absolute,
                    left: px(guide_x),
                    top: px(0),
                    bottom: px(0),
                    width: px(guide_width),
                }
                BackgroundColor({guide_color})
                Pickable::IGNORE
            })
            .id();
        commands.entity(row).add_child(guide);
    }

    row
}

fn truncate_display(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}...")
    } else {
        collected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_scripts_render_without_scroll_virtualization_churn() {
        // `b999.hks` (~196 lines) renders all rows at once so scrolling never despawns entities.
        let (first, last, bucket) = compute_virtual_window(220, 2400.0, 600.0, CMD_ROW_PITCH);
        assert_eq!((first, last, bucket), (0, 220, 0));
    }

    #[test]
    fn large_scripts_clamp_scroll_and_keep_window_non_empty() {
        let total = 4138;
        let max_scroll = compute_max_scroll_y(total, CMD_ROW_PITCH, 600.0, 56.0);
        let (first, last, _bucket) = compute_virtual_window(total, max_scroll, 600.0, CMD_ROW_PITCH);
        assert!(last == total);
        assert!(first < last, "bottom of large script must remain visible");
        assert!(last - first >= 20);
    }
}
