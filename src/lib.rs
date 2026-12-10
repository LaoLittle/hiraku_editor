//! Standalone visual novel editor for the Hiraku engine.
//!
//! Built with Bevy 0.20, official `bevy_feathers` widgets & theming, `bsn!` declarative UI,
//! and GPU-accelerated cubic Bezier node-graph wires adapted from Jackdaw.

pub mod icons;
pub mod layout;
pub mod model;
pub mod theme;
pub mod ui;

use std::path::PathBuf;

use bevy::{
    asset::{AssetMetaCheck, AssetPlugin},
    feathers::{FeathersPlugins, theme::UiTheme},
    prelude::*,
    window::{PresentMode, WindowPlugin},
    winit::WinitSettings,
};
use hiraku_engine::{
    HirakuPluginGroup, RuntimeLaunchConfig, configure_runtime_app,
    runtime_control::RuntimeExitPolicy,
};

use crate::layout::EditorLayoutPlugin;
use crate::model::EditorProject;
use crate::theme::editor_theme;
use crate::ui::{
    command_list::CommandListPlugin, inspector::InspectorPlugin, log_window::LogWindowPlugin,
    node_graph::StoryGraphPlugin, toolbar::ToolbarPlugin, viewport::ViewportPlugin,
};

/// Returns the default bundled demo project path when no CLI directory is provided.
pub fn default_demo_project_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("demo_project")
}

/// Builds the configured Bevy `App` for `hiraku_editor` pointing at `project_root`.
pub fn build_editor_app(project_root: PathBuf) -> App {
    build_editor_app_with_script(project_root, None)
}

/// Builds the configured Bevy `App` for `hiraku_editor`, optionally opening `initial_script`.
pub fn build_editor_app_with_script(
    project_root: PathBuf,
    initial_script: Option<String>,
) -> App {
    let project_root = std::fs::canonicalize(&project_root).unwrap_or(project_root);
    let load_start = std::time::Instant::now();
    let mut project = EditorProject::load_directory(&project_root);
    if let Some(script) = initial_script.as_deref() {
        project.open_script(script);
    }
    let load_ms = load_start.elapsed().as_millis();
    let mut launch = RuntimeLaunchConfig::directory(project_root.to_string_lossy().into_owned());
    launch.window_title = format!("Hiraku Editor — {}", project.name);

    let asset_root = launch.asset_root.clone();
    let window_title = launch.window_title.clone();
    let startup_summary = format!(
        "Loaded project \"{}\" ({} scripts, {} graph nodes, {} edges) in {}ms",
        project.name,
        project.documents.len(),
        project.graph.nodes.len(),
        project.graph.edges.len(),
        load_ms,
    );

    let mut app = App::new();
    configure_runtime_app(&mut app, launch);

    app.add_plugins((
        DefaultPlugins
            .set(AssetPlugin {
                file_path: asset_root,
                meta_check: AssetMetaCheck::Never,
                ..default()
            })
            .set(WindowPlugin {
                primary_window: Some(Window {
                    title: window_title,
                    resolution: (1540, 920).into(),
                    present_mode: PresentMode::AutoVsync,
                    ..default()
                }),
                ..default()
            }),
        FeathersPlugins,
    ))
    .insert_resource(WinitSettings::desktop_app())
    .insert_resource(UiTheme(editor_theme()))
    .insert_resource(RuntimeExitPolicy::NotifyHost)
    .insert_resource(project);

    // Embedded live Hiraku runtime rendering to `HirakuCanvas`.
    app.add_plugins(HirakuPluginGroup);

    // Embed GPU shaders & Lucide icon font at crate root so URIs resolve to `embedded://hiraku_editor/...`.
    bevy::asset::embedded_asset!(&mut app, "shaders/connection.wesl");
    bevy::asset::embedded_asset!(&mut app, "shaders/graph_grid.wesl");
    bevy::asset::embedded_asset!(&mut app, "fonts/lucide.ttf");

    // Editor workbench plugins.
    app.add_plugins((
        EditorLayoutPlugin,
        ToolbarPlugin,
        LogWindowPlugin,
        CommandListPlugin,
        ViewportPlugin,
        StoryGraphPlugin,
        InspectorPlugin,
    ));

    app.add_systems(Startup, move || {
        bevy::log::info!("{startup_summary}");
    });

    app
}

pub fn run_editor(project_root: PathBuf) -> AppExit {
    build_editor_app(project_root).run()
}

pub fn run_editor_with_script(project_root: PathBuf, initial_script: Option<String>) -> AppExit {
    build_editor_app_with_script(project_root, initial_script).run()
}
