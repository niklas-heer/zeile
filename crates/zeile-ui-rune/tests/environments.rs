//! Headless UI tests for the native environments chooser and `.zeile-env.json` import
//! confirmation overlays.

use rune::{Env, Runtime};
use zeile_core::Workspace;
use zeile_ui_rune::{
    EnvironmentChooserOverlay, EnvironmentImportOverlay, EnvironmentPluginSummary,
    EnvironmentPreview, EnvironmentRow, LaunchSpec, SimpleHost, UiCommand, UiOverlay, UiState,
    build_app,
};

fn runtime_with_overlay(size: (f32, f32), overlay: UiOverlay) -> Runtime<UiState> {
    let mut host = SimpleHost::new(Workspace::with_text("fn main() {}\n"));
    host.set_overlay(Some(overlay));
    let mut rt = build_app(Box::new(host), LaunchSpec::default())
        .headless_runtime(size, Env::new(true, 2.0));
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn texts(rt: &Runtime<UiState>) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| !e.exiting)
        .filter_map(|e| e.text)
        .collect()
}

fn commands(rt: &Runtime<UiState>) -> Vec<UiCommand> {
    rt.state
        .host_as::<SimpleHost>()
        .expect("simple host")
        .commands()
        .to_vec()
}

fn sample_preview(name: &str, title: &str, plugin: Option<&str>) -> EnvironmentPreview {
    EnvironmentPreview {
        name: name.to_owned(),
        title: title.to_owned(),
        description: format!("{title} setup"),
        origin: "example".to_owned(),
        theme: "tokyo-night".to_owned(),
        keymap: "helix".to_owned(),
        extra_keybindings: 2,
        font_size: 14,
        line_height_pct: 145,
        layout: "sidebar Left · toolbar Top · status Bottom · tabs Top".to_owned(),
        enabled_plugins: vec!["outline".to_owned()],
        bundled_themes: Vec::new(),
        shared_modules: Vec::new(),
        plugins: plugin
            .map(|p| {
                vec![EnvironmentPluginSummary {
                    name: p.to_owned(),
                    capabilities: vec![
                        "Edit files: can change open buffers (editor.propose_edit)".to_owned(),
                    ],
                    approval: "asks on first launch".to_owned(),
                }]
            })
            .unwrap_or_default(),
        error: None,
    }
}

#[test]
fn environment_chooser_renders_presets_saved_profile_and_dispatches_select_and_launch() {
    let rows = vec![
        EnvironmentRow {
            name: "writer".into(),
            title: "Writer".into(),
            description: "Long-form prose".into(),
            badge: "Preset".into(),
            preview: sample_preview("writer", "Writer", Some("pulse")),
            ..EnvironmentRow::default()
        },
        EnvironmentRow {
            name: "engineer".into(),
            title: "Engineer".into(),
            description: "Dense code workbench".into(),
            badge: "Preset".into(),
            preview: sample_preview("engineer", "Engineer", Some("structural_editing")),
            ..EnvironmentRow::default()
        },
        EnvironmentRow {
            name: "team-rust".into(),
            title: "Team Rust".into(),
            description: "Saved profile".into(),
            badge: "Imported".into(),
            has_profile: true,
            preview: sample_preview("team-rust", "Team Rust", None),
            ..EnvironmentRow::default()
        },
    ];
    let overlay = UiOverlay::EnvironmentChooser(EnvironmentChooserOverlay {
        rows,
        gallery_pending: false,
        selected: 0,
        status: "5 presets · 1 saved".into(),
    });

    for size in [(1100.0, 720.0), (560.0, 640.0)] {
        let rt = runtime_with_overlay(size, overlay.clone());
        assert!(rt.find("environment-chooser-card").is_some(), "{size:?}");
        assert!(rt.find("environment-permissions").is_some(), "{size:?}");
        assert!(rt.find("environment-launch").is_some(), "{size:?}");
        let shown = texts(&rt);
        assert!(shown.iter().any(|t| t == "Environments"), "{shown:?}");
        assert!(shown.iter().any(|t| t == "Team Rust"), "{shown:?}");
        assert!(shown.iter().any(|t| t == "pulse"), "{shown:?}");
    }

    let UiOverlay::EnvironmentChooser(mut chooser) = overlay.clone() else {
        unreachable!()
    };
    chooser.gallery_pending = true;
    let mut rt = runtime_with_overlay(
        (1100.0, 720.0),
        UiOverlay::EnvironmentChooser(chooser.clone()),
    );
    rt.click("environment-launch");
    assert!(commands(&rt).is_empty());
    chooser.gallery_pending = false;
    chooser.rows[0].preview.origin = "gallery".into();
    let expected = UiCommand::InstallGalleryProfile(chooser.rows[0].name.clone());
    let mut rt = runtime_with_overlay((1100.0, 720.0), UiOverlay::EnvironmentChooser(chooser));
    rt.click("environment-launch");
    assert!(commands(&rt).contains(&expected));

    let mut rt = runtime_with_overlay((1100.0, 720.0), overlay);
    rt.click("environment-row-1");
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(commands(&rt).contains(&UiCommand::EnvironmentSelect(1)));
    assert!(
        texts(&rt).iter().any(|t| t == "structural_editing"),
        "preview updates to selected environment"
    );

    rt.click("environment-gallery");
    rt.frame(1. / 60.);
    assert!(commands(&rt).contains(&UiCommand::BrowseEnvironments));
    rt.click("environment-launch");
    rt.frame(1.0 / 60.0);
    assert!(commands(&rt).contains(&UiCommand::EnvironmentLaunch(1)));
}

#[test]
fn environment_import_confirmation_renders_permissions_conflict_and_raw_open() {
    let valid = UiOverlay::EnvironmentImport(EnvironmentImportOverlay {
        source_path: "shared-studio.zeile-env.json".into(),
        profile_name: "shared-studio".into(),
        name_exists: false,
        name_error: None,
        error: None,
        preview: Some(Box::new(sample_preview(
            "shared-studio",
            "Studio",
            Some("drawing"),
        ))),
    });
    let mut rt = runtime_with_overlay((1100.0, 720.0), valid);
    let shown = texts(&rt);
    assert!(
        shown.iter().any(|t| t == "Import environment bundle"),
        "{shown:?}"
    );
    assert!(shown.iter().any(|t| t == "shared-studio"), "{shown:?}");
    assert!(shown.iter().any(|t| t == "drawing"), "{shown:?}");
    assert!(shown.iter().any(|t| t == "nothing ran"), "{shown:?}");

    rt.click("environment-import-launch");
    rt.frame(1.0 / 60.0);
    assert!(commands(&rt).contains(&UiCommand::EnvironmentImportLaunch));

    // When a profile with the same name exists, launch is disabled while Open raw JSON still works.
    let conflict = UiOverlay::EnvironmentImport(EnvironmentImportOverlay {
        source_path: "shared-studio.zeile-env.json".into(),
        profile_name: "shared-studio".into(),
        name_exists: true,
        name_error: None,
        error: None,
        preview: Some(Box::new(sample_preview(
            "shared-studio",
            "Studio",
            Some("drawing"),
        ))),
    });
    let mut rt = runtime_with_overlay((1100.0, 720.0), conflict);
    assert!(rt.find("environment-import-conflict").is_some());
    rt.click("environment-import-launch");
    rt.frame(1.0 / 60.0);
    assert!(!commands(&rt).contains(&UiCommand::EnvironmentImportLaunch));
    rt.click("environment-import-open-raw");
    rt.frame(1.0 / 60.0);
    assert!(commands(&rt).contains(&UiCommand::EnvironmentImportOpenRaw));

    // When static inspection fails, the error is shown and raw JSON access remains available.
    let invalid = UiOverlay::EnvironmentImport(EnvironmentImportOverlay {
        source_path: "broken.zeile-env.json".into(),
        profile_name: String::new(),
        name_exists: false,
        name_error: None,
        error: Some("`config.mr`: `config()` must be pure".into()),
        preview: None,
    });
    let mut rt = runtime_with_overlay((1100.0, 720.0), invalid);
    assert!(rt.find("environment-import-error").is_some());
    rt.click("environment-import-open-raw");
    rt.frame(1.0 / 60.0);
    assert!(commands(&rt).contains(&UiCommand::EnvironmentImportOpenRaw));
}
