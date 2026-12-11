//! Right column: Context-sensitive Inspector built with Bevy 0.20 `bsn!` and `bevy_feathers`.
//!
//! - In Command mode (matching Naninovel's Inspector): displays the selected command's
//!   type banner and structured two-column Feathers form fields (`FeathersTextInput`,
//!   `FeathersCheckbox`, `FeathersButton`) with lossless write-back to `.hks`.
//! - In Project mode: displays script browser, asset catalogs, and `hiraku_engine::authoring`
//!   compiler diagnostics.

use bevy::{
    feathers::{
        constants::{fonts, size},
        controls::{
            ButtonVariant, FeathersCheckbox, FeathersTextInput, FeathersTextInputContainer,
            FeathersToolButton,
        },
        display::caption,
        font_styles::InheritableFont,
    },
    input::mouse::{MouseScrollUnit, MouseWheel},
    input_focus::InputFocus,
    picking::{cursor::EntityCursor, hover::HoverMap},
    prelude::*,
    text::{EditableText, FontSourceTemplate, TextEdit, TextEditChange},
    ui::Checked,
    ui_widgets::{Activate, ValueChange},
    window::{RequestRedraw, SystemCursorIcon},
};

use crate::icons::{self, Icon};
use crate::layout::Tooltip;
use crate::model::{CommandFields, EditorProject, NewCommandPreset};
use crate::theme::{colors, command_accent};
use crate::ui::autocomplete::AutocompleteContext;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InspectorTab {
    #[default]
    Command,
    Project,
}

#[derive(Resource, Default)]
struct InspectorState {
    tab: InspectorTab,
    last_revision: u64,
    last_tab: InspectorTab,
    last_active_script: Option<String>,
    last_selected_command: Option<usize>,
    draft: Option<CommandFields>,
    pending_text_seed: bool,
}

#[derive(Component, Default, Clone, Copy)]
pub struct InspectorScrollArea;

#[derive(Component, Default, Clone, Copy)]
pub struct InspectorBody;

#[derive(Component, Default, Clone, Copy)]
struct InspectorSourcePreview;

#[derive(Component, Clone, Copy, Default, PartialEq, Eq)]
enum FieldBinding {
    #[default]
    TextA,
    TextB,
    TextC,
    TextD,
    BoolFlag,
    BoolFlagB,
    BoolFlagC,
    ModeSelect,
}

#[derive(Component, Clone, Default)]
struct InitialFieldValue(String);

#[derive(Component, Clone, Default)]
struct OpenProjectScriptRow {
    path: String,
}

#[derive(Component, Clone, Default)]
struct QuickPickChip {
    binding: FieldBinding,
    value: String,
}

pub struct InspectorPlugin;

impl Plugin for InspectorPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<InspectorState>().add_systems(
            Update,
            (
                rebuild_inspector_on_change,
                seed_initial_text_inputs,
                handle_inspector_scroll,
            ),
        );
    }
}

pub fn inspector_panel_scene() -> impl Scene {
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
            // Header bar: Inspector title + Command / Project tabs
            Node {
                width: percent(100),
                height: px(32),
                flex_shrink: 0.0,
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::horizontal(px(10)),
                column_gap: px(6),
                border: UiRect::bottom(px(1)),
            }
            BackgroundColor({colors::PANEL_HEADER_BG})
            BorderColor::all(colors::PANEL_BORDER)
            Children [
                Node {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(6),
                }
                Children [
                    @{icons::icon(Icon::SlidersHorizontal, 13.5, colors::TEXT_MUTED)}
                    --
                    Text("Inspector")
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
                    column_gap: px(4),
                }
                Children [
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::Code, 13.5)} },
                        @variant: ButtonVariant::Normal,
                    }
                    Tooltip("Command Inspector")
                    on(on_select_command_tab)
                    --
                    @FeathersToolButton {
                        @caption: bsn! { @{icons::button_icon(Icon::FolderTree, 13.5)} },
                        @variant: ButtonVariant::Plain,
                    }
                    Tooltip("Project Overview & Diagnostics")
                    on(on_select_project_tab)
                ]
            ]
            --
            // Scrollable Inspector content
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
                padding: UiRect::all(px(10)),
            }
            InspectorScrollArea
            ScrollPosition::default()
            Pickable::default()
            Children [
                Node {
                    width: percent(100),
                    flex_shrink: 0.0,
                    display: Display::Flex,
                    flex_direction: FlexDirection::Column,
                    row_gap: px(8),
                }
                InspectorBody
            ]
        ]
    }
}

fn on_select_command_tab(_: On<Activate>, mut state: ResMut<InspectorState>) {
    state.tab = InspectorTab::Command;
}

fn on_select_project_tab(_: On<Activate>, mut state: ResMut<InspectorState>) {
    state.tab = InspectorTab::Project;
}

fn on_field_text_changed(
    change: On<TextEditChange>,
    focus: Res<InputFocus>,
    q_inputs: Query<(&FieldBinding, &EditableText)>,
    mut q_preview: Query<&mut Text, With<InspectorSourcePreview>>,
    mut state: ResMut<InspectorState>,
    mut project: ResMut<EditorProject>,
) {
    // Only commit live auto-save when the user is actively typing in this focused field;
    // ignore programmatic `seed_initial_text_inputs` edits so multi-line or initial text never mutates disk.
    if state.pending_text_seed || focus.get() != Some(change.event_target()) {
        return;
    }
    let Ok((&binding, editable)) = q_inputs.get(change.event_target()) else {
        return;
    };
    let val = editable.value().to_string();
    let Some(draft) = state.draft.as_mut() else {
        return;
    };
    let slot = match (draft, binding) {
        (CommandFields::Comment { text }, FieldBinding::TextA) => text,
        (CommandFields::Dialogue { speaker, .. }, FieldBinding::TextA) => speaker,
        (CommandFields::Dialogue { text, .. }, FieldBinding::TextB) => text,
        (CommandFields::Background { asset, .. }, FieldBinding::TextA) => asset,
        (CommandFields::Background { transition, .. }, FieldBinding::TextB) => transition,
        (CommandFields::Background { duration, .. }, FieldBinding::TextC) => duration,
        (CommandFields::Character { name, .. }, FieldBinding::TextA) => name,
        (CommandFields::Character { pose, .. }, FieldBinding::TextB) => pose,
        (CommandFields::Character { slot, .. }, FieldBinding::TextC) => slot,
        (CommandFields::Character { duration, .. }, FieldBinding::TextD) => duration,
        (CommandFields::Audio { track, .. }, FieldBinding::TextA) => track,
        (CommandFields::Audio { channel, .. }, FieldBinding::TextB) => channel,
        (CommandFields::Audio { volume, .. }, FieldBinding::TextC) => volume,
        (CommandFields::Audio { duration, .. }, FieldBinding::TextD) => duration,
        (CommandFields::AudioStop { channel, .. }, FieldBinding::TextA) => channel,
        (CommandFields::AudioStop { duration, .. }, FieldBinding::TextB) => duration,
        (CommandFields::Choice { prompt }, FieldBinding::TextA) => prompt,
        (CommandFields::ChoiceOption { label, .. }, FieldBinding::TextA) => label,
        (CommandFields::ChoiceOption { enable, .. }, FieldBinding::TextB) => enable,
        (CommandFields::ChoiceOption { params, .. }, FieldBinding::TextC) => params,
        (CommandFields::If { condition, .. }, FieldBinding::TextA) => condition,
        (CommandFields::Wait { duration, .. }, FieldBinding::TextA) => duration,
        (CommandFields::Navigate { target, .. }, FieldBinding::TextA) => target,
        (CommandFields::Navigate { reset, .. }, FieldBinding::TextB) => reset,
        (CommandFields::Variable { name, .. }, FieldBinding::TextA) => name,
        (CommandFields::Variable { expr, .. }, FieldBinding::TextB) => expr,
        (CommandFields::Assign { target, .. }, FieldBinding::TextA) => target,
        (CommandFields::Assign { expr, .. }, FieldBinding::TextB) => expr,
        (CommandFields::Raw { code }, FieldBinding::TextA) => code,
        _ => return,
    };
    if *slot == val {
        return;
    }
    *slot = val;
    if let Some(updated) = state.draft.clone()
        && project.apply_inspector_edit_and_save(updated)
    {
        // Keep focus & cursor inside the active FeathersTextInput without rebuilding InspectorBody.
        state.last_revision = project.revision;
        if let Ok(mut preview) = q_preview.single_mut()
            && let Some(item) = project.selected_command_item()
        {
            preview.0 = truncate_multiline(&item.raw_source, 8, 480);
        }
    }
}

fn on_field_bool_changed(
    change: On<ValueChange<bool>>,
    q_checks: Query<&FieldBinding>,
    mut q_preview: Query<&mut Text, With<InspectorSourcePreview>>,
    mut state: ResMut<InspectorState>,
    mut project: ResMut<EditorProject>,
    mut commands: Commands,
) {
    let Ok(&binding) = q_checks.get(change.source) else {
        return;
    };
    if !matches!(
        binding,
        FieldBinding::BoolFlag | FieldBinding::BoolFlagB | FieldBinding::BoolFlagC
    ) {
        return;
    }
    if change.value {
        commands.entity(change.source).insert(Checked);
    } else {
        commands.entity(change.source).remove::<Checked>();
    }
    let Some(draft) = state.draft.as_mut() else {
        return;
    };
    let flag = match (draft, binding) {
        (CommandFields::Background { awaited, .. }, FieldBinding::BoolFlag) => awaited,
        (CommandFields::Character { awaited, .. }, FieldBinding::BoolFlag) => awaited,
        (CommandFields::Audio { awaited, .. }, FieldBinding::BoolFlag) => awaited,
        (CommandFields::AudioStop { awaited, .. }, FieldBinding::BoolFlag) => awaited,
        (CommandFields::Wait { unscaled, .. }, FieldBinding::BoolFlag) => unscaled,
        (CommandFields::Wait { interruptible, .. }, FieldBinding::BoolFlagB) => interruptible,
        (CommandFields::Wait { awaited, .. }, FieldBinding::BoolFlagC) => awaited,
        (CommandFields::Navigate { is_call, .. }, FieldBinding::BoolFlag) => is_call,
        (CommandFields::Variable { mutable, .. }, FieldBinding::BoolFlag) => mutable,
        _ => return,
    };
    if *flag == change.value {
        return;
    }
    *flag = change.value;
    if let Some(updated) = state.draft.clone()
        && project.apply_inspector_edit_and_save(updated)
    {
        state.last_revision = project.revision;
        if let Ok(mut preview) = q_preview.single_mut()
            && let Some(item) = project.selected_command_item()
        {
            preview.0 = truncate_multiline(&item.raw_source, 8, 480);
        }
    }
}

fn on_add_choice_option_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.add_option_to_selected_choice();
}

fn on_add_option_dialogue_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.insert_command_inside_selected_block(NewCommandPreset::Dialogue);
}

fn on_add_option_goto_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.insert_command_inside_selected_block(NewCommandPreset::Navigate);
}

fn on_add_else_branch_clicked(_: On<Activate>, mut project: ResMut<EditorProject>) {
    project.add_else_to_selected_if();
}

fn on_project_script_press(
    mut press: On<PointerPress>,
    rows: Query<&OpenProjectScriptRow>,
    mut project: ResMut<EditorProject>,
    mut state: ResMut<InspectorState>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    if let Ok(row) = rows.get(press.event_target()) {
        project.open_script(&row.path);
        state.tab = InspectorTab::Command;
        press.propagate(false);
    }
}

fn on_quick_pick_chip_press(
    mut press: On<PointerPress>,
    chips: Query<&QuickPickChip>,
    mut state: ResMut<InspectorState>,
    mut project: ResMut<EditorProject>,
) {
    if press.button != PointerButton::Primary {
        return;
    }
    let Ok(chip) = chips.get(press.event_target()) else {
        return;
    };
    let Some(draft) = state.draft.as_mut() else {
        return;
    };
    let text = chip.value.clone();
    match (draft, chip.binding) {
        (CommandFields::Background { asset, .. }, FieldBinding::TextA) => *asset = text,
        (CommandFields::Character { name, .. }, FieldBinding::TextA) => *name = text,
        (CommandFields::Character { visibility, .. }, FieldBinding::ModeSelect) => {
            *visibility = text;
        }
        (CommandFields::Audio { kind, duration, .. }, FieldBinding::ModeSelect) => {
            if text == "voice" {
                duration.clear();
            }
            *kind = text;
        }
        (CommandFields::Audio { track, .. }, FieldBinding::TextA) => *track = text,
        (CommandFields::AudioStop { is_bgm, channel, .. }, FieldBinding::ModeSelect) => {
            *is_bgm = text == "bgm";
            if !*is_bgm && channel.trim().is_empty() {
                *channel = "se1".to_string();
            }
        }
        (CommandFields::Navigate { target, .. }, FieldBinding::TextA) => *target = text,
        _ => return,
    }
    if let Some(updated) = state.draft.clone() {
        project.apply_inspector_edit_and_save(updated);
    }
    press.propagate(false);
}

fn handle_inspector_scroll(
    hover_map: Res<HoverMap>,
    mut wheel: MessageReader<MouseWheel>,
    parents: Query<&ChildOf>,
    mut scroll_areas: Query<
        (Entity, &ComputedNode, &mut ScrollPosition),
        With<InspectorScrollArea>,
    >,
    q_body: Query<&ComputedNode, (With<InspectorBody>, Without<InspectorScrollArea>)>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let Ok((scroll_entity, scroll_computed, mut scroll_pos)) = scroll_areas.single_mut() else {
        return;
    };
    let mut delta_y = 0.0f32;
    for ev in wheel.read() {
        delta_y += match ev.unit {
            MouseScrollUnit::Line => ev.y * 28.0,
            MouseScrollUnit::Pixel => ev.y,
        };
    }
    if delta_y.abs() < f32::EPSILON {
        return;
    }
    let hovered = hover_map.values().any(|map| {
        map.keys().any(|&ent| {
            ent == scroll_entity
                || parents
                    .iter_ancestors(ent)
                    .any(|anc| anc == scroll_entity)
        })
    });
    if hovered {
        let viewport_h = (scroll_computed.size().y * scroll_computed.inverse_scale_factor() - 20.0)
            .max(1.0);
        let content_h = q_body
            .single()
            .ok()
            .map(|b| b.size().y * b.inverse_scale_factor())
            .unwrap_or(0.0);
        let max_scroll = (content_h - viewport_h).max(0.0);
        let next_y = (scroll_pos.y - delta_y).clamp(0.0, max_scroll);
        if (next_y - scroll_pos.y).abs() > 0.01 {
            scroll_pos.y = next_y;
            redraw.write(RequestRedraw);
        }
    }
}

fn seed_initial_text_inputs(
    mut state: ResMut<InspectorState>,
    mut q_inputs: Query<(Entity, &InitialFieldValue, &mut EditableText)>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut commands: Commands,
) {
    if !state.pending_text_seed {
        return;
    }
    let mut seeded_any = false;
    for (ent, init, mut editable) in &mut q_inputs {
        editable.queue_edit(TextEdit::SelectAll);
        editable.queue_edit(TextEdit::Insert(init.0.clone().into()));
        commands.entity(ent).remove::<InitialFieldValue>();
        seeded_any = true;
    }
    if seeded_any {
        state.pending_text_seed = false;
        redraw.write(RequestRedraw);
    }
}

fn rebuild_inspector_on_change(
    project: Res<EditorProject>,
    mut state: ResMut<InspectorState>,
    mut q_scroll: Query<&mut ScrollPosition, With<InspectorScrollArea>>,
    q_body: Query<Entity, With<InspectorBody>>,
    mut redraw: MessageWriter<RequestRedraw>,
    mut commands: Commands,
) {
    if state.last_revision == project.revision && state.last_tab == state.tab {
        return;
    }
    let Ok(body_entity) = q_body.single() else {
        return;
    };
    let should_reset_scroll = state.last_tab != state.tab
        || state.last_active_script != project.active_tab
        || state.last_selected_command != project.selected_command;
    if should_reset_scroll
        && let Ok(mut scroll_pos) = q_scroll.single_mut()
    {
        scroll_pos.y = 0.0;
    }
    state.last_revision = project.revision;
    state.last_tab = state.tab;
    state.last_active_script = project.active_tab.clone();
    state.last_selected_command = project.selected_command;
    redraw.write(RequestRedraw);

    commands.entity(body_entity).despawn_children();

    match state.tab {
        InspectorTab::Command => {
            let Some(item) = project.selected_command_item() else {
                state.draft = None;
                let msg = commands
                    .spawn_scene(bsn! {
                        Text("Select a command in the left Command List to inspect and edit its parameters.")
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::REGULAR),
                            font_size: size::COMPACT_FONT,
                        }
                        TextColor({colors::TEXT_MUTED})
                    })
                    .id();
                commands.entity(body_entity).add_child(msg);
                return;
            };

            state.draft = Some(item.fields.clone());
            state.pending_text_seed = true;

            let accent = command_accent(item.kind);
            let cmd_glyph = icons::command_icon(item.kind);
            let title = item.kind.label().to_string();
            let loc = format!("Line {}", item.line);

            // Command type header banner (mirrors Naninovel's Command Line header)
            let header = commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        display: Display::Flex,
                        flex_direction: FlexDirection::Row,
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::SpaceBetween,
                        padding: UiRect::axes(px(8), px(6)),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(5)),
                    }
                    BackgroundColor({colors::PANEL_HEADER_BG})
                    BorderColor::all(colors::PANEL_BORDER)
                    Children [
                        Node {
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            column_gap: px(8),
                        }
                        Children [
                            Node {
                                width: px(24),
                                height: px(20),
                                justify_content: JustifyContent::Center,
                                align_items: AlignItems::Center,
                                border_radius: BorderRadius::all(px(4)),
                            }
                            BackgroundColor({accent.with_alpha(0.18)})
                            Children [
                                @{icons::icon(cmd_glyph, 12.5, accent)}
                            ]
                            --
                            Text({title})
                            TextFont {
                                font: FontSourceTemplate::Handle(fonts::BOLD),
                                font_size: FontSize::Px(13.0),
                            }
                            TextColor({colors::TEXT_PRIMARY})
                        ]
                        --
                        Text({loc})
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::MONO),
                            font_size: FontSize::Px(11.0),
                        }
                        TextColor({colors::TEXT_MUTED})
                    ]
                })
                .id();
            commands.entity(body_entity).add_child(header);

            // Structured form rows
            match &item.fields {
                CommandFields::Comment { text } => {
                    spawn_text_field(&mut commands, body_entity, "Comment", FieldBinding::TextA, text);
                }
                CommandFields::Dialogue { speaker, text } => {
                    spawn_text_field(&mut commands, body_entity, "Speaker", FieldBinding::TextA, speaker);
                    spawn_text_field(&mut commands, body_entity, "Text", FieldBinding::TextB, text);
                }
                CommandFields::Background {
                    asset,
                    transition,
                    duration,
                    awaited,
                } => {
                    spawn_text_field(&mut commands, body_entity, "Asset ID", FieldBinding::TextA, asset);
                    let tex_ids: Vec<String> = project
                        .assets
                        .textures
                        .iter()
                        .map(|p| normalize_texture_id(p))
                        .collect();
                    spawn_quick_pick_chips(
                        &mut commands,
                        body_entity,
                        FieldBinding::TextA,
                        &tex_ids,
                        asset,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Transition",
                        FieldBinding::TextB,
                        transition,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Duration",
                        FieldBinding::TextC,
                        duration,
                    );
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Await (.await())",
                        FieldBinding::BoolFlag,
                        *awaited,
                    );
                }
                CommandFields::Character {
                    name,
                    pose,
                    slot,
                    visibility,
                    duration,
                    awaited,
                } => {
                    spawn_text_field(&mut commands, body_entity, "Character", FieldBinding::TextA, name);
                    let char_ids: Vec<String> = project
                        .assets
                        .characters
                        .iter()
                        .map(|p| normalize_character_id(p))
                        .collect();
                    spawn_quick_pick_chips(
                        &mut commands,
                        body_entity,
                        FieldBinding::TextA,
                        &char_ids,
                        name,
                    );
                    spawn_mode_chips(
                        &mut commands,
                        body_entity,
                        "Visibility",
                        &[("", "Keep"), ("show", "Show"), ("hide", "Hide")],
                        visibility,
                    );
                    spawn_text_field(&mut commands, body_entity, "Pose", FieldBinding::TextB, pose);
                    spawn_text_field(&mut commands, body_entity, "Position", FieldBinding::TextC, slot);
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Duration",
                        FieldBinding::TextD,
                        duration,
                    );
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Await (.await())",
                        FieldBinding::BoolFlag,
                        *awaited,
                    );
                }
                CommandFields::Audio {
                    kind,
                    track,
                    channel,
                    volume,
                    duration,
                    awaited,
                } => {
                    spawn_mode_chips(
                        &mut commands,
                        body_entity,
                        "Kind",
                        &[("bgm", "BGM"), ("sfx", "SFX"), ("voice", "Voice")],
                        kind,
                    );
                    spawn_text_field(&mut commands, body_entity, "Track ID", FieldBinding::TextA, track);
                    let audio_ids: Vec<String> = project
                        .assets
                        .audio
                        .iter()
                        .map(|p| normalize_audio_id(p))
                        .collect();
                    spawn_quick_pick_chips(
                        &mut commands,
                        body_entity,
                        FieldBinding::TextA,
                        &audio_ids,
                        track,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Channel",
                        FieldBinding::TextB,
                        channel,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Volume",
                        FieldBinding::TextC,
                        volume,
                    );
                    if kind != "voice" {
                        spawn_text_field(
                            &mut commands,
                            body_entity,
                            "Fade Time",
                            FieldBinding::TextD,
                            duration,
                        );
                    }
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Await (.await())",
                        FieldBinding::BoolFlag,
                        *awaited,
                    );
                }
                CommandFields::AudioStop {
                    is_bgm,
                    channel,
                    duration,
                    awaited,
                } => {
                    spawn_mode_chips(
                        &mut commands,
                        body_entity,
                        "Target",
                        &[("bgm", "BGM (.bgm)"), ("named", "Named (.named)")],
                        if *is_bgm { "bgm" } else { "named" },
                    );
                    if !*is_bgm {
                        spawn_text_field(
                            &mut commands,
                            body_entity,
                            "Channel",
                            FieldBinding::TextA,
                            channel,
                        );
                    }
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Fade Time",
                        FieldBinding::TextB,
                        duration,
                    );
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Await (.await())",
                        FieldBinding::BoolFlag,
                        *awaited,
                    );
                }
                CommandFields::Choice { prompt } => {
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Prompt",
                        FieldBinding::TextA,
                        prompt,
                    );
                    let action_row = commands
                        .spawn_scene(bsn! {
                            Node {
                                width: percent(100),
                                display: Display::Flex,
                                flex_direction: FlexDirection::Row,
                                align_items: AlignItems::Center,
                                column_gap: px(6),
                                padding: UiRect::left(px(100)),
                            }
                            Children [
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::Plus, 13.5)} },
                                    @variant: ButtonVariant::Primary,
                                }
                                Tooltip("Add Choice Option")
                                on(on_add_choice_option_clicked)
                            ]
                        })
                        .id();
                    commands.entity(body_entity).add_child(action_row);
                }
                CommandFields::ChoiceOption {
                    label,
                    enable,
                    params,
                } => {
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Summary",
                        FieldBinding::TextA,
                        label,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Enable When",
                        FieldBinding::TextB,
                        enable,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "UI Params",
                        FieldBinding::TextC,
                        params,
                    );
                    let action_row = commands
                        .spawn_scene(bsn! {
                            Node {
                                width: percent(100),
                                display: Display::Flex,
                                flex_direction: FlexDirection::Row,
                                align_items: AlignItems::Center,
                                column_gap: px(6),
                                padding: UiRect::left(px(100)),
                            }
                            Children [
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::Plus, 13.0)} },
                                    @variant: ButtonVariant::Normal,
                                }
                                Tooltip("Add Sibling Option")
                                on(on_add_choice_option_clicked)
                                --
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::MessageSquare, 13.0)} },
                                    @variant: ButtonVariant::Normal,
                                }
                                Tooltip("Add Dialogue Inside Option")
                                on(on_add_option_dialogue_clicked)
                                --
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::ArrowRight, 13.0)} },
                                    @variant: ButtonVariant::Normal,
                                }
                                Tooltip("Add Goto Inside Option")
                                on(on_add_option_goto_clicked)
                            ]
                        })
                        .id();
                    commands.entity(body_entity).add_child(action_row);
                }
                CommandFields::If {
                    condition,
                    has_else,
                    ..
                } => {
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Condition",
                        FieldBinding::TextA,
                        condition,
                    );
                    let action_row = commands
                        .spawn_scene(bsn! {
                            Node {
                                width: percent(100),
                                display: Display::Flex,
                                flex_direction: FlexDirection::Row,
                                align_items: AlignItems::Center,
                                column_gap: px(6),
                                padding: UiRect::left(px(100)),
                            }
                            Children [
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::MessageSquare, 13.0)} },
                                    @variant: ButtonVariant::Normal,
                                }
                                Tooltip("Add Dialogue Inside Branch")
                                on(on_add_option_dialogue_clicked)
                                --
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::ArrowRight, 13.0)} },
                                    @variant: ButtonVariant::Normal,
                                }
                                Tooltip("Add Goto Inside Branch")
                                on(on_add_option_goto_clicked)
                            ]
                        })
                        .id();
                    if !*has_else {
                        let else_btn = commands
                            .spawn_scene(bsn! {
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::GitFork, 13.0)} },
                                    @variant: ButtonVariant::Primary,
                                }
                                Tooltip("Add Else Branch")
                                on(on_add_else_branch_clicked)
                            })
                            .id();
                        commands.entity(action_row).add_child(else_btn);
                    }
                    commands.entity(body_entity).add_child(action_row);
                }
                CommandFields::Else => {
                    let action_row = commands
                        .spawn_scene(bsn! {
                            Node {
                                width: percent(100),
                                display: Display::Flex,
                                flex_direction: FlexDirection::Row,
                                align_items: AlignItems::Center,
                                column_gap: px(6),
                                padding: UiRect::left(px(100)),
                            }
                            Children [
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::MessageSquare, 13.0)} },
                                    @variant: ButtonVariant::Normal,
                                }
                                Tooltip("Add Dialogue Inside Else")
                                on(on_add_option_dialogue_clicked)
                                --
                                @FeathersToolButton {
                                    @caption: bsn! { @{icons::button_icon(Icon::ArrowRight, 13.0)} },
                                    @variant: ButtonVariant::Normal,
                                }
                                Tooltip("Add Goto Inside Else")
                                on(on_add_option_goto_clicked)
                            ]
                        })
                        .id();
                    commands.entity(body_entity).add_child(action_row);
                }
                CommandFields::Wait {
                    duration,
                    unscaled,
                    interruptible,
                    awaited,
                } => {
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Duration",
                        FieldBinding::TextA,
                        duration,
                    );
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Unscaled (.unscaled())",
                        FieldBinding::BoolFlag,
                        *unscaled,
                    );
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Interruptible (.interruptible())",
                        FieldBinding::BoolFlagB,
                        *interruptible,
                    );
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Await (.await())",
                        FieldBinding::BoolFlagC,
                        *awaited,
                    );
                }
                CommandFields::Navigate {
                    is_call,
                    target,
                    reset,
                } => {
                    spawn_bool_field(
                        &mut commands,
                        body_entity,
                        "Call (Gosub)",
                        FieldBinding::BoolFlag,
                        *is_call,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Target Path",
                        FieldBinding::TextA,
                        target,
                    );
                    let story_scripts: Vec<String> = project
                        .documents
                        .keys()
                        .filter(|p| !hiraku_ui::is_ui_source_path(p))
                        .cloned()
                        .collect();
                    spawn_quick_pick_chips(
                        &mut commands,
                        body_entity,
                        FieldBinding::TextA,
                        &story_scripts,
                        target,
                    );
                    spawn_text_field(
                        &mut commands,
                        body_entity,
                        "Options",
                        FieldBinding::TextB,
                        reset,
                    );
                }
                CommandFields::Variable {
                    mutable,
                    name,
                    expr,
                } => {
                    if expr.contains('\n') {
                        spawn_multiline_readonly_notice(
                            &mut commands,
                            body_entity,
                            "Multi-line block expression — switch to Code view to edit directly.",
                        );
                    } else {
                        spawn_bool_field(
                            &mut commands,
                            body_entity,
                            "Mutable (var)",
                            FieldBinding::BoolFlag,
                            *mutable,
                        );
                        spawn_text_field(&mut commands, body_entity, "Identifier", FieldBinding::TextA, name);
                        spawn_text_field(
                            &mut commands,
                            body_entity,
                            "Expression",
                            FieldBinding::TextB,
                            expr,
                        );
                    }
                }
                CommandFields::Assign { target, expr } => {
                    if expr.contains('\n') {
                        spawn_multiline_readonly_notice(
                            &mut commands,
                            body_entity,
                            "Multi-line assignment — switch to Code view to edit directly.",
                        );
                    } else {
                        spawn_text_field(
                            &mut commands,
                            body_entity,
                            "Target",
                            FieldBinding::TextA,
                            target,
                        );
                        spawn_text_field(
                            &mut commands,
                            body_entity,
                            "Value",
                            FieldBinding::TextB,
                            expr,
                        );
                    }
                }
                CommandFields::Raw { code } => {
                    if code.contains('\n') {
                        spawn_multiline_readonly_notice(
                            &mut commands,
                            body_entity,
                            "Multi-line HKS block — edit its nested statements below or switch to Code view.",
                        );
                    } else {
                        spawn_text_field(
                            &mut commands,
                            body_entity,
                            "HKS Source",
                            FieldBinding::TextA,
                            code,
                        );
                    }
                }
            }

            // Raw HKS preview box (auto-updated live as parameters change, clipped cleanly)
            let raw_preview = truncate_multiline(&item.raw_source, 8, 480);
            let preview_box = commands
                .spawn_scene(bsn! {
                    Node {
                        width: percent(100),
                        min_width: px(0),
                        display: Display::Flex,
                        flex_direction: FlexDirection::Column,
                        row_gap: px(4),
                        padding: UiRect::all(px(8)),
                        margin: UiRect::top(px(6)),
                        border: UiRect::all(px(1)),
                        border_radius: BorderRadius::all(px(4)),
                        overflow: Overflow::clip(),
                    }
                    BackgroundColor({colors::GRAPH_BG})
                    BorderColor::all(colors::PANEL_BORDER)
                    Children [
                        Text("Source Preview")
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::REGULAR),
                            font_size: FontSize::Px(11.0),
                        }
                        TextColor({colors::TEXT_MUTED})
                        --
                        Text({raw_preview})
                        InspectorSourcePreview
                        TextFont {
                            font: FontSourceTemplate::Handle(fonts::MONO),
                            font_size: FontSize::Px(11.0),
                        }
                        TextColor({colors::TEXT_PRIMARY})
                        TextLayout { linebreak: LineBreak::AnyCharacter }
                    ]
                })
                .id();
            commands.entity(body_entity).add_child(preview_box);

            // Active script Mutations & Navigation context summary (mirrors Naninovel Script Inspector)
            spawn_script_context_summary(&mut commands, body_entity, &project);
        }
        InspectorTab::Project => {
            spawn_project_overview(&mut commands, body_entity, &project);
        }
    }
}

fn infer_autocomplete_context(label: &str) -> Option<AutocompleteContext> {
    match label {
        "Text" | "Prompt" | "Summary" => Some(AutocompleteContext::RichText),
        "Speaker" => Some(AutocompleteContext::Speaker),
        "Asset ID" => Some(AutocompleteContext::Background),
        "Character" => Some(AutocompleteContext::Character),
        "Track ID" => Some(AutocompleteContext::Audio),
        "Target Path" => Some(AutocompleteContext::ScriptTarget),
        "Condition" | "Expression" | "Value" | "Target" | "HKS Source" | "Enable When" => {
            Some(AutocompleteContext::HksCode)
        }
        _ => None,
    }
}

fn spawn_text_field(
    commands: &mut Commands,
    parent: Entity,
    label: &str,
    binding: FieldBinding,
    initial: &str,
) {
    let label_str = label.to_string();
    let init_val = initial.to_string();
    let ac_ctx = infer_autocomplete_context(label);
    let assigned = !initial.trim().is_empty();
    let label_color = if assigned {
        colors::TEXT_PRIMARY
    } else {
        colors::FIELD_UNASSIGNED_TEXT
    };
    let box_border = if assigned {
        colors::FIELD_ASSIGNED_BORDER
    } else {
        colors::FIELD_UNASSIGNED_BORDER
    };
    let input_entity = commands
        .spawn_scene(bsn! {
            @FeathersTextInput
            binding
            InitialFieldValue({init_val})
            InheritableFont {
                font: fonts::MONO,
                font_size: size::COMPACT_FONT,
            }
            on(on_field_text_changed)
        })
        .id();
    if let Some(ctx) = ac_ctx {
        commands.entity(input_entity).insert(ctx);
    }
    let container_entity = commands
        .spawn_scene(bsn! {
            @FeathersTextInputContainer
            Node {
                flex_grow: 1.0,
                min_width: px(0),
                min_height: px(25),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(4)),
            }
            BorderColor::all(box_border)
        })
        .id();
    commands.entity(container_entity).add_child(input_entity);

    let row = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(8),
            }
            Children [
                Node {
                    width: px(92),
                    flex_shrink: 0.0,
                    overflow: Overflow::clip(),
                }
                Children [
                    Text({label_str})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::REGULAR),
                        font_size: FontSize::Px(11.5),
                    }
                    TextColor({label_color})
                ]
            ]
        })
        .id();
    commands.entity(row).add_child(container_entity);
    commands.entity(parent).add_child(row);
}

fn spawn_quick_pick_chips(
    commands: &mut Commands,
    parent: Entity,
    binding: FieldBinding,
    candidates: &[String],
    current: &str,
) {
    if candidates.is_empty() {
        return;
    }
    let container = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(4),
                row_gap: px(4),
                padding: UiRect::left(px(100)),
            }
        })
        .id();
    for item in candidates.iter().take(6) {
        let active = item == current;
        let label = item
            .rsplit('/')
            .next()
            .unwrap_or(item)
            .to_string();
        let val = item.clone();
        let chip = commands
            .spawn_scene(bsn! {
                Node {
                    padding: UiRect::axes(px(6), px(2)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(3)),
                }
                BackgroundColor({if active { colors::ROW_SELECTED_BG } else { colors::GRAPH_PORT_BG }})
                BorderColor::all(if active { colors::ROW_SELECTED_BORDER } else { colors::PANEL_BORDER })
                QuickPickChip {
                    binding: {binding},
                    value: {val},
                }
                EntityCursor::System(SystemCursorIcon::Pointer)
                on(on_quick_pick_chip_press)
                Children [
                    Text({label})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::MONO),
                        font_size: FontSize::Px(10.0),
                    }
                    TextColor({if active { colors::TEXT_PRIMARY } else { colors::TEXT_MUTED }})
                ]
            })
            .id();
        commands.entity(container).add_child(chip);
    }
    commands.entity(parent).add_child(container);
}

fn spawn_script_context_summary(
    commands: &mut Commands,
    parent: Entity,
    project: &EditorProject,
) {
    let Some(active_path) = project.active_tab.as_deref() else {
        return;
    };
    let Some(doc) = project.documents.get(active_path) else {
        return;
    };
    let mutations: Vec<String> = doc
        .commands
        .iter()
        .filter_map(|c| match &c.fields {
            CommandFields::Variable { name, expr, .. } if !name.is_empty() => {
                let short_expr = truncate_single_line(expr, 28);
                Some(format!("{name} = {short_expr}"))
            }
            CommandFields::Assign { target, expr } if !target.is_empty() => {
                let short_expr = truncate_single_line(expr, 28);
                Some(format!("{target} = {short_expr}"))
            }
            _ => None,
        })
        .take(5)
        .collect();
    let incoming: Vec<String> = project
        .graph
        .nodes
        .iter()
        .flat_map(|n| n.outgoing_ports.iter())
        .filter(|p| p.target_script == active_path)
        .map(|p| p.source_script.clone())
        .take(5)
        .collect();
    let outgoing: Vec<String> = project
        .graph
        .nodes
        .iter()
        .flat_map(|n| n.outgoing_ports.iter())
        .filter(|p| p.source_script == active_path)
        .map(|p| {
            if p.is_call {
                format!("call {}", p.target_label)
            } else {
                format!("goto {}", p.target_label)
            }
        })
        .take(5)
        .collect();

    if mutations.is_empty() && incoming.is_empty() && outgoing.is_empty() {
        return;
    }

    let mut lines = Vec::new();
    if !mutations.is_empty() {
        lines.push(format!("Mutations:\n  {}", mutations.join("\n  ")));
    }
    if !incoming.is_empty() {
        lines.push(format!("From: {}", incoming.join(", ")));
    }
    if !outgoing.is_empty() {
        lines.push(format!("To: {}", outgoing.join(", ")));
    }
    let summary_text = lines.join("\n");

    let card = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                min_width: px(0),
                display: Display::Flex,
                flex_direction: FlexDirection::Column,
                row_gap: px(4),
                padding: UiRect::all(px(8)),
                margin: UiRect::top(px(4)),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(4)),
                overflow: Overflow::clip(),
            }
            BackgroundColor({colors::GRAPH_BG})
            BorderColor::all(colors::PANEL_BORDER)
            Children [
                Text("Script Navigation & Mutations")
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                    font_size: FontSize::Px(11.0),
                }
                TextColor({colors::TEXT_MUTED})
                --
                Text({summary_text})
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::MONO),
                    font_size: FontSize::Px(10.5),
                }
                TextColor({colors::TEXT_PRIMARY})
                TextLayout { linebreak: LineBreak::AnyCharacter }
            ]
        })
        .id();
    commands.entity(parent).add_child(card);
}

fn spawn_multiline_readonly_notice(commands: &mut Commands, parent: Entity, msg: &str) {
    let note = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                padding: UiRect::all(px(8)),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(4)),
            }
            BackgroundColor({colors::GRAPH_PORT_BG})
            BorderColor::all(colors::PANEL_BORDER)
            Children [
                Text({msg.to_string()})
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                    font_size: FontSize::Px(11.0),
                }
                TextColor({colors::TEXT_MUTED})
            ]
        })
        .id();
    commands.entity(parent).add_child(note);
}

fn truncate_single_line(s: &str, max_chars: usize) -> String {
    let first = s.lines().next().unwrap_or("").trim();
    let has_more_lines = s.contains('\n');
    let mut chars = first.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() || has_more_lines {
        format!("{prefix}...")
    } else {
        prefix
    }
}

fn truncate_multiline(s: &str, max_lines: usize, max_chars: usize) -> String {
    let mut out = String::new();
    let mut truncated = false;
    for (i, line) in s.lines().enumerate() {
        if i >= max_lines {
            truncated = true;
            break;
        }
        if i > 0 {
            out.push('\n');
        }
        for ch in line.chars() {
            if out.chars().count() >= max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
        }
        if truncated {
            break;
        }
    }
    if truncated {
        out.push_str("\n...");
    }
    out
}

fn spawn_mode_chips(
    commands: &mut Commands,
    parent: Entity,
    label: &str,
    options: &[(&str, &str)],
    current: &str,
) {
    let label_str = label.to_string();
    let row = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                column_gap: px(8),
            }
            Children [
                Node {
                    width: px(92),
                    flex_shrink: 0.0,
                    overflow: Overflow::clip(),
                }
                Children [
                    Text({label_str})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::REGULAR),
                        font_size: FontSize::Px(11.5),
                    }
                    TextColor({colors::TEXT_PRIMARY})
                ]
            ]
        })
        .id();
    let chips = commands
        .spawn_scene(bsn! {
            Node {
                flex_grow: 1.0,
                min_width: px(0),
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                flex_wrap: FlexWrap::Wrap,
                column_gap: px(4),
                row_gap: px(4),
            }
        })
        .id();
    for &(val, display_lbl) in options {
        let active = val == current;
        let chip = commands
            .spawn_scene(bsn! {
                Node {
                    padding: UiRect::axes(px(8), px(3)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(4)),
                }
                BackgroundColor({if active { colors::ROW_SELECTED_BG } else { colors::GRAPH_PORT_BG }})
                BorderColor::all(if active { colors::ROW_SELECTED_BORDER } else { colors::PANEL_BORDER })
                QuickPickChip {
                    binding: FieldBinding::ModeSelect,
                    value: {val.to_string()},
                }
                EntityCursor::System(SystemCursorIcon::Pointer)
                on(on_quick_pick_chip_press)
                Children [
                    Text({display_lbl.to_string()})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::REGULAR),
                        font_size: FontSize::Px(11.0),
                    }
                    TextColor({if active { colors::TEXT_PRIMARY } else { colors::TEXT_MUTED }})
                    Pickable::IGNORE
                ]
            })
            .id();
        commands.entity(chips).add_child(chip);
    }
    commands.entity(row).add_child(chips);
    commands.entity(parent).add_child(row);
}

fn normalize_texture_id(rel_path: &str) -> String {
    let s = rel_path.strip_prefix("textures/").unwrap_or(rel_path);
    s.strip_suffix(".texture.hson").unwrap_or(s).to_string()
}

fn normalize_character_id(rel_path: &str) -> String {
    let s = rel_path.strip_prefix("characters/").unwrap_or(rel_path);
    s.strip_suffix(".char.hson").unwrap_or(s).to_string()
}

fn normalize_audio_id(rel_path: &str) -> String {
    for ext in [".ogg", ".wav", ".flac", ".mp3"] {
        if let Some(stripped) = rel_path.strip_suffix(ext) {
            return stripped.to_string();
        }
    }
    rel_path.to_string()
}

fn spawn_bool_field(
    commands: &mut Commands,
    parent: Entity,
    label: &str,
    binding: FieldBinding,
    checked: bool,
) {
    let label_str = label.to_string();
    let row = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                display: Display::Flex,
                flex_direction: FlexDirection::Row,
                align_items: AlignItems::Center,
                padding: UiRect::vertical(px(2)),
            }
            Children [
                @FeathersCheckbox {
                    @caption: bsn! { @caption({label_str}) },
                }
                binding
                on(on_field_bool_changed)
            ]
        })
        .id();
    // Apply initial `Checked` state on the checkbox child.
    if checked {
        commands.queue(move |world: &mut World| {
            let checkbox_ent = world
                .get::<Children>(row)
                .and_then(|children| children.first().copied());
            if let Some(ent) = checkbox_ent {
                world.entity_mut(ent).insert(Checked);
            }
        });
    }
    commands.entity(parent).add_child(row);
}

fn spawn_project_overview(commands: &mut Commands, parent: Entity, project: &EditorProject) {
    let mut header_info = format!(
        "Workspace: {}\nAssets: {}\nResolution: {}×{}  |  Startup: {}\nScripts: {}  |  Textures: {}  |  Audio: {}",
        project.workspace_root.display(),
        project.root.display(),
        project.canvas_size.0,
        project.canvas_size.1,
        project.startup_script,
        project.documents.len(),
        project.assets.textures.len(),
        project.assets.audio.len(),
    );
    if let Some(icon) = &project.settings_icon {
        header_info.push_str(&format!("\nIcon: {icon}"));
    }
    if !project.metadata.author.is_empty() {
        header_info.push_str(&format!("\nAuthor: {}", project.metadata.author));
    }
    if !project.metadata.description.is_empty() {
        header_info.push_str(&format!("\nDescription: {}", project.metadata.description));
    }
    let summary = commands
        .spawn_scene(bsn! {
            Node {
                width: percent(100),
                min_width: px(0),
                padding: UiRect::all(px(8)),
                border: UiRect::all(px(1)),
                border_radius: BorderRadius::all(px(5)),
                overflow: Overflow::clip(),
            }
            BackgroundColor({colors::GRAPH_BG})
            BorderColor::all(colors::PANEL_BORDER)
            Children [
                Text({header_info})
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::MONO),
                    font_size: FontSize::Px(11.0),
                }
                TextColor({colors::TEXT_PRIMARY})
                TextLayout { linebreak: LineBreak::AnyCharacter }
            ]
        })
        .id();
    commands.entity(parent).add_child(summary);

    // Diagnostics section
    let diag_title = format!("Diagnostics ({})", project.diagnostics.len());
    let diag_hdr = commands
        .spawn_scene(bsn! {
            Text({diag_title})
            TextFont {
                font: FontSourceTemplate::Handle(fonts::BOLD),
                font_size: FontSize::Px(12.0),
            }
            TextColor({if project.diagnostics.is_empty() { colors::PLAY_GREEN } else { colors::ERROR_RED }})
        })
        .id();
    commands.entity(parent).add_child(diag_hdr);

    for diag in project.diagnostics.iter().take(12) {
        let msg = format!("{}: {}", diag.display_location(), diag.message);
        let diag_path = diag.path.clone();
        let row = commands
            .spawn_scene(bsn! {
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::FlexStart,
                    column_gap: px(6),
                    padding: UiRect::all(px(6)),
                    border_radius: BorderRadius::all(px(4)),
                }
                BackgroundColor({Color::srgba(0.45, 0.14, 0.14, 0.35)})
                OpenProjectScriptRow { path: {diag_path} }
                EntityCursor::System(SystemCursorIcon::Pointer)
                on(on_project_script_press)
                Children [
                    @{icons::icon(Icon::CircleAlert, 12.5, colors::ERROR_RED)}
                    --
                    Text({msg})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::MONO),
                        font_size: FontSize::Px(11.0),
                    }
                    TextColor({colors::ERROR_RED})
                ]
            })
            .id();
        commands.entity(parent).add_child(row);
    }

    // Project scripts browser (filtered by search query and capped so 600-script projects stay instant)
    const MAX_PROJECT_SCRIPTS_SHOWN: usize = 80;
    let query = project.search_query.trim().to_ascii_lowercase();
    let matching: Vec<(&String, &crate::model::ScriptDocument)> = project
        .documents
        .iter()
        .filter(|(p, _)| query.is_empty() || p.to_ascii_lowercase().contains(&query))
        .collect();
    let total_matching = matching.len();
    let scripts_hdr = commands
        .spawn_scene(bsn! {
            Text({if query.is_empty() {
                format!("Project Scripts ({total_matching})")
            } else {
                format!("Project Scripts ({total_matching} matching)")
            }})
            TextFont {
                font: FontSourceTemplate::Handle(fonts::BOLD),
                font_size: FontSize::Px(12.0),
            }
            TextColor({colors::TEXT_PRIMARY})
        })
        .id();
    commands.entity(parent).add_child(scripts_hdr);

    for (path, doc) in matching.iter().take(MAX_PROJECT_SCRIPTS_SHOWN) {
        let active = project.active_tab.as_deref() == Some(path.as_str());
        let label = if doc.dirty {
            format!("{path} *")
        } else {
            (*path).clone()
        };
        let row = commands
            .spawn_scene(bsn! {
                Node {
                    width: percent(100),
                    display: Display::Flex,
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(6),
                    padding: UiRect::axes(px(8), px(4)),
                    border: UiRect::all(px(1)),
                    border_radius: BorderRadius::all(px(4)),
                }
                BackgroundColor({if active { colors::ROW_SELECTED_BG } else { colors::GRAPH_PORT_BG }})
                BorderColor::all(if active { colors::ROW_SELECTED_BORDER } else { colors::PANEL_BORDER })
                OpenProjectScriptRow { path: {(*path).clone()} }
                EntityCursor::System(SystemCursorIcon::Pointer)
                on(on_project_script_press)
                Children [
                    @{icons::icon(
                        if hiraku_ui::is_ui_source_path(path) { Icon::LayoutPanelTop } else { Icon::FileText },
                        12.0,
                        if active { colors::GRAPH_NODE_SELECTED_BORDER } else { colors::TEXT_MUTED },
                    )}
                    --
                    Text({label})
                    TextFont {
                        font: FontSourceTemplate::Handle(fonts::MONO),
                        font_size: FontSize::Px(11.5),
                    }
                    TextColor({colors::TEXT_PRIMARY})
                ]
            })
            .id();
        commands.entity(parent).add_child(row);
    }

    if total_matching > MAX_PROJECT_SCRIPTS_SHOWN {
        let extra = total_matching - MAX_PROJECT_SCRIPTS_SHOWN;
        let more_note = commands
            .spawn_scene(bsn! {
                Text({format!("+{extra} more scripts — use the top Search bar to filter")})
                TextFont {
                    font: FontSourceTemplate::Handle(fonts::REGULAR),
                    font_size: FontSize::Px(10.5),
                }
                TextColor({colors::TEXT_MUTED})
            })
            .id();
        commands.entity(parent).add_child(more_note);
    }
}
