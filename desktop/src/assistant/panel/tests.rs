use super::{
    composer::{
        PRESETS, PresetKind, composer_field_width, paste_image, paste_image_explicit,
        preset_workflow, provider_disabled_reason, remove_image, send, send_preset,
    },
    header::next_instance,
    timeline::{busy_status_text, copy_transcript_text, render_markdown},
    *,
};
use crate::assistant::{chat::Status, models, runtime::CopiedTarget};
use gpui::{EntityInputHandler, FocusHandle};

#[gpui::test]
fn unsent_text_belongs_to_one_view_of_one_document(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(None, false, Vec::new(), cx);
    });
    let (_, cx) = cx.add_window_view(|_, cx| Field::probe(cx));
    cx.update(|window, cx| {
        let owner = DocumentTab {
            tab: "a".into(),
            document: Some(17),
        };
        ensure(&owner, cx);
        set_open(&owner, None, true, window, cx);
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "private draft", window, cx);
        });
        for other in [
            DocumentTab {
                tab: "linked view".into(),
                ..owner.clone()
            },
            DocumentTab {
                document: Some(18),
                ..owner.clone()
            },
        ] {
            ensure(&other, cx);
            let panel = &cx.global::<Assistant>().panels[&other];
            assert!(!panel.open);
            assert_eq!(panel.field.read(cx).entry(), Some(""));
        }
        ensure(&owner, cx);
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert!(panel.open);
        assert_eq!(panel.field.read(cx).entry(), Some("private draft"));
        assert!(cx.global::<Assistant>().chats.is_none());
    });
}

#[gpui::test]
fn a_pasted_image_attaches_and_is_removed_before_sending(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(None, false, Vec::new(), cx);
    });
    let (_, cx) = cx.add_window_view(|_, cx| Field::probe(cx));
    cx.update(|window, cx| {
        let owner = DocumentTab {
            tab: "a".into(),
            document: Some(17),
        };
        ensure(&owner, cx);
        set_open(&owner, None, true, window, cx);
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let clip = |bytes: Vec<u8>, format| {
            gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(format, bytes))
        };
        cx.write_to_clipboard(clip(png.clone(), gpui::ImageFormat::Png));
        assert!(paste_image(&owner, cx));
        assert!(paste_image(&owner, cx));
        let names: Vec<String> = cx.global::<Assistant>().panels[&owner]
            .images
            .iter()
            .map(|i| i.attachment.name.clone())
            .collect();
        assert_eq!(names, ["Image 1", "Image 2"]);
        let first = cx.global::<Assistant>().panels[&owner].images[0]
            .attachment
            .id;
        remove_image(&owner, first, window, cx);
        assert_eq!(cx.global::<Assistant>().panels[&owner].images.len(), 1);
        // A broken image is refused with Electron's message; text pastes as text.
        cx.write_to_clipboard(clip(b"broken".to_vec(), gpui::ImageFormat::Png));
        assert!(paste_image(&owner, cx));
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.images.len(), 1);
        assert_eq!(panel.error.as_deref(), Some("Could not read Image 2."));
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("words".into()));
        assert!(!paste_image(&owner, cx));
        // Mixed text + picture falls through ordinary paste so the text field gets the text,
        // while explicit image paste attaches the picture.
        cx.write_to_clipboard(gpui::ClipboardItem {
            entries: vec![
                gpui::ClipboardEntry::String(gpui::ClipboardString::new(
                    "https://example.com/figure.png".into(),
                )),
                gpui::ClipboardEntry::Image(gpui::Image::from_bytes(
                    gpui::ImageFormat::Png,
                    png.clone(),
                )),
            ],
        });
        assert!(!paste_image(&owner, cx));
        assert_eq!(cx.global::<Assistant>().panels[&owner].images.len(), 1);
        assert!(paste_image_explicit(&owner, cx));
        assert_eq!(cx.global::<Assistant>().panels[&owner].images.len(), 2);
    });
}

#[test]
fn presets_leave_document_unsaved_and_do_both_runs_numbering_then_bookmarks() {
    use crate::shell::catalog::{LANGUAGES, Strings};
    use gpui::AssetSource;

    let ids: Vec<&str> = PRESETS.iter().map(|preset| preset.id).collect();
    assert_eq!(ids, ["add-bookmarks", "number-pages", "do-both"]);
    assert_eq!(
        PRESETS[2].description_key,
        Some("assistant.presetDoBothDescription")
    );

    for preset in &PRESETS {
        let instructions = preset_workflow(preset.kind);
        assert!(instructions.len() > 900, "{}", preset.id);
        assert!(
            instructions.contains("Do not call file.save"),
            "{} must leave the document unsaved",
            preset.id
        );
        assert!(
            !instructions.contains("save with file.save"),
            "{} must not instruct auto-saving",
            preset.id
        );
        assert!(
            crate::ui::Assets
                .load(preset.icon)
                .unwrap()
                .is_some_and(|svg| svg.starts_with(b"<svg")),
            "missing preset icon {}",
            preset.icon
        );
    }

    let bookmarks = preset_workflow(PresetKind::AddBookmarks);
    assert!(bookmarks.starts_with("Build or correct PDF bookmarks"));
    let numbers = preset_workflow(PresetKind::NumberPages);
    assert!(numbers.starts_with("Reconstruct the PDF page labels"));
    let both = preset_workflow(PresetKind::DoBoth);
    let numbers_at = both
        .find("Reconstruct the PDF page labels")
        .expect("Do both must include page numbering");
    let bookmarks_at = both
        .find("Build or correct PDF bookmarks")
        .expect("Do both must include bookmarks");
    assert!(
        numbers_at < bookmarks_at,
        "Do both must number pages before adding bookmarks"
    );

    // Every new start-screen key is shipped across all nine interface languages.
    for (index, (code, _)) in LANGUAGES.iter().enumerate() {
        let strings = Strings::new(index);
        for key in [
            "assistant.checking",
            "assistant.tryAgain",
            "assistant.openSettings",
            "assistant.chooseProvider",
            "assistant.chooseProviderPrivacy",
            "assistant.noProvidersEnabled",
            "assistant.noProvidersInstalled",
            "assistant.choiceSessionOnly",
            "assistant.presetDoBoth",
            "assistant.presetDoBothDescription",
        ] {
            let value = strings.text(key);
            assert!(!value.trim().is_empty(), "{code}.{key} must not be empty");
            assert_ne!(value, key, "{code}.{key} missing translation");
        }
    }
}

#[gpui::test]
fn assistant_markdown_renders_via_ui_markdown_wrapper(cx: &mut gpui::TestAppContext) {
    let owner = DocumentTab {
        tab: "tab-md".into(),
        document: Some(1),
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        crate::ui::install(cx);
    });
    struct MarkdownHost {
        owner: DocumentTab,
    }
    impl gpui::Render for MarkdownHost {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let md = "# Title\n\nIntro with **bold**, `code` and [link](https://example.org).\n\n- Bullet one\n2. Numbered\n> Quoted\n\n```rust\nfn main() {}\n```";
            div().size_full().child(render_markdown(
                &self.owner,
                0,
                md,
                Some(CopiedTarget::Code(0, 0, 0)),
                cx,
            ))
        }
    }
    let (_, visual) = cx.add_window_view(move |_, _| MarkdownHost { owner });
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
    });
}

#[gpui::test]
fn choosing_a_provider_in_one_tab_leaves_the_other_tabs_alone(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let tab = |name: &str, document| DocumentTab {
        tab: name.into(),
        document: Some(document),
    };
    let (a, b, later) = (tab("tab-a", 1), tab("tab-b", 2), tab("tab-c", 3));
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(Some(dir.path().to_path_buf()), false, Vec::new(), cx);
        ensure(&a, cx);
        ensure(&b, cx);
        runtime::load_instances(cx);
        let chosen = |owner, cx: &App| runtime::selected_for(owner, cx).unwrap();
        next_instance(&a, cx);
        assert_eq!(chosen(&a, cx), "codex");

        next_instance(&b, cx);
        assert_eq!(chosen(&a, cx), "codex");
        assert_eq!(chosen(&b, cx), "claude");
        // A new tab starts with the last choice.
        ensure(&later, cx);
        assert_eq!(chosen(&later, cx), "claude");

        next_instance(&a, cx);
        assert_eq!(chosen(&a, cx), "claude");
        assert_eq!(chosen(&later, cx), "claude");
        next_instance(&a, cx);
        assert_eq!(chosen(&later, cx), "claude");
        assert_eq!(chosen(&b, cx), "claude");
    });
}

#[gpui::test]
fn per_tab_model_choice_and_favorites_persist_across_reload(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().to_path_buf();
    let tab_a = DocumentTab {
        tab: "tab-a".into(),
        document: Some(1),
    };
    let tab_b = DocumentTab {
        tab: "tab-b".into(),
        document: Some(2),
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(Some(profile.clone()), false, Vec::new(), cx);
        ensure(&tab_a, cx);
        ensure(&tab_b, cx);

        // Initially both tabs start from default (None). Switching Tab A freezes Tab B.
        runtime::update_choice(&tab_a, "codex", cx, |c| {
            c.model = Some("gpt-6.1-sol".into());
            c.effort = Some("high".into());
            c.fast = true;
        });
        assert_eq!(
            runtime::choice_for(&tab_a, "codex", cx).model.as_deref(),
            Some("gpt-6.1-sol")
        );
        assert_eq!(runtime::choice_for(&tab_b, "codex", cx).model, None);

        // Switch Tab B independently; Tab A keeps its own choice.
        runtime::update_choice(&tab_b, "codex", cx, |c| {
            c.model = Some("gpt-5-mini".into());
        });
        assert_eq!(
            runtime::choice_for(&tab_a, "codex", cx).model.as_deref(),
            Some("gpt-6.1-sol")
        );
        assert_eq!(
            runtime::choice_for(&tab_b, "codex", cx).model.as_deref(),
            Some("gpt-5-mini")
        );

        // Toggle favorite and verify on-disk persistence for next launch (W38).
        runtime::toggle_favorite("codex", "gpt-6.1-sol", cx);
        assert!(runtime::is_favorite("codex", "gpt-6.1-sol", cx));
    });

    let reloaded = models::Preferences::load(&profile);
    assert_eq!(
        reloaded
            .choices
            .get("codex")
            .and_then(|c| c.model.as_deref()),
        Some("gpt-5-mini")
    );
    assert!(models::Preferences::is_favorite(
        &reloaded.favorites,
        "codex",
        "gpt-6.1-sol"
    ));
}

#[gpui::test]
fn damaged_assistant_preferences_are_not_overwritten_on_favorite_toggle(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().to_path_buf();
    let prefs_path = models::Preferences::path(&profile);
    std::fs::create_dir_all(prefs_path.parent().unwrap()).unwrap();
    let original = b"{damaged assistant preferences";
    std::fs::write(&prefs_path, original).unwrap();
    let tab = DocumentTab {
        tab: "tab-damaged".into(),
        document: Some(10),
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(Some(profile.clone()), false, Vec::new(), cx);
        ensure(&tab, cx);
        runtime::toggle_favorite("codex", "gpt-6.1-sol", cx);
        assert!(runtime::is_favorite("codex", "gpt-6.1-sol", cx));
        runtime::update_choice(&tab, "codex", cx, |c| {
            c.model = Some("gpt-6.1-sol".into());
        });
        assert_eq!(
            runtime::choice_for(&tab, "codex", cx).model.as_deref(),
            Some("gpt-6.1-sol")
        );
    });
    assert_eq!(
        std::fs::read(&prefs_path).unwrap(),
        original,
        "damaged preferences file must remain unchanged on disk"
    );
}

#[gpui::test]
fn newer_version_assistant_preferences_are_not_overwritten_on_favorite_toggle(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().to_path_buf();
    let prefs_path = models::Preferences::path(&profile);
    std::fs::create_dir_all(prefs_path.parent().unwrap()).unwrap();
    let original = br#"{"version":2,"choices":{},"favorites":{"codex":["future-model"]}}"#;
    std::fs::write(&prefs_path, original).unwrap();
    let tab = DocumentTab {
        tab: "tab-newer".into(),
        document: Some(11),
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(Some(profile.clone()), false, Vec::new(), cx);
        ensure(&tab, cx);
        runtime::toggle_favorite("codex", "gpt-6.1-sol", cx);
        assert!(runtime::is_favorite("codex", "gpt-6.1-sol", cx));
        runtime::update_choice(&tab, "codex", cx, |c| {
            c.model = Some("gpt-6.1-sol".into());
        });
    });
    assert_eq!(
        std::fs::read(&prefs_path).unwrap(),
        original,
        "newer-version preferences file must remain unchanged on disk"
    );
}

#[cfg(unix)]
#[gpui::test]
fn unreadable_assistant_preferences_are_not_overwritten_on_favorite_toggle(
    cx: &mut gpui::TestAppContext,
) {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().to_path_buf();
    let prefs_path = models::Preferences::path(&profile);
    std::fs::create_dir_all(prefs_path.parent().unwrap()).unwrap();
    let original = br#"{"version":1,"choices":{},"favorites":{"codex":["saved-model"]}}"#;
    std::fs::write(&prefs_path, original).unwrap();
    std::fs::set_permissions(&prefs_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    let tab = DocumentTab {
        tab: "tab-unreadable".into(),
        document: Some(12),
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(Some(profile.clone()), false, Vec::new(), cx);
        // Restore access after startup so a buggy write would overwrite the saved file.
        std::fs::set_permissions(&prefs_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        ensure(&tab, cx);
        runtime::toggle_favorite("codex", "gpt-6.1-sol", cx);
        assert!(runtime::is_favorite("codex", "gpt-6.1-sol", cx));
        runtime::update_choice(&tab, "codex", cx, |c| {
            c.model = Some("gpt-6.1-sol".into());
        });
    });
    assert_eq!(
        std::fs::read(&prefs_path).unwrap(),
        original,
        "previously unreadable preferences file must remain unchanged on disk"
    );
}

#[gpui::test]
fn copy_message_writes_transcript_text_to_clipboard(cx: &mut gpui::TestAppContext) {
    let tab = DocumentTab {
        tab: "tab-copy".into(),
        document: Some(3),
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        runtime::install_with(None, false, Vec::new(), cx);
        ensure(&tab, cx);
        copy_transcript_text(&tab, CopiedTarget::Message(0), "Hello **world**".into(), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("Hello **world**".into())
        );
        assert_eq!(
            cx.global::<Assistant>().panels[&tab].copied,
            Some(CopiedTarget::Message(0))
        );
    });
}

#[gpui::test]
fn stopping_status_uses_ongoing_copy_instead_of_past_tense_interrupted(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        assert_eq!(busy_status_text(&Status::Starting, None, cx), "Working");
        assert_eq!(
            busy_status_text(&Status::Streaming, Some("read_pages"), cx),
            "Working · read_pages"
        );
        let stopping = busy_status_text(&Status::Stopping, Some("read_pages"), cx);
        assert_eq!(stopping, "Stopping…");
        assert_ne!(stopping, text(cx, "assistant.interrupted"));

        for locale in ["de", "fr", "ru"] {
            Settings::set_preference(
                PreferenceEdit::Locale(crate::shell::catalog::language(locale)),
                cx,
            );
            let localized = busy_status_text(&Status::Stopping, None, cx);
            assert_ne!(localized, "assistant.stopping", "missing key for {locale}");
            assert_ne!(
                localized,
                text(cx, "assistant.interrupted"),
                "{locale} stopping status must differ from past-tense interrupted"
            );
        }
    });
}

#[gpui::test]
fn composer_width_tracks_saved_and_resized_panel_width(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let options = crate::viewport::Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let viewer_options = options.clone();
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        Settings::set_preference(PreferenceEdit::AssistantWidth(520.0), cx);
        crate::ui::install(cx);
        let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        crate::workspace::session::install(None, None, recent, options, (800., 600.), cx);
        runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
        assert!(runtime::enabled(cx));
    });

    struct MountHost {
        viewer: Entity<Viewer>,
    }
    impl gpui::Render for MountHost {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let mounted = mount(
                Some("tab-resize".into()),
                Some(self.viewer.clone()),
                window,
                cx,
            );
            div()
                .size_full()
                .flex()
                .justify_end()
                .children(mounted.map(|(element, _)| element))
        }
    }

    let (_, visual) = cx.add_window_view(move |window, cx| {
        let viewer = cx.new(|cx| {
            Viewer::tab(
                viewer_options,
                crate::viewport::TabSeed {
                    tab_id: Some("tab-resize".into()),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        MountHost { viewer }
    });

    let owner = DocumentTab {
        tab: "tab-resize".into(),
        document: None,
    };
    visual.update(|window, cx| {
        ensure(&owner, cx);
        // Created at the saved 520 px width instead of hardcoded 384 px.
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .layout_width(),
            composer_field_width(520.0)
        );

        set_open(&owner, None, true, window, cx);
        window.draw(cx).clear(cx);
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .layout_width(),
            composer_field_width(520.0)
        );

        // Narrowing to the minimum width shrinks the composer to fit.
        Settings::set_preference(PreferenceEdit::AssistantWidth(ASSISTANT_WIDTH_MIN), cx);
        window.draw(cx).clear(cx);
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .layout_width(),
            composer_field_width(ASSISTANT_WIDTH_MIN as f32)
        );

        // Widening to the maximum width expands the composer with the panel.
        Settings::set_preference(PreferenceEdit::AssistantWidth(ASSISTANT_WIDTH_MAX), cx);
        window.draw(cx).clear(cx);
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .layout_width(),
            composer_field_width(*width_limits(window).end())
        );

        Settings::set_preference(PreferenceEdit::AssistantWidth(400.0), cx);
        window.draw(cx).clear(cx);
    });

    // Its edge is dragged out over the document beside it as well as back over the panel.
    let right = visual.update(|window, _| window.viewport_size().width);
    let edge = |width: f32| gpui::point(right - px(width + ui::Sash::GAP * 0.5), px(200.0));
    let none = gpui::Modifiers::none();
    for (from, to) in [(400.0, 500.0), (500.0, 350.0)] {
        visual.simulate_mouse_down(edge(from), gpui::MouseButton::Left, none);
        visual.simulate_mouse_move(edge(to), gpui::MouseButton::Left, none);
        visual.simulate_mouse_up(edge(to), gpui::MouseButton::Left, none);
        let saved = visual.update(|_, cx| cx.global::<Settings>().active.assistant_width);
        assert_eq!(saved, f64::from(to));
    }
}

#[gpui::test]
fn closed_panel_mounts_no_strip_and_toggle_updates_open_state_and_focus(
    cx: &mut gpui::TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let options = crate::viewport::Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let viewer_options = options.clone();
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        crate::ui::install(cx);
        let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        crate::workspace::session::install(None, None, recent, options, (800., 600.), cx);
        runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
        assert!(runtime::enabled(cx));
    });

    struct ToggleHost {
        viewer: Entity<Viewer>,
        last_mounted_width: Option<gpui::Pixels>,
    }
    impl gpui::Render for ToggleHost {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let viewer_focus = self.viewer.read(cx).focus_handle(cx);
            let mounted = mount(
                Some("tab-no-strip".into()),
                Some(self.viewer.clone()),
                window,
                cx,
            );
            self.last_mounted_width = mounted.as_ref().map(|(_, width)| *width);
            div()
                .track_focus(&viewer_focus)
                .size_full()
                .children(mounted.map(|(element, _)| element))
        }
    }

    let (host, visual) = cx.add_window_view(move |window, cx| {
        let viewer = cx.new(|cx| {
            Viewer::tab(
                viewer_options,
                crate::viewport::TabSeed {
                    tab_id: Some("tab-no-strip".into()),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        ToggleHost {
            viewer,
            last_mounted_width: None,
        }
    });

    visual.simulate_accessibility_activation();
    visual.update(|window, cx| {
        let viewer = host.read(cx).viewer.clone();
        window.draw(cx).clear(cx);
        // Closed panel must mount nothing (no 36 px right-edge strip).
        assert!(!is_open("tab-no-strip", viewer.read(cx), cx));
        assert_eq!(host.read(cx).last_mounted_width, None);

        // Toggling opens the panel, updates `is_open`, mounts full width, and focuses composer.
        toggle(
            Some("tab-no-strip".into()),
            Some(viewer.clone()),
            window,
            cx,
        );
        window.draw(cx).clear(cx);
        assert!(is_open("tab-no-strip", viewer.read(cx), cx));
        let width = host
            .read(cx)
            .last_mounted_width
            .expect("open panel must mount");
        assert!(width >= px(ASSISTANT_WIDTH_MIN as f32));

        let label = text(cx, "assistant.workspacePlaceholder");
        assert!(crate::ui::a11y_nodes(window).values().any(|node| {
            node["aria"]["role"] == "MultilineTextInput" && node["aria"]["label"] == label
        }));

        // Toggling again closes the panel, mounts nothing, and returns focus to the viewer.
        toggle(
            Some("tab-no-strip".into()),
            Some(viewer.clone()),
            window,
            cx,
        );
        window.draw(cx).clear(cx);
        assert!(!is_open("tab-no-strip", viewer.read(cx), cx));
        assert_eq!(host.read(cx).last_mounted_width, None);
        assert!(viewer.read(cx).focus_handle(cx).is_focused(window));
    });
}

#[gpui::test]
fn control_focus_ring_does_not_shift_bounds(cx: &mut gpui::TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    struct FocusHost {
        first: FocusHandle,
        second: FocusHandle,
        bounds: Rc<RefCell<Vec<gpui::Bounds<gpui::Pixels>>>>,
    }
    impl Render for FocusHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::new(cx.global::<Settings>().active.dark);
            let bounds = self.bounds.clone();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .child(control(
                    "preset-a",
                    "Preset A".into(),
                    &self.first,
                    theme,
                    div().child("Preset A").into_any_element(),
                    |_, _| {},
                ))
                .child(control(
                    "preset-b",
                    "Preset B".into(),
                    &self.second,
                    theme,
                    div().child("Preset B").into_any_element(),
                    |_, _| {},
                ))
                .on_children_prepainted(move |children, _, _| {
                    *bounds.borrow_mut() = children;
                })
        }
    }

    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        crate::ui::install(cx);
    });
    let bounds = Rc::new(RefCell::new(Vec::new()));
    let bounds_ref = bounds.clone();
    let (host, visual) = cx.add_window_view(move |_, cx| FocusHost {
        first: cx.focus_handle(),
        second: cx.focus_handle(),
        bounds: bounds_ref,
    });

    let before = visual.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
        bounds.borrow().clone()
    });
    assert_eq!(before.len(), 2);

    let after = visual.update(|window, cx| {
        let first = host.read(cx).first.clone();
        window.focus(&first, cx);
        window.refresh();
        window.draw(cx).clear(cx);
        bounds.borrow().clone()
    });
    assert_eq!(after.len(), 2);
    for (idx, (a, b)) in before.iter().zip(after.iter()).enumerate() {
        assert!(
            (f32::from(a.origin.x) - f32::from(b.origin.x)).abs() <= 0.5
                && (f32::from(a.origin.y) - f32::from(b.origin.y)).abs() <= 0.5
                && (f32::from(a.size.width) - f32::from(b.size.width)).abs() <= 0.5
                && (f32::from(a.size.height) - f32::from(b.size.height)).abs() <= 0.5,
            "focusing preset button shifted control {idx}: before={a:?} after={b:?}"
        );
    }
}

#[test]
fn provider_initials_and_badge_match_stable() {
    use super::provider_icon::{icon_path, instance_badge, instance_initials};
    use crate::assistant::providers::{Driver, Instance};
    use gpui::AssetSource;

    for driver in Driver::ALL {
        let path = icon_path(driver);
        assert!(
            crate::ui::Assets
                .load(path)
                .unwrap()
                .is_some_and(|svg| svg.starts_with(b"<svg")),
            "missing provider SVG {path}"
        );
    }
    assert_eq!(instance_initials("Work Account"), "WA");
    assert_eq!(instance_initials("PersonalCodex"), "PC");
    assert_eq!(instance_initials("Alpha"), "AL");
    assert_eq!(instance_initials("~/personal"), "PE");

    let mk = |id: &str, driver: Driver, name: &str, enabled: bool| Instance {
        id: id.into(),
        driver,
        display_name: name.into(),
        accent_color: None,
        enabled,
        binary_path: None,
        home_path: None,
        shadow_home_path: None,
        launch_args: None,
        launch_args_secret: false,
        launch_args_blob: false,
        environment: Vec::new(),
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        customized: true,
    };
    let single = vec![
        mk("codex", Driver::Codex, "Codex", true),
        mk("claude", Driver::Claude, "Claude", true),
    ];
    assert_eq!(instance_badge(&single[0], &single), "");
    assert_eq!(instance_badge(&single[1], &single), "");

    let multi = vec![
        mk("codex", Driver::Codex, "Codex", true),
        mk("codex-work", Driver::Codex, "Codex · Work", true),
    ];
    assert_eq!(instance_badge(&multi[0], &multi), "CO");
    assert_eq!(instance_badge(&multi[1], &multi), "WO");
}

#[test]
fn model_search_ranking_and_jump_shortcuts_match_stable() {
    use super::picker::{
        PickerItem, model_jump_index, model_jump_label, model_picker_key, rank_model_search,
    };
    use crate::assistant::providers::{Driver, Instance};

    let mk_inst = |id: &str, driver: Driver, name: &str| Instance {
        id: id.into(),
        driver,
        display_name: name.into(),
        accent_color: None,
        enabled: true,
        binary_path: None,
        home_path: None,
        shadow_home_path: None,
        launch_args: None,
        launch_args_secret: false,
        launch_args_blob: false,
        environment: Vec::new(),
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        customized: true,
    };
    let codex = mk_inst("codex", Driver::Codex, "Codex");
    let claude = mk_inst("claude", Driver::Claude, "Claude");
    let items = vec![
        PickerItem {
            key: model_picker_key("codex", "gpt-6-luna"),
            instance: codex.clone(),
            model: models::Model {
                id: "gpt-6-luna".into(),
                label: "GPT-6-Luna".into(),
                ..Default::default()
            },
            is_favorite: false,
            badge: String::new(),
        },
        PickerItem {
            key: model_picker_key("codex", "gpt-6-astra"),
            instance: codex,
            model: models::Model {
                id: "gpt-6-astra".into(),
                label: "GPT-6-Astra".into(),
                ..Default::default()
            },
            is_favorite: true,
            badge: String::new(),
        },
        PickerItem {
            key: model_picker_key("claude", "claude-opus-5-6"),
            instance: claude,
            model: models::Model {
                id: "claude-opus-5-6".into(),
                label: "Claude Opus 5.6".into(),
                ..Default::default()
            },
            is_favorite: false,
            badge: String::new(),
        },
    ];

    // Exact match beats favorite boost.
    let exact = rank_model_search(&items, "GPT-6-Luna");
    assert_eq!(exact[0].model.id, "gpt-6-luna");

    // Prefix match favors favorite over non-favorite.
    let prefix = rank_model_search(&items, "gpt-6");
    assert_eq!(prefix[0].model.id, "gpt-6-astra");
    assert_eq!(prefix[1].model.id, "gpt-6-luna");

    // Cross-provider search matches provider + model tokens.
    let cross = rank_model_search(&items, "claude opus");
    assert_eq!(cross.len(), 1);
    assert_eq!(cross[0].model.id, "claude-opus-5-6");

    // Fuzzy subsequence matches >= 3 char tokens.
    let fuzzy = rank_model_search(&items, "ast");
    assert_eq!(fuzzy[0].model.id, "gpt-6-astra");

    // Jump shortcut labels cover rows 0..=8 only.
    assert!(model_jump_label(0).is_some());
    assert!(model_jump_label(8).is_some());
    assert!(model_jump_label(9).is_none());
    let key = if cfg!(target_os = "macos") {
        gpui::Keystroke::parse("cmd-3").unwrap()
    } else {
        gpui::Keystroke::parse("ctrl-3").unwrap()
    };
    assert_eq!(model_jump_index(&key), Some(2));
    assert_eq!(
        model_jump_index(&gpui::Keystroke::parse("alt-3").unwrap()),
        None
    );
}

#[test]
fn streaming_message_seals_committed_blocks_without_copying_prior_paragraphs() {
    use crate::assistant::chat::Message;
    use std::sync::Arc;

    let mut msg = Message::streaming(
        Some("item-1".into()),
        "First paragraph.".into(),
        false,
        Some(1),
    );
    assert!(msg.committed_blocks().is_empty());
    assert_eq!(msg.streaming_tail().as_deref(), Some("First paragraph."));

    // Blank line seals paragraph 1 into an immutable Arc<str>.
    msg.append_delta("\n\nSecond ");
    assert_eq!(msg.committed_blocks().len(), 1);
    assert_eq!(&*msg.committed_blocks()[0], "First paragraph.");
    let first_block = Arc::clone(&msg.committed_blocks()[0]);

    // Subsequent chunks in paragraph 2 and inside a fenced code block containing a blank line
    // must NOT copy or reallocate paragraph 1, and must NOT split the open fence.
    msg.append_delta("paragraph.\n\n```rust\nfn main() {\n\n    println!(\"hi\");\n}\n```\n\nTail");
    assert!(
        Arc::ptr_eq(&first_block, &msg.committed_blocks()[0]),
        "streaming later chunks must never copy earlier committed blocks"
    );
    assert_eq!(msg.committed_blocks().len(), 3);
    assert_eq!(&*msg.committed_blocks()[1], "Second paragraph.");
    assert!(msg.committed_blocks()[2].contains("fn main()"));
    assert!(msg.committed_blocks()[2].contains("println!"));
    assert_eq!(msg.streaming_tail().as_deref(), Some("Tail"));

    // Finalizing with identical text preserves every already-sealed block pointer.
    let full = msg.text.clone();
    msg.replace_finalized(full);
    assert!(msg.finalized);
    assert!(Arc::ptr_eq(&first_block, &msg.committed_blocks()[0]));
    assert_eq!(msg.committed_blocks().len(), 4);
    assert_eq!(&*msg.committed_blocks()[3], "Tail");
    assert!(msg.streaming_tail().is_none());
}

#[gpui::test]
fn model_picker_popover_and_image_lightbox_work_with_shared_controls(
    cx: &mut gpui::TestAppContext,
) {
    use super::{
        composer::{close_image_preview, open_image_preview, step_image_preview},
        picker::{close_picker, open_picker, pick_model},
    };
    use crate::assistant::{
        providers::{Driver, Instance},
        runtime::Catalog,
    };

    let dir = tempfile::tempdir().unwrap();
    let options = crate::viewport::Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let viewer_options = options.clone();
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        crate::ui::install(cx);
        let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        crate::workspace::session::install(None, None, recent, options, (1100., 760.), cx);
        runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
        let assistant = cx.global_mut::<Assistant>();
        assistant.instances = Some(vec![
            Instance {
                id: "codex".into(),
                driver: Driver::Codex,
                display_name: "Codex".into(),
                accent_color: None,
                enabled: true,
                binary_path: None,
                home_path: None,
                shadow_home_path: None,
                launch_args: None,
                launch_args_secret: false,
                launch_args_blob: false,
                environment: Vec::new(),
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: true,
            },
            Instance {
                id: "claude".into(),
                driver: Driver::Claude,
                display_name: "Claude".into(),
                accent_color: None,
                enabled: true,
                binary_path: None,
                home_path: None,
                shadow_home_path: None,
                launch_args: None,
                launch_args_secret: false,
                launch_args_blob: false,
                environment: Vec::new(),
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: true,
            },
        ]);
        assistant.selected = Some("codex".into());
        assistant.catalogs.insert(
            "codex".into(),
            Catalog::Ready(vec![
                models::Model {
                    id: "gpt-6-astra".into(),
                    label: "GPT-6-Astra".into(),
                    is_default: true,
                    efforts: Some(vec![
                        models::Effort {
                            id: "low".into(),
                            label: "Low".into(),
                            is_default: false,
                        },
                        models::Effort {
                            id: "medium".into(),
                            label: "Medium".into(),
                            is_default: true,
                        },
                        models::Effort {
                            id: "high".into(),
                            label: "High".into(),
                            is_default: false,
                        },
                    ]),
                    default_effort: Some("medium".into()),
                    tiers: vec!["priority".into()],
                    ..Default::default()
                },
                models::Model {
                    id: "gpt-5-legacy".into(),
                    label: "GPT-5-Legacy".into(),
                    is_legacy: true,
                    ..Default::default()
                },
            ]),
        );
        assistant.catalogs.insert(
            "claude".into(),
            Catalog::Ready(vec![models::Model {
                id: "claude-opus-5-6".into(),
                label: "Claude Opus 5.6".into(),
                is_default: true,
                efforts: Some(vec![models::Effort {
                    id: "high".into(),
                    label: "High".into(),
                    is_default: true,
                }]),
                default_effort: Some("high".into()),
                tiers: vec!["fast".into()],
                ..Default::default()
            }]),
        );
    });

    struct PickerHost {
        viewer: Entity<Viewer>,
    }
    impl gpui::Render for PickerHost {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let mounted = mount(
                Some("tab-picker".into()),
                Some(self.viewer.clone()),
                window,
                cx,
            );
            div()
                .size_full()
                .flex()
                .justify_end()
                .when_some(mounted, |d, (el, _)| d.child(el))
        }
    }

    let (_, visual) = cx.add_window_view(move |window, cx| {
        let viewer = cx.new(|cx| {
            Viewer::tab(
                viewer_options,
                crate::viewport::TabSeed {
                    tab_id: Some("tab-picker".into()),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        PickerHost { viewer }
    });

    let owner = DocumentTab {
        tab: "tab-picker".into(),
        document: None,
    };

    visual.update(|window, cx| {
        ensure(&owner, cx);
        set_open(&owner, None, true, window, cx);
        window.draw(cx).clear(cx);

        // Open picker via shared ui::Popover: popover stays open after frame draw.
        open_picker(&owner, window, cx);
        window.draw(cx).clear(cx);
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .popover
                .read(cx)
                .is_open()
        );

        // Picking a model on another provider switches instance, resolves effort, and keeps picker open.
        pick_model(&owner, "claude", "claude-opus-5-6", true, window, cx);
        window.draw(cx).clear(cx);
        assert_eq!(runtime::selected_for(&owner, cx).as_deref(), Some("claude"));
        assert_eq!(
            runtime::choice_for(&owner, "claude", cx).model.as_deref(),
            Some("claude-opus-5-6")
        );
        assert_eq!(
            runtime::choice_for(&owner, "claude", cx).effort.as_deref(),
            Some("high")
        );
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .popover
                .read(cx)
                .is_open()
        );

        close_picker(&owner, true, window, cx);
        assert!(
            !cx.global::<Assistant>().panels[&owner]
                .popover
                .read(cx)
                .is_open()
        );

        // Image lightbox opens, steps circularly across multiple attachments, and closes cleanly.
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let clip =
            gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(gpui::ImageFormat::Png, png));
        cx.write_to_clipboard(clip.clone());
        assert!(paste_image(&owner, cx));
        cx.write_to_clipboard(clip);
        assert!(paste_image(&owner, cx));
        open_image_preview(&owner, 0, cx);
        assert_eq!(
            cx.global::<Assistant>().panels[&owner].expanded_image,
            Some(0)
        );
        window.draw(cx).clear(cx);
        step_image_preview(&owner, 1, cx);
        assert_eq!(
            cx.global::<Assistant>().panels[&owner].expanded_image,
            Some(1)
        );
        step_image_preview(&owner, 1, cx);
        assert_eq!(
            cx.global::<Assistant>().panels[&owner].expanded_image,
            Some(0)
        );
        close_image_preview(&owner, cx);
        assert_eq!(cx.global::<Assistant>().panels[&owner].expanded_image, None);
    });

    // Wide, Reasoning is a column beside the list. Below Stable's 640 px it
    // stacks under the list, in a popup as wide as its rows.
    visual.update(|window, cx| open_picker(&owner, window, cx));
    let picker_at = |visual: &mut gpui::VisualTestContext, width: f32, height: f32| {
        visual.simulate_resize(gpui::size(gpui::px(width), gpui::px(height)));
        // The popover follows the trigger's bounds from the frame before.
        for _ in 0..2 {
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        [
            "assistant-model-picker-popover-content",
            "assistant-picker-list-and-rail",
            "assistant-picker-effort-column",
        ]
        .map(|part| visual.debug_bounds(part).unwrap())
    };

    let [_, list, effort] = picker_at(visual, 1100., 760.);
    assert!(effort.left() >= list.right());

    for height in [760., 420.] {
        let [popup, list, effort] = picker_at(visual, 600., height);
        assert!(effort.top() >= list.bottom());
        assert!(popup.size.width < gpui::px(404.), "{popup:?}");
        assert!(popup.top() >= gpui::px(0.) && popup.right() <= gpui::px(600.));
        assert!(list.size.height > gpui::px(0.) && effort.size.height > gpui::px(0.));
        assert!(effort.bottom() <= popup.bottom());
    }

    // A client-decorated Linux window adds a 20 px shadow margin on each side,
    // so a 600 px window measures 640 px. It still stacks.
    #[cfg(target_os = "linux")]
    {
        let handle = visual.update(|window, _| window.window_handle());
        visual.simulate_window_decorations_change(
            handle,
            gpui::Decorations::Client {
                tiling: gpui::Tiling::default(),
            },
        );
        let [_, list, effort] = picker_at(visual, 640., 800.);
        assert!(effort.top() >= list.bottom());
    }
}

#[test]
fn error_notice_classification_matches_stable() {
    use super::timeline::{ErrorAction, classify_error_notice};
    use crate::assistant::chat::Notice;

    // Track A's nodeMissing and install/model failures offer Change model.
    let node_missing = Notice::new(
        "dialogs.agentAssistant.nodeMissing",
        &[("provider", "Codex")],
    );
    assert_eq!(
        classify_error_notice(&node_missing, "Node.js is required to run Codex."),
        Some(ErrorAction::ChangeModel)
    );
    let codex_missing = Notice::new("dialogs.agentAssistant.codexMissing", &[]);
    assert_eq!(
        classify_error_notice(&codex_missing, "Codex not found"),
        Some(ErrorAction::ChangeModel)
    );
    let model_err = Notice::new(
        "dialogs.agentAssistant.providerReported",
        &[("provider", "Codex"), ("detail", "model_not_found: gpt-99")],
    );
    assert_eq!(
        classify_error_notice(&model_err, "Codex reported: model_not_found: gpt-99"),
        Some(ErrorAction::ChangeModel)
    );

    // Transient provider failures offer Retry.
    let transient = Notice::new(
        "dialogs.agentAssistant.providerReported",
        &[("provider", "Codex"), ("detail", "HTTP 503 overloaded")],
    );
    assert_eq!(
        classify_error_notice(&transient, "Codex reported: HTTP 503 overloaded"),
        Some(ErrorAction::Retry)
    );

    // Non-error status notices render as muted notices, not error cards.
    let interrupted = Notice::new("assistant.interrupted", &[]);
    assert_eq!(classify_error_notice(&interrupted, "Interrupted"), None);
    let fresh_context = Notice::new("dialogs.agentAssistant.freshContext", &[]);
    assert_eq!(
        classify_error_notice(&fresh_context, "Started a fresh conversation."),
        None
    );
}

#[gpui::test]
fn provider_banner_dismisses_until_status_changes(cx: &mut gpui::TestAppContext) {
    use super::header::{dismiss_banner, render_provider_banner};
    use crate::assistant::{
        providers::{
            Driver, Instance,
            account::{Auth, Status as AccountStatus},
        },
        runtime::Catalog,
    };

    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        crate::ui::install(cx);
        runtime::install_with(None, false, Vec::new(), cx);
        let assistant = cx.global_mut::<Assistant>();
        assistant.instances = Some(vec![Instance {
            id: "codex".into(),
            driver: Driver::Codex,
            display_name: "Codex".into(),
            accent_color: None,
            enabled: true,
            binary_path: None,
            home_path: None,
            shadow_home_path: None,
            launch_args: None,
            launch_args_secret: false,
            launch_args_blob: false,
            environment: Vec::new(),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            customized: true,
        }]);
        assistant.selected = Some("codex".into());
    });

    let owner = DocumentTab {
        tab: "tab-banner".into(),
        document: Some(1),
    };
    cx.update(|cx| {
        ensure(&owner, cx);
        let theme = Theme::new(false);

        // Routine checking stays silent on the start screen even after 300 ms.
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Checking);
        assert!(render_provider_banner(&owner, None, theme, cx).is_none());
        cx.global_mut::<Assistant>()
            .checking_delay
            .force_elapsed_for_test(crate::ui::motion::LOADING_REVEAL_DELAY);
        assert!(render_provider_banner(&owner, None, theme, cx).is_none());

        // An explicit retry check shows the Checking notice immediately.
        cx.global_mut::<Assistant>()
            .panels
            .get_mut(&owner)
            .unwrap()
            .checking_requested = true;
        assert!(render_provider_banner(&owner, None, theme, cx).is_some());
        cx.global_mut::<Assistant>()
            .panels
            .get_mut(&owner)
            .unwrap()
            .checking_requested = false;

        // Failed state renders alert card and disables presets until resolved.
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Failed("CLI exited".into()));
        assert!(provider_disabled_reason(&owner, true, cx).is_some());
        assert!(render_provider_banner(&owner, None, theme, cx).is_some());
        dismiss_banner(&owner, "codex:failed:CLI exited".into(), cx);
        let dismissed = cx.global::<Assistant>().panels[&owner]
            .dismissed_banner
            .clone();
        assert!(render_provider_banner(&owner, dismissed.as_deref(), theme, cx).is_none());

        // Reopening the panel (recheck_on_return) keeps the dismissed banner hidden when the
        // same failure remains; a changed failure brings it back.
        runtime::recheck_on_return(cx);
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Failed("CLI exited".into()));
        let dismissed_after_reopen = cx.global::<Assistant>().panels[&owner]
            .dismissed_banner
            .clone();
        assert!(
            render_provider_banner(&owner, dismissed_after_reopen.as_deref(), theme, cx).is_none()
        );

        // A new failure detail causes the banner to reappear.
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Failed("Different error".into()));
        assert!(
            render_provider_banner(&owner, dismissed_after_reopen.as_deref(), theme, cx).is_some()
        );

        // Ready state hides the banner and re-enables presets.
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Ready(Vec::new()));
        assert!(provider_disabled_reason(&owner, true, cx).is_none());
        assert!(render_provider_banner(&owner, None, theme, cx).is_none());

        // The program is there without a login: said before a question is written, and Send waits.
        let reason = |cx: &App| provider_disabled_reason(&owner, true, cx);
        assert_eq!(reason(cx), None);
        let mut status = AccountStatus {
            version: None,
            auth: Auth::SignedOut,
            email: None,
            program: None,
            home: None,
            checked: std::time::Instant::now(),
        };
        let mut set = |auth: Auth, cx: &mut App| {
            status.auth = auth;
            let statuses = &mut cx.global_mut::<Assistant>().statuses;
            statuses.insert("codex".into(), status.clone());
        };
        set(Auth::SignedOut, cx);
        assert!(render_provider_banner(&owner, None, theme, cx).is_some());
        let dismissed = Some("codex:signed-out");
        assert!(render_provider_banner(&owner, dismissed, theme, cx).is_none());
        assert_eq!(
            reason(cx).as_deref(),
            Some("Sign in to this instance to send a message.")
        );
        let codex = selected_instance(&owner, cx).unwrap();
        assert!(
            sign_in_needed(&codex, cx)
                .unwrap()
                .contains("`codex login`")
        );
        // While it is checked again, and once a login is there, nothing stands in the way.
        set(Auth::SignedIn(None), cx);
        assert!(render_provider_banner(&owner, None, theme, cx).is_none());
        assert_eq!(reason(cx), None);
        set(Auth::SignedOut, cx);
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Checking);
        assert_eq!(reason(cx), None);
    });
}

#[gpui::test]
fn send_and_preset_wait_for_hidden_check_then_deliver_or_show_failure_and_retry(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::{
        providers::{
            Driver, Instance,
            account::{Auth, Status as AccountStatus},
        },
        runtime::Catalog,
    };

    let dir = tempfile::tempdir().unwrap();
    let pdf_path = dir.path().join("sample.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let options = crate::viewport::Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let viewer_options = options.clone();
    cx.update(|cx| {
        crate::field::install(cx);
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        crate::workspace::session::install(None, None, recent, options, (800., 600.), cx);
        crate::shell::install(cx);
        runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
        runtime::disconnect_provider_events(cx);
        let assistant = cx.global_mut::<Assistant>();
        assistant.instances = Some(vec![Instance {
            id: "codex".into(),
            driver: Driver::Codex,
            display_name: "Codex".into(),
            accent_color: None,
            enabled: true,
            binary_path: Some(dir.path().join("missing-provider-binary")),
            home_path: None,
            shadow_home_path: None,
            launch_args: None,
            launch_args_secret: false,
            launch_args_blob: false,
            environment: Vec::new(),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            customized: true,
        }]);
        assistant.selected = Some("codex".into());
        assistant.catalogs.insert("codex".into(), Catalog::Checking);
    });

    let opened = cx.update(|cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .inert_pdf(pdf_path.clone(), page)
    });
    struct WaitHost {
        viewer: Entity<Viewer>,
    }
    impl gpui::Render for WaitHost {
        fn render(
            &mut self,
            _: &mut Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            div().size_full()
        }
    }
    let (host, visual) = cx.add_window_view(move |window, cx| {
        let seed = crate::viewport::TabSeed {
            tab_id: Some("tab-wait".into()),
            initial: Some(Ok(opened)),
            ..Default::default()
        };
        let viewer = cx.new(|cx| Viewer::tab(viewer_options, seed, window, cx));
        WaitHost { viewer }
    });

    visual.update(|window, cx| {
        let viewer = host.read(cx).viewer.clone();
        let owner = DocumentTab::of("tab-wait".into(), viewer.read(cx), cx);
        ensure(&owner, cx);
        set_open(&owner, Some(&viewer), true, window, cx);
        let theme = Theme::new(false);

        // Routine checking is silent until the user sends or picks a preset.
        assert!(header::render_provider_banner(&owner, None, theme, cx).is_none());

        // Sending while checking queues the message, preserves the draft, and reveals "Checking…".
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "Keep this draft if check fails", window, cx);
        });
        let target = Target {
            owner: owner.clone(),
            viewer: viewer.clone(),
        };
        send(&target, window, cx);
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .pending_send
                .is_some()
        );
        assert_eq!(
            field.read(cx).entry(),
            Some("Keep this draft if check fails"),
            "draft stays intact while waiting on the check"
        );
        assert!(
            header::render_provider_banner(&owner, None, theme, cx).is_some(),
            "waiting send must show Checking…"
        );
        let key = key_of(&target, cx).unwrap().0;
        assert!(
            cx.global::<Assistant>()
                .chats
                .as_ref()
                .and_then(|c| c.get(&key))
                .is_none(),
            "nothing is sent before the check finishes"
        );

        // When the check fails, the queued send is dropped, the draft stays, and presets disable.
        runtime::finish_probe(
            "codex",
            AccountStatus {
                version: None,
                auth: Auth::Unknown,
                email: None,
                program: None,
                home: None,
                checked: std::time::Instant::now(),
            },
            Catalog::Failed("Provider binary missing".into()),
            cx,
        );
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .pending_send
                .is_none()
        );
        assert_eq!(
            field.read(cx).entry(),
            Some("Keep this draft if check fails")
        );
        assert!(provider_disabled_reason(&owner, true, cx).is_some());
        assert!(
            cx.global::<Assistant>()
                .chats
                .as_ref()
                .and_then(|c| c.get(&key))
                .is_none()
        );

        // Pressing a preset while checking waits, then delivers once the check succeeds.
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Checking);
        send_preset(
            &target,
            text(cx, "assistant.presetDoBothDescription"),
            PresetKind::DoBoth,
            window,
            cx,
        );
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .pending_send
                .is_some()
        );
        assert!(header::render_provider_banner(&owner, None, theme, cx).is_some());

        runtime::finish_probe(
            "codex",
            AccountStatus {
                version: None,
                auth: Auth::SignedIn(None),
                email: None,
                program: None,
                home: None,
                checked: std::time::Instant::now(),
            },
            Catalog::Ready(Vec::new()),
            cx,
        );
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .pending_send
                .is_none()
        );
        let convo = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .and_then(|c| c.get(&key))
            .expect("queued preset must be sent once the check succeeds");
        assert_eq!(convo.messages[0].text, "Number pages and add bookmarks");
        // The provider failed after the preset was dispatched. Retry must retain
        // the exact prompt and save restriction, not infer it from the label.
        let expected = format!(
            "{}\n\n{}",
            convo.messages[0].text,
            preset_workflow(PresetKind::DoBoth)
        );
        assert!(cx.global_mut::<Assistant>().chats.as_mut().unwrap().apply(
            crate::assistant::chat::Tagged {
                key: key.clone(),
                generation: 1,
                event: Ok(crate::assistant::providers::Event::Failed("Timeout".into())),
            },
        ));
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("codex".into(), Catalog::Checking);
        super::composer::retry_last(&target, 1, window, cx);
        let retried = &cx.global::<Assistant>().panels[&owner]
            .pending_send
            .as_ref()
            .unwrap()
            .outgoing;
        assert_eq!(retried.shown, "Number pages and add bookmarks");
        assert_eq!(retried.text, expected);
        assert!(retried.leave_unsaved);
        assert_eq!(
            field.read(cx).entry(),
            Some("Keep this draft if check fails")
        );
    });
}

#[gpui::test]
fn start_screen_presets_wrap_at_320_in_german_and_expose_do_both_accessible_name(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::{
        providers::{Driver, Instance},
        runtime::Catalog,
    };

    let dir = tempfile::tempdir().unwrap();
    let pdf_path = dir.path().join("book.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\n").unwrap();
    let page = crate::layout::PageBox {
        view_box: [0., 0., 612., 792.],
        rotation: 0,
        user_unit: 1.,
    };
    let options = crate::viewport::Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let viewer_options = options.clone();
    cx.update(|cx| {
        crate::field::install(cx);
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        Settings::set_preference(PreferenceEdit::AssistantWidth(320.0), cx);
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        crate::workspace::session::install(None, None, recent, options, (1000., 700.), cx);
        crate::shell::install(cx);
        let de = crate::shell::catalog::language("de");
        Settings::set_preference(PreferenceEdit::Locale(de), cx);
        runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
        let assistant = cx.global_mut::<Assistant>();
        assistant.instances = Some(vec![Instance {
            id: "codex".into(),
            driver: Driver::Codex,
            display_name: "Codex".into(),
            accent_color: None,
            enabled: true,
            binary_path: None,
            home_path: None,
            shadow_home_path: None,
            launch_args: None,
            launch_args_secret: false,
            launch_args_blob: false,
            environment: Vec::new(),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            customized: true,
        }]);
        assistant.selected = Some("codex".into());
        assistant
            .catalogs
            .insert("codex".into(), Catalog::Ready(Vec::new()));
    });

    let opened = cx.update(|cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .inert_pdf(pdf_path.clone(), page)
    });
    struct StartHost {
        viewer: Entity<Viewer>,
    }
    impl gpui::Render for StartHost {
        fn render(
            &mut self,
            window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let mounted = mount(Some("tab-de".into()), Some(self.viewer.clone()), window, cx);
            div()
                .size_full()
                .flex()
                .justify_end()
                .children(mounted.map(|(el, _)| el))
        }
    }
    let (host, visual) = cx.add_window_view(move |window, cx| {
        let seed = crate::viewport::TabSeed {
            tab_id: Some("tab-de".into()),
            initial: Some(Ok(opened)),
            ..Default::default()
        };
        let viewer = cx.new(|cx| Viewer::tab(viewer_options, seed, window, cx));
        StartHost { viewer }
    });
    visual.simulate_resize(gpui::size(px(1000.), px(700.)));
    visual.simulate_accessibility_activation();

    visual.update(|window, cx| {
        let viewer = host.read(cx).viewer.clone();
        let owner = DocumentTab::of("tab-de".into(), viewer.read(cx), cx);
        ensure(&owner, cx);
        set_open(&owner, Some(&viewer), true, window, cx);
        window.draw(cx).clear(cx);
    });

    let row = visual
        .debug_bounds("assistant-presets")
        .expect("preset row bounds");
    let b0 = visual
        .debug_bounds("add-bookmarks")
        .expect("add-bookmarks bounds");
    let b1 = visual
        .debug_bounds("number-pages")
        .expect("number-pages bounds");
    let b2 = visual.debug_bounds("do-both").expect("do-both bounds");

    for (name, b) in [("add-bookmarks", b0), ("number-pages", b1), ("do-both", b2)] {
        assert!(
            b.left() >= row.left() - px(1.) && b.right() <= row.right() + px(1.),
            "{name} {b:?} must stay inside 320px preset row {row:?}"
        );
    }
    assert!(
        b1.origin.y > b0.origin.y || b2.origin.y > b0.origin.y,
        "German presets at 320px must wrap onto a second row: {b0:?}, {b1:?}, {b2:?}"
    );

    visual.update(|window, cx| {
        let nodes = crate::ui::a11y_nodes(window);
        let expected_de = text(cx, "assistant.presetDoBothDescription");
        assert!(
            nodes
                .values()
                .any(|n| { n["aria"]["role"] == "Button" && n["aria"]["label"] == expected_de }),
            "Do both button must expose full localized accessible name {expected_de:?}: {nodes:?}"
        );
    });
}

/// One start of the app on `profile`, with a tab of a new window.
fn start(profile: &std::path::Path, cx: &mut gpui::TestAppContext) -> DocumentTab {
    let owner = DocumentTab {
        tab: "tab".into(),
        document: Some(1),
    };
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        crate::ui::install(cx);
        runtime::install_with(Some(profile.to_path_buf()), false, Vec::new(), cx);
        ensure(&owner, cx);
        runtime::load_instances(cx);
    });
    owner
}

/// The provider that gets this tab's next question, or why none does. Whatever holds a question back
/// is also said above the conversation.
fn receiver(owner: &DocumentTab, cx: &mut gpui::TestAppContext) -> Result<String, String> {
    cx.update(|cx| {
        if selected_instance(owner, cx).is_none() {
            find_all(cx);
        }
        if let Some(reason) = provider_disabled_reason(owner, true, cx) {
            let banner = header::render_provider_banner(owner, None, Theme::new(false), cx);
            assert!(banner.is_some(), "no word about: {reason}");
            return Err(reason);
        }
        Ok(selected_instance(owner, cx).unwrap().id)
    })
}

/// Ends the check of every provider that has none yet: it is there.
fn find_all(cx: &mut gpui::App) {
    let assistant = cx.global_mut::<Assistant>();
    for instance in assistant.instances.iter().flatten() {
        let catalog = assistant.catalogs.entry(instance.id.clone());
        catalog.or_insert(runtime::Catalog::Ready(Vec::new()));
    }
}

fn switch(id: &str, on: bool, cx: &mut gpui::TestAppContext) {
    cx.update(|cx| runtime::edit_instance(id, |i| i.enabled = on, cx))
        .unwrap();
}

/// A second Claude account, always under the same id.
fn add_work_account(cx: &mut gpui::TestAppContext) {
    let mut added = cx.update(|cx| {
        let mut work = cx.global::<Assistant>().instances.clone().unwrap()[1].clone();
        work.id = "claude_work".into();
        work.enabled = true;
        runtime::add_instance(work, Vec::new(), cx)
    });
    cx.run_until_parked();
    added.try_recv().unwrap().unwrap().unwrap();
}

const ASKED: &str = "Select or configure a provider instance in Settings.";

#[gpui::test]
fn the_chosen_provider_and_its_model_are_there_after_a_restart(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let owner = start(dir.path(), cx);
    cx.update(|cx| {
        runtime::select_instance(&owner, "claude".into(), cx);
        runtime::update_choice(&owner, "claude", cx, |choice| {
            choice.model = Some("claude-opus-5-6".into());
            choice.effort = Some("high".into());
        });
    });
    for _ in 0..2 {
        let owner = start(dir.path(), cx);
        assert_eq!(receiver(&owner, cx).unwrap(), "claude");
        cx.update(|cx| {
            // The models are not read yet, and the only known one is another.
            let mut claude = selected_instance(&owner, cx).unwrap();
            claude.custom_models = vec![("mine".into(), None)];
            let settings = runtime::settings_for(&owner, &claude, cx);
            assert_eq!(settings.model.as_deref(), Some("claude-opus-5-6"));
            assert_eq!(settings.effort.as_deref(), Some("high"));
        });
    }
}

#[gpui::test]
fn without_a_known_choice_the_user_is_asked(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let owner = start(dir.path(), cx);
    assert_eq!(receiver(&owner, cx), Err(ASKED.into()));
    // A tab of another window takes the first answer too.
    let other = DocumentTab {
        tab: "other window".into(),
        document: Some(2),
    };
    cx.update(|cx| {
        ensure(&other, cx);
        runtime::select_instance(&owner, "claude".into(), cx);
    });
    assert_eq!(receiver(&owner, cx).unwrap(), "claude");
    assert_eq!(receiver(&other, cx).unwrap(), "claude");

    // With one provider switched on there is nothing to ask.
    let dir = tempfile::tempdir().unwrap();
    let owner = start(dir.path(), cx);
    switch("codex", false, cx);
    assert_eq!(receiver(&owner, cx).unwrap(), "claude");
}

#[gpui::test]
fn a_chosen_provider_that_cannot_be_used_is_not_replaced(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let owner = start(dir.path(), cx);
    add_work_account(cx);
    cx.update(|cx| runtime::select_instance(&owner, "claude_work".into(), cx));
    assert_eq!(receiver(&owner, cx).unwrap(), "claude_work");

    switch("claude_work", false, cx);
    let off = Err("This instance is disabled in Settings.".to_owned());
    assert_eq!(receiver(&owner, cx), off);
    let owner = start(dir.path(), cx);
    assert_eq!(receiver(&owner, cx), off, "after a restart too");
    switch("claude_work", true, cx);
    assert_eq!(receiver(&owner, cx).unwrap(), "claude_work");

    // Without a login the question would only fail.
    cx.update(|cx| {
        let assistant = cx.global_mut::<Assistant>();
        let id = "claude_work".to_owned();
        assistant
            .catalogs
            .insert(id.clone(), runtime::Catalog::Ready(Vec::new()));
        let status = crate::assistant::providers::account::Status {
            version: None,
            auth: crate::assistant::providers::account::Auth::SignedOut,
            email: None,
            program: None,
            home: None,
            checked: std::time::Instant::now(),
        };
        assistant.statuses.insert(id, status);
    });
    assert_eq!(
        receiver(&owner, cx),
        Err("Sign in to this instance to send a message.".into())
    );

    // Leaving Settings with Assistant off must not restart account checks.
    // The previous sign-in requirement stays until a real refresh.
    cx.update(|cx| Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(false), cx));
    cx.update(runtime::recheck_on_return);
    assert_eq!(
        receiver(&owner, cx),
        Err("Sign in to this instance to send a message.".into())
    );

    // Removed while a tab shows it: neither the tab nor the next start takes another one.
    cx.update(|cx| {
        runtime::select_instance(&owner, "claude_work".into(), cx);
        runtime::remove_instance("claude_work", cx).unwrap();
    });
    assert_eq!(receiver(&owner, cx), Err(ASKED.into()));
    let owner = start(dir.path(), cx);
    assert_eq!(receiver(&owner, cx), Err(ASKED.into()));
}

#[gpui::test]
fn another_account_under_a_removed_id_is_not_the_chosen_one(cx: &mut gpui::TestAppContext) {
    let asked = || Err(ASKED.to_owned());
    // Chosen by the user, and used by itself as the only one switched on.
    for by_itself in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let owner = start(dir.path(), cx);
        let other = DocumentTab {
            tab: "other".into(),
            document: Some(2),
        };
        add_work_account(cx);
        cx.update(|cx| ensure(&other, cx));
        if by_itself {
            switch("codex", false, cx);
            switch("claude", false, cx);
        } else {
            cx.update(|cx| runtime::select_instance(&owner, "claude_work".into(), cx));
        }
        assert_eq!(receiver(&owner, cx).unwrap(), "claude_work");
        cx.update(|cx| runtime::remove_instance("claude_work", cx).unwrap());
        add_work_account(cx);
        assert_eq!(receiver(&owner, cx), asked(), "the tab that used it");
        assert_eq!(receiver(&other, cx), asked(), "a tab that followed it");

        let owner = start(dir.path(), cx);
        assert_eq!(receiver(&owner, cx), asked(), "after a restart");
        cx.update(|cx| runtime::select_instance(&owner, "claude_work".into(), cx));
        assert_eq!(receiver(&owner, cx).unwrap(), "claude_work");
        let owner = start(dir.path(), cx);
        assert_eq!(receiver(&owner, cx).unwrap(), "claude_work");
    }

    // Removing the default leaves both tabs needing a choice. Picking in B
    // must not redirect A's next message, even before it has a pending send.
    let dir = tempfile::tempdir().unwrap();
    let a = start(dir.path(), cx);
    let b = DocumentTab {
        tab: "other".into(),
        document: Some(2),
    };
    add_work_account(cx);
    cx.update(|cx| {
        ensure(&b, cx);
        runtime::select_instance(&a, "claude_work".into(), cx);
        runtime::remove_instance("claude_work", cx).unwrap();
        runtime::select_instance(&b, "codex".into(), cx);
    });
    assert_eq!(receiver(&b, cx).unwrap(), "codex");
    assert_eq!(receiver(&a, cx), asked());

    // The tab used another one than the last chosen: it asks, and the last choice stays.
    let dir = tempfile::tempdir().unwrap();
    let owner = start(dir.path(), cx);
    let other = DocumentTab {
        tab: "other".into(),
        document: Some(2),
    };
    add_work_account(cx);
    cx.update(|cx| {
        ensure(&other, cx);
        runtime::select_instance(&owner, "claude_work".into(), cx);
        runtime::select_instance(&other, "codex".into(), cx);
        runtime::remove_instance("claude_work", cx).unwrap();
    });
    add_work_account(cx);
    assert_eq!(receiver(&owner, cx), asked());
    assert_eq!(receiver(&other, cx).unwrap(), "codex");
}

#[gpui::test]
fn an_unreadable_choice_is_asked_for_and_not_guessed(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = models::Preferences::path(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{ broken").unwrap();
    let owner = start(dir.path(), cx);
    switch("codex", false, cx);
    assert_eq!(receiver(&owner, cx), Err(ASKED.into()));
    cx.update(|cx| runtime::select_instance(&owner, "claude".into(), cx));
    assert_eq!(receiver(&owner, cx).unwrap(), "claude");
    assert_eq!(std::fs::read(&path).unwrap(), b"{ broken");
}

#[gpui::test]
fn focused_composer_paste_keeps_cell_text_and_offers_explicit_image_paste(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{ClipboardEntry, ClipboardItem, ClipboardString, Image, ImageFormat};

    let dir = tempfile::tempdir().unwrap();
    let options = crate::viewport::Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let viewer_options = options.clone();
    cx.update(|cx| {
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        crate::ui::install(cx);
        let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        crate::workspace::session::install(None, None, recent, options, (1100., 760.), cx);
        runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
    });

    struct ComposerHost {
        viewer: Entity<Viewer>,
    }
    impl gpui::Render for ComposerHost {
        fn render(
            &mut self,
            window: &mut gpui::Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let mounted = mount(
                Some("tab-paste".into()),
                Some(self.viewer.clone()),
                window,
                cx,
            );
            div()
                .size_full()
                .flex()
                .justify_end()
                .when_some(mounted, |d, (el, _)| d.child(el))
        }
    }

    let (_, visual) = cx.add_window_view(move |window, cx| {
        let viewer = cx.new(|cx| {
            Viewer::tab(
                viewer_options,
                crate::viewport::TabSeed {
                    tab_id: Some("tab-paste".into()),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        ComposerHost { viewer }
    });

    let owner = DocumentTab {
        tab: "tab-paste".into(),
        document: None,
    };
    let mut valid_png = Vec::new();
    image::RgbImage::new(2, 2)
        .write_to(
            &mut std::io::Cursor::new(&mut valid_png),
            image::ImageFormat::Png,
        )
        .unwrap();
    let mixed = |text: &str, bytes: Vec<u8>| ClipboardItem {
        entries: vec![
            ClipboardEntry::String(ClipboardString::new(text.into())),
            ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, bytes)),
        ],
    };

    let field = visual.update(|window, cx| {
        ensure(&owner, cx);
        set_open(&owner, None, true, window, cx);
        window.draw(cx).clear(cx);
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        window.focus(&field.focus_handle(cx), cx);
        field.update(cx, |f, cx| {
            f.set_text("keep old tail", window, cx);
            f.select_range_for_test(5, 8, window, cx);
        });
        field
    });

    // 1. Spreadsheet range (plain text + valid PNG preview): ordinary Paste replaces
    // the selection with text without attaching the preview or sending.
    visual.update(|_, cx| cx.write_to_clipboard(mixed("A1\tB1", valid_png.clone())));
    visual.dispatch_action(crate::field::Paste);
    visual.update(|_, cx| {
        assert_eq!(field.read(cx).text(), "keep A1\tB1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert!(panel.images.is_empty());
        assert_eq!(panel.error, None);
    });

    // 2. Broken preview beside text: ordinary Paste still replaces selection with text
    // and never surfaces a spurious image error.
    visual.update(|window, cx| {
        field.update(cx, |f, cx| f.select_range_for_test(5, 10, window, cx));
        cx.write_to_clipboard(mixed("C1\tD1", b"broken".to_vec()));
    });
    visual.dispatch_action(crate::field::Paste);
    visual.update(|_, cx| {
        assert_eq!(field.read(cx).text(), "keep C1\tD1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert!(panel.images.is_empty());
        assert_eq!(panel.error, None);
    });

    // 3. Oversized preview beside text: ordinary Paste still inserts the text.
    visual.update(|window, cx| {
        field.update(cx, |f, cx| f.select_range_for_test(5, 10, window, cx));
        cx.write_to_clipboard(mixed(
            "E1\tF1",
            vec![0u8; crate::assistant::attachments::MAX_BYTES + 1],
        ));
    });
    visual.dispatch_action(crate::field::Paste);
    visual.update(|_, cx| {
        assert_eq!(field.read(cx).text(), "keep E1\tF1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert!(panel.images.is_empty());
        assert_eq!(panel.error, None);
    });

    // 4. Explicit PasteImage action attaches the picture from a mixed clipboard while
    // keeping prompt text intact.
    visual.update(|_, cx| {
        cx.write_to_clipboard(mixed("https://example.com/figure.png", valid_png.clone()));
    });
    visual.dispatch_action(crate::shell::commands::PasteImage);
    visual.update(|window, cx| {
        assert_eq!(field.read(cx).text(), "keep E1\tF1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.images.len(), 1);
        assert_eq!(panel.error, None);
        window.draw(cx).clear(cx);
    });

    // 5. Explicit image-only footer button attaches from a mixed clipboard without
    // modifying the prompt text.
    let button_bounds = visual
        .debug_bounds("icon-button:assistant-paste-image")
        .expect("assistant-paste-image footer button must be rendered");
    visual.simulate_click(button_bounds.center(), gpui::Modifiers::none());
    visual.update(|window, cx| {
        assert_eq!(field.read(cx).text(), "keep E1\tF1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.images.len(), 2);
        assert_eq!(panel.error, None);
        window.focus(&field.focus_handle(cx), cx);
    });

    // 6. Image-only clipboard on ordinary Paste still attaches valid images and keeps
    // refusal feedback for broken images without touching prompt text.
    visual.update(|_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
            ImageFormat::Png,
            valid_png.clone(),
        )));
    });
    visual.dispatch_action(crate::field::Paste);
    visual.update(|_, cx| {
        assert_eq!(field.read(cx).text(), "keep E1\tF1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.images.len(), 3);
        assert_eq!(panel.error, None);
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
            ImageFormat::Png,
            b"broken".to_vec(),
        )));
    });
    visual.dispatch_action(crate::field::Paste);
    visual.update(|_, cx| {
        assert_eq!(field.read(cx).text(), "keep E1\tF1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.images.len(), 3);
        assert_eq!(panel.error.as_deref(), Some("Could not read Image 4."));
    });

    // 7. Decisive R88-1 case: with MAX_IMAGES (8) already attached, ordinary Paste of
    // mixed text + valid PNG inserts the text into the selection instead of losing it
    // to the limit refusal; explicit PasteImage still reports the limit refusal.
    visual.update(|window, cx| {
        cx.write_to_clipboard(ClipboardItem::new_image(&Image::from_bytes(
            ImageFormat::Png,
            valid_png.clone(),
        )));
        while cx.global::<Assistant>().panels[&owner].images.len()
            < crate::assistant::attachments::MAX_IMAGES
        {
            assert!(paste_image(&owner, cx));
        }
        cx.global_mut::<Assistant>()
            .panels
            .get_mut(&owner)
            .unwrap()
            .error = None;
        field.update(cx, |f, cx| f.select_range_for_test(5, 10, window, cx));
        cx.write_to_clipboard(mixed("G1\tH1", valid_png.clone()));
    });
    visual.dispatch_action(crate::field::Paste);
    visual.update(|_, cx| {
        assert_eq!(field.read(cx).text(), "keep G1\tH1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(
            panel.images.len(),
            crate::assistant::attachments::MAX_IMAGES
        );
        assert_eq!(panel.error, None);
    });

    visual.dispatch_action(crate::shell::commands::PasteImage);
    visual.update(|_, cx| {
        assert_eq!(field.read(cx).text(), "keep G1\tH1 tail");
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(
            panel.images.len(),
            crate::assistant::attachments::MAX_IMAGES
        );
        assert!(
            panel.error.is_some(),
            "explicit PasteImage over limit must report refusal"
        );
    });
}

fn open_test_picker(owner: &DocumentTab, visual: &mut gpui::VisualTestContext, enabled: bool) {
    use crate::assistant::{
        providers::{Driver, Instance},
        runtime::Catalog,
    };
    visual.simulate_accessibility_activation();
    visual.update(|window, cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.profile = None;
        let mut instance = Instance::slot(Driver::Codex, "codex");
        instance.enabled = enabled;
        assistant.instances = Some(vec![instance]);
        let models = models::codex(&serde_json::json!({"data":[
            {"id":"first", "displayName":"First", "isDefault":true, "defaultReasoningEffort":"high",
             "supportedReasoningEfforts":[{"reasoningEffort":"high"},{"reasoningEffort":"custom","label":"From provider"}]},
            {"id":"second","displayName":"Second"}
        ]})).unwrap();
        assistant.catalogs.insert("codex".into(), Catalog::Ready(models));
        window.draw(cx).clear(cx);
        let trigger = cx.global::<Assistant>().panels[owner].picker_state.trigger_focus.clone();
        window.focus(&trigger, cx);
        window.draw(cx).clear(cx);
    });
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            cx.global::<Assistant>().panels[owner]
                .picker_search
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        );
    });
}

#[gpui::test]
fn chooser_without_providers_can_leave_search(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, _, _host, visual) = setup_send_harness(cx, "empty-rail");
    open_test_picker(&owner, visual, false);
    visual.simulate_keystrokes("left");
    visual.update(|window, cx| {
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .picker_search
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
        );
    });
    visual.simulate_keystrokes("shift-tab");
    visual.run_until_parked();
    visual.update(|window, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert!(panel.picker_state.trigger_focus.is_focused(window));
        assert!(!panel.popover.read(cx).is_open());
    });
}

#[gpui::test]
fn chooser_arrows_announce_the_model_enter_will_pick(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, _, _host, visual) = setup_send_harness(cx, "spoken-model");
    visual.update(|window, cx| {
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "unsent draft", window, cx)
        });
    });
    open_test_picker(&owner, visual, true);
    visual.simulate_keystrokes("down");
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let tree: serde_json::Value =
            serde_json::from_str(&window.debug_a11y_tree_json().unwrap()).unwrap();
        let focus = tree["gpui_focus"].as_str().expect("search focus");
        assert_eq!(tree["nodes"][focus]["aria"]["role"], "TextInput");
        assert!(tree["nodes"].as_object().unwrap().values().any(|node| {
            let aria = &node["aria"];
            aria["role"] == "Status"
                && aria["label"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("Second,"))
                && aria["value"] == aria["label"]
        }));
        assert_ne!(
            runtime::choice_for(&owner, "codex", cx).model.as_deref(),
            Some("second")
        );
    });
    visual.simulate_keystrokes("enter");
    visual.update(|_, cx| {
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .text(),
            "unsent draft"
        );
        assert_eq!(
            runtime::choice_for(&owner, "codex", cx).model.as_deref(),
            Some("second")
        )
    });
}

#[gpui::test]
fn chooser_tab_paints_the_unhighlighted_favorite_button(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, _, _host, visual) = setup_send_harness(cx, "visible-star");
    open_test_picker(&owner, visual, true);
    visual.simulate_keystrokes("tab tab");
    visual.run_until_parked();
    let bounds = visual.debug_bounds("assistant-picker-star-1").unwrap();
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let rect = bounds.scale(window.scale_factor());
        assert!(
            window
                .painted_quads()
                .iter()
                .any(|q| q.bounds == rect && q.background.as_solid().is_some_and(|c| c.a > 0.))
        );
    });
    crate::ui::switch::tests::activate_key(visual, "space");
    visual.update(|_, cx| assert!(runtime::is_favorite("codex", "second", cx)));
}

#[gpui::test]
fn chooser_paste_leaves_the_draft_alone(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, _, _host, visual) = setup_send_harness(cx, "picker-paste");
    open_test_picker(&owner, visual, true);
    visual.update(|_, cx| {
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png,
        )));
    });
    let paste = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    };
    visual.simulate_keystrokes(paste);
    visual.update(|_, cx| {
        assert!(
            cx.global::<Assistant>().panels[&owner].images.is_empty(),
            "search pasted into message"
        )
    });
    visual.update(|window, cx| {
        picker::close_picker(&owner, true, window, cx);
        focus_composer(&owner, window, cx);
        window.draw(cx).clear(cx);
    });
    visual.simulate_keystrokes(paste);
    visual.update(|_, cx| assert_eq!(cx.global::<Assistant>().panels[&owner].images.len(), 1));
}

#[gpui::test]
fn chooser_search_name_tracks_the_current_language(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, _, _host, visual) = setup_send_harness(cx, "picker-name");
    visual.update(|_, cx| {
        Settings::set_preference(
            PreferenceEdit::Locale(crate::shell::catalog::language("ru")),
            cx,
        )
    });
    open_test_picker(&owner, visual, true);
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let nodes = crate::ui::a11y_nodes(window);
        assert!(
            nodes
                .values()
                .any(|n| n["aria"]["role"] == "TextInput" && n["aria"]["label"] == "Поиск моделей")
        );
    });
}

#[gpui::test]
fn chooser_localizes_effort_and_keeps_the_wire_value(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, _, _host, visual) = setup_send_harness(cx, "picker-effort");
    open_test_picker(&owner, visual, true);
    for (lang, high) in [
        ("en", "High"),
        ("de", "Hoch"),
        ("es", "Alto"),
        ("fr", "Élevé"),
        ("it", "Alto"),
        ("nl", "Hoog"),
        ("pt", "Alto"),
        ("pt-BR", "Alto"),
        ("ru", "Высокий"),
    ] {
        visual.update(|window, cx| {
            Settings::set_preference(
                PreferenceEdit::Locale(crate::shell::catalog::language(lang)),
                cx,
            );
            window.draw(cx).clear(cx);
            let nodes = crate::ui::a11y_nodes(window);
            for expected in [high, "From provider"] {
                assert!(
                    nodes
                        .values()
                        .any(|n| n["aria"]["role"] == "RadioButton"
                            && n["aria"]["label"] == expected),
                    "{lang}: {expected}"
                );
            }
            let inst = selected_instance(&owner, cx).unwrap();
            assert_eq!(
                runtime::settings_for(&owner, &inst, cx).effort.as_deref(),
                Some("high")
            );
        });
    }
}

fn setup_send_harness<'a>(
    cx: &'a mut gpui::TestAppContext,
    tab_name: &str,
) -> (
    tempfile::TempDir,
    DocumentTab,
    Key,
    Entity<SendFocusHost>,
    &'a mut gpui::VisualTestContext,
) {
    use crate::assistant::{
        chat::{Chats, Environment},
        providers::Driver,
        scope::Scopes,
        secrets,
        shell_environment::ShellEnvironment,
    };
    use futures::channel::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let pdf_path = dir.path().join("sample.pdf");
    std::fs::write(&pdf_path, crate::whiteboard::build_blank_pdf(1)).unwrap();
    let revision = crate::engine::file_revision(&pdf_path).unwrap();
    let options = crate::viewport::Options {
        pilot: false,
        file: None,
        tile: 512,
        log: None,
        cycles: None,
        script: Vec::new(),
        pause: std::time::Duration::ZERO,
        edits: None,
        memory: None,
    };
    let viewer_options = options.clone();
    cx.update(|cx| {
        crate::field::install(cx);
        bind(cx);
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        crate::ui::install(cx);
        crate::application::install_test_workspace(cx);
        let recent = crate::workspace::recent::Recent::load(None, false).unwrap();
        crate::workspace::session::install(None, None, recent, options, (900., 640.), cx);
        runtime::install_with(Some(dir.path().to_path_buf()), false, Vec::new(), cx);
        runtime::load_instances(cx);
    });
    let opened = cx.update(|cx| {
        cx.global::<crate::workspace::session::Session>()
            .readers
            .inert_pdf(
                pdf_path.clone(),
                crate::layout::PageBox {
                    view_box: [0., 0., 612., 792.],
                    rotation: 0,
                    user_unit: 1.,
                },
            )
    });
    let tab_id = tab_name.to_owned();
    let (host, visual) = cx.add_window_view(move |window, cx| {
        let shared = cx.new(|cx| {
            crate::workspace::document::SharedDocument::new(pdf_path.clone(), revision, None, cx)
        });
        let viewer = cx.new(|cx| {
            Viewer::tab(
                viewer_options,
                crate::viewport::TabSeed {
                    tab_id: Some(tab_id.clone()),
                    initial: Some(Ok(opened)),
                    shared: Some(shared),
                    ..Default::default()
                },
                window,
                cx,
            )
        });
        let other_field = cx.new(|cx| Field::inline_search("other", "Other field".into(), cx));
        let focus_lost = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let lost_counter = focus_lost.clone();
        let _on_focus_lost = cx.on_focus_lost(window, move |_, _, _| {
            lost_counter.set(lost_counter.get() + 1);
        });
        SendFocusHost {
            tab: tab_id,
            viewer,
            other_field,
            focus_lost,
            _on_focus_lost,
        }
    });
    visual.run_until_parked();

    let (owner, key) = visual.update(|window, cx| {
        let viewer = host.read(cx).viewer.clone();
        let owner = DocumentTab::of(tab_name.to_owned(), viewer.read(cx), cx);
        assert!(owner.document.is_some());
        ensure(&owner, cx);
        runtime::select_instance(&owner, "codex".into(), cx);
        set_open(&owner, Some(&viewer), true, window, cx);

        let path = dir.path().to_path_buf();
        let env = std::sync::Arc::new(Environment {
            secrets: secrets::Store::open(&path, secrets::system()),
            profile: Some(path.clone()),
            cwd: path,
            shell: std::sync::Arc::new(ShellEnvironment::new(Vec::new())),
            server_url: Box::new(|| Err("unused".into())),
        });
        let (send, _recv) = mpsc::unbounded();
        let mut chats = Chats::new(Scopes::default(), env, send);
        let key = Key {
            instance: "codex".into(),
            owner: owner.clone(),
        };
        let conversation = chats.open_for_test(&key, Driver::Codex);
        conversation.status = Status::Idle;
        let assistant = cx.global_mut::<Assistant>();
        assistant.selected = Some("codex".into());
        assistant.chats = Some(chats);
        (owner, key)
    });
    (dir, owner, key, host, visual)
}

struct SendFocusHost {
    tab: String,
    viewer: Entity<Viewer>,
    other_field: Entity<Field>,
    focus_lost: std::rc::Rc<std::cell::Cell<usize>>,
    _on_focus_lost: gpui::Subscription,
}

impl gpui::Render for SendFocusHost {
    fn render(
        &mut self,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        let mounted = mount(
            Some(self.tab.clone()),
            Some(self.viewer.clone()),
            window,
            cx,
        );
        div()
            .size_full()
            .flex()
            .flex_row()
            .justify_between()
            .child(div().w(px(200.)).p_2().child(self.other_field.clone()))
            .children(mounted.map(|(element, _)| element))
    }
}

#[gpui::test]
fn disabled_send_button_offers_neither_click_nor_focus(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, _key, _host, visual) = setup_send_harness(cx, "tab-send-a11y");
    visual.simulate_accessibility_activation();

    let send_a11y = |visual: &mut gpui::VisualTestContext, expected_label: &str| {
        visual.update(|window, cx| {
            window.draw(cx).clear(cx);
            let nodes = crate::ui::a11y_nodes(window);
            let node = nodes
                .values()
                .find(|node| {
                    node["aria"]["role"] == "Button" && node["aria"]["label"] == expected_label
                })
                .unwrap_or_else(|| {
                    panic!(
                        "missing Button with label {expected_label:?} in {:?}",
                        nodes
                            .values()
                            .map(|n| (
                                &n["aria"]["role"],
                                &n["aria"]["label"],
                                &n["aria"]["on_action"],
                            ))
                            .collect::<Vec<_>>()
                    )
                });
            let offers = |name: &str| {
                node["aria"]["on_action"]
                    .as_array()
                    .is_some_and(|actions| actions.iter().any(|action| action == name))
            };
            (offers("Click"), offers("Focus"))
        })
    };

    // Empty draft: Send button must report disabled and offer neither Click nor Focus.
    let empty_label = visual.update(|_, cx| text(cx, "assistant.emptyDraft"));
    assert_eq!(send_a11y(visual, &empty_label), (false, false));

    // Typing a draft enables Send: not disabled, and offers both Click and Focus.
    visual.update(|window, cx| {
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "Summarize page 2", window, cx);
        });
    });
    let send_label = visual.update(|_, cx| text(cx, "assistant.send"));
    assert_eq!(send_a11y(visual, &send_label), (true, true));
}

#[gpui::test]
fn waiting_revisions_share_the_image_limit_and_leave_excess_in_the_composer(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::{attachments::MAX_IMAGES, chat::Outgoing};
    let (_dir, owner, key, host, visual) = setup_send_harness(cx, "tab-queue");
    visual.update(|window, cx| {
        let target = Target {
            owner: owner.clone(),
            viewer: host.read(cx).viewer.clone(),
        };
        let (_, mut earlier) = key_of(&target, cx).unwrap();
        earlier.content = Some("before edit".into());
        let instance = selected_instance(&owner, cx).unwrap();
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png,
        )));
        assert!(paste_image(&owner, cx));
        let panel = &cx.global::<Assistant>().panels[&owner];
        let field = panel.field.clone();
        let outgoing = Outgoing {
            leave_unsaved: false,
            text: "earlier".into(),
            shown: "earlier".into(),
            images: vec![panel.images[0].attachment.clone(); MAX_IMAGES - 1],
            settings: Default::default(),
        };
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        chats.open_for_test(&key, instance.driver).status = Status::Streaming;
        chats.send(&key, &instance, 1, earlier, outgoing).unwrap();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "last allowed", window, cx)
        });
        send(&target, window, cx);
        assert!(cx.global::<Assistant>().panels[&owner].images.is_empty());
        assert!(paste_image(&owner, cx));
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "keep me", window, cx)
        });
        send(&target, window, cx);
        let assistant = cx.global::<Assistant>();
        let panel = &assistant.panels[&owner];
        assert_eq!(field.read(cx).text(), "keep me");
        assert_eq!(panel.images.len(), 1);
        assert!(panel.error.is_some());
        assert_eq!(
            assistant
                .chats
                .as_ref()
                .unwrap()
                .get(&key)
                .unwrap()
                .queued(),
            ["earlier", "last allowed"]
        );
    });
}

#[gpui::test]
fn enter_during_ime_preserves_the_draft_and_attachment(cx: &mut gpui::TestAppContext) {
    let (_dir, owner, key, _host, visual) = setup_send_harness(cx, "tab-ime");
    // Starting an IME composition with an attached image disables Send again.
    // Put conversation in Streaming so a real Enter keystroke would steer if not blocked.
    visual.update(|window, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let conversation = chats.open_for_test(&key, crate::assistant::providers::Driver::Codex);
        conversation.status = Status::Streaming;

        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png,
        )));
        assert!(paste_image(&owner, cx));
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        let field_focus = field.read(cx).focus_handle(cx);
        field.update(cx, |field, cx| {
            field.clear_text(cx);
            field.replace_and_mark_text_in_range(None, "かん", None, window, cx);
        });
        window.focus(&field_focus, cx);
    });
    visual.update(|window, cx| window.draw(cx).clear(cx));

    // Dispatch a real Enter keystroke while composing: must neither send nor insert a newline.
    visual.simulate_keystrokes("enter");
    visual.update(|_, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert!(panel.field.read(cx).is_composing());
        assert_eq!(panel.field.read(cx).text(), "かん");
        assert_eq!(panel.images.len(), 1);
        let conversation = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .unwrap()
            .get(&key)
            .unwrap();
        assert!(conversation.queued().is_empty());
    });

    // Committing the IME text and pressing Enter through the same keybinding sends cleanly.
    visual.update(|window, cx| {
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "漢", window, cx);
        });
        window.draw(cx).clear(cx);
    });
    visual.simulate_keystrokes("enter");
    visual.update(|window, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.field.read(cx).text(), "");
        assert!(panel.images.is_empty());
        assert!(panel.field.read(cx).focus_handle(cx).is_focused(window));
        let conversation = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .unwrap()
            .get(&key)
            .unwrap();
        assert_eq!(conversation.queued(), vec!["漢"]);
    });
}

#[gpui::test]
fn action_button_focus_stays_in_panel_and_mouse_send_preserves_other_focus(
    cx: &mut gpui::TestAppContext,
) {
    let (_dir, owner, key, host, visual) = setup_send_harness(cx, "tab-send-focus");

    // 1. Mouse click on Send while another field is focused must send without stealing focus.
    visual.update(|window, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let conversation = chats.open_for_test(&key, crate::assistant::providers::Driver::Codex);
        conversation.status = Status::Streaming;
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "steer from mouse", window, cx);
        });
        let other_focus = host.read(cx).other_field.read(cx).focus_handle(cx);
        window.focus(&other_focus, cx);
        window.draw(cx).clear(cx);
        host.read(cx).focus_lost.set(0);
    });
    let send_bounds = visual
        .debug_bounds("assistant-send")
        .expect("Send button should render");
    visual.simulate_click(send_bounds.center(), gpui::Modifiers::none());
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let other_focus = host.read(cx).other_field.read(cx).focus_handle(cx);
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.field.read(cx).text(), "");
        assert!(
            other_focus.is_focused(window),
            "mouse clicking Send must not steal focus from another field"
        );
        assert_eq!(host.read(cx).focus_lost.get(), 0);
        let conversation = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .unwrap()
            .get(&key)
            .unwrap();
        assert_eq!(conversation.queued(), vec!["steer from mouse"]);
    });

    // 2. Activating focused Stop with Enter disables the button (Stopping) and moves focus to composer.
    visual.update(|window, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let conversation = chats.open_for_test(&key, crate::assistant::providers::Driver::Codex);
        conversation.status = Status::Streaming;
        let action_focus = cx.global::<Assistant>().panels[&owner].buttons[4].clone();
        window.draw(cx).clear(cx);
        window.focus(&action_focus, cx);
        window.draw(cx).clear(cx);
        assert!(action_focus.is_focused(window));
        host.read(cx).focus_lost.set(0);
    });
    visual.simulate_keystrokes("enter");
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let field_focus = cx.global::<Assistant>().panels[&owner]
            .field
            .read(cx)
            .focus_handle(cx);
        assert_eq!(
            host.read(cx).focus_lost.get(),
            0,
            "disabling Stop must not trigger window focus_lost"
        );
        assert!(
            field_focus.is_focused(window),
            "focus must move into the composer when Stop enters Stopping"
        );
    });

    // 3. Turn completing naturally while Stop is focused disables the button and keeps focus in composer.
    visual.update(|window, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let conversation = chats.open_for_test(&key, crate::assistant::providers::Driver::Codex);
        conversation.status = Status::Streaming;
        let action_focus = cx.global::<Assistant>().panels[&owner].buttons[4].clone();
        window.draw(cx).clear(cx);
        window.focus(&action_focus, cx);
        window.draw(cx).clear(cx);
        assert!(action_focus.is_focused(window));
        host.read(cx).focus_lost.set(0);

        // Turn finishes on its own (Idle + empty draft => action_disabled = true).
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let conversation = chats.open_for_test(&key, crate::assistant::providers::Driver::Codex);
        conversation.status = Status::Idle;
        window.draw(cx).clear(cx);

        let field_focus = cx.global::<Assistant>().panels[&owner]
            .field
            .read(cx)
            .focus_handle(cx);
        assert_eq!(
            host.read(cx).focus_lost.get(),
            0,
            "Stop disappearing on turn completion must not trigger window focus_lost"
        );
        assert!(
            field_focus.is_focused(window),
            "focus must move into the composer when a focused Stop button disables"
        );
    });

    // 4. Activating focused Send via keyboard moves focus into the composer.
    visual.update(|window, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let conversation = chats.open_for_test(&key, crate::assistant::providers::Driver::Codex);
        conversation.status = Status::Streaming;
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "steer from keyboard", window, cx);
        });
        let action_focus = cx.global::<Assistant>().panels[&owner].buttons[2].clone();
        window.draw(cx).clear(cx);
        window.focus(&action_focus, cx);
        window.draw(cx).clear(cx);
        assert!(action_focus.is_focused(window));
        host.read(cx).focus_lost.set(0);
    });
    visual.simulate_keystrokes("enter");
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let field_focus = cx.global::<Assistant>().panels[&owner]
            .field
            .read(cx)
            .focus_handle(cx);
        assert_eq!(host.read(cx).focus_lost.get(), 0);
        assert!(
            field_focus.is_focused(window),
            "keyboard Send must return focus to the composer"
        );
    });
}

#[cfg(unix)]
#[gpui::test]
fn choose_inline_from_legacy_profile_with_same_names_and_persist_across_restart(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    use crate::assistant::{
        chat::{Chats, Environment, Role},
        providers::double::fake_provider,
        scope::Scopes,
        secrets, server,
        shell_environment::ShellEnvironment,
        workspace::double::{Fake, tab as fake_tab},
    };
    use futures::StreamExt as _;
    use std::sync::{Arc, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let bin = serde_json::to_string(&fake_provider()).unwrap();
    let adir = dir.path().join("assistant");
    std::fs::create_dir_all(&adir).unwrap();
    // Exact legacy profile: default slots off, two custom providers on both named "B",
    // legacy preferences.json with choices for both and no `selected`.
    std::fs::write(adir.join("providers.json"), format!(
        r#"{{"version":1,"instances":[{{"id":"codex","driver":"codex","displayName":"Codex","enabled":false}},{{"id":"claude","driver":"claude","displayName":"Claude","enabled":false}},{{"id":"codex_b","driver":"codex","displayName":"B","enabled":true,"binaryPath":{bin}}},{{"id":"claude_b","driver":"claude","displayName":"B","enabled":true,"binaryPath":{bin}}}]}}"#
    )).unwrap();
    std::fs::write(adir.join("preferences.json"), r#"{"version":1,"favorites":{},"choices":{"codex_b":{"model":"gpt-test-pro"},"claude_b":{"model":"claude-test-sonnet"}}}"#).unwrap();

    let run = |cx: &mut gpui::TestAppContext, tab: &str, expect_chooser: bool| {
        let (_tmp, owner, _key, host, visual) = setup_send_harness(cx, tab);
        let (send, mut rx) = futures::channel::mpsc::unbounded();
        let scopes = Scopes::default();
        let fake_ws = Arc::new(Fake::new(vec![fake_tab(tab, "book.pdf", "r1")]));
        let slot: Arc<Mutex<Option<server::Running>>> = Arc::default();
        let (sc, ws, sref, prof) = (
            scopes.clone(),
            fake_ws,
            slot.clone(),
            dir.path().to_path_buf(),
        );
        visual.update(|w, cx| {
            runtime::install_with(Some(prof.clone()), false, Vec::new(), cx);
            runtime::load_instances(cx);
            let viewer = host.read(cx).viewer.clone();
            ensure(&owner, cx);
            set_open(&owner, Some(&viewer), true, w, cx);
            let env = Arc::new(Environment {
                secrets: secrets::Store::open(&prof, Box::new(secrets::double::Memory::new())),
                profile: Some(prof.clone()),
                cwd: prof,
                shell: Arc::new(ShellEnvironment::new(vec![(
                    "PATH".into(),
                    "/bin:/usr/bin".into(),
                )])),
                server_url: Box::new(move || {
                    let mut g = sref.lock().unwrap();
                    if g.is_none() {
                        *g = Some(
                            server::start_embedded(sc.clone(), ws.clone(), None)
                                .map_err(|e| e.to_string())?,
                        );
                    }
                    Ok(g.as_ref().unwrap().url())
                }),
            });
            cx.global_mut::<Assistant>().chats = Some(Chats::new(scopes, env, send));
            find_all(cx);
            w.draw(cx).clear(cx);
        });
        let other = DocumentTab {
            tab: "other-waiting".into(),
            document: Some(9),
        };
        let set_msg = |v: &mut gpui::VisualTestContext, msg: &str| {
            v.update(|w, cx| {
                let f = cx.global::<Assistant>().panels[&owner].field.clone();
                f.update(cx, |f, cx| f.replace_text_in_range(None, msg, w, cx));
                w.draw(cx).clear(cx);
            });
        };
        if expect_chooser {
            visual.update(|_, cx| ensure(&other, cx));
            set_msg(visual, "First question");
            visual.simulate_keystrokes("enter");
            visual.update(|w, cx| {
                let p = &cx.global::<Assistant>().panels[&owner];
                assert!(p.pending_send.is_some() && p.field.read(cx).text() == "First question");
                w.draw(cx).clear(cx);
            });
            let btn = visual
                .debug_bounds("assistant-choose-codex_b")
                .expect("Codex · B chooser");
            assert!(visual.debug_bounds("assistant-choose-claude_b").is_some());
            assert!(
                visual
                    .debug_bounds("assistant-banner-settings-btn")
                    .is_none()
            );
            visual.simulate_click(btn.center(), gpui::Modifiers::none());
            visual.update(|w, cx| {
                w.draw(cx).clear(cx);
                assert_eq!(
                    runtime::selected_for(&owner, cx).as_deref(),
                    Some("codex_b")
                );
                assert_eq!(
                    runtime::selected_for(&other, cx).as_deref(),
                    Some("codex_b")
                );
                assert!(
                    cx.global::<Assistant>().panels[&owner]
                        .field
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(w)
                );
            });
        } else {
            assert!(visual.debug_bounds("assistant-choose-codex_b").is_none());
            visual.update(|_, cx| {
                assert_eq!(
                    runtime::selected_for(&owner, cx).as_deref(),
                    Some("codex_b")
                )
            });
            set_msg(visual, "Second question");
            visual.simulate_keystrokes("enter");
        }
        let key = Key {
            instance: "codex_b".into(),
            owner,
        };
        while !visual.update(|_, cx| {
            let tagged = futures::executor::block_on(rx.next()).expect("provider event");
            if let Some(c) = cx.global_mut::<Assistant>().chats.as_mut() {
                c.apply(tagged);
            }
            cx.global::<Assistant>()
                .chats
                .as_ref()
                .and_then(|c| c.get(&key))
                .is_some_and(|c| {
                    !c.busy()
                        && c.messages
                            .iter()
                            .any(|m| m.role == Role::Assistant && !m.text.is_empty())
                })
        }) {}
        visual.update(|_, cx| {
            let c = cx
                .global::<Assistant>()
                .chats
                .as_ref()
                .unwrap()
                .get(&key)
                .unwrap();
            assert_eq!(
                c.messages.iter().filter(|m| m.role == Role::User).count(),
                1
            );
            runtime::shutdown(cx);
        });
    };
    run(cx, "tab-legacy-1", true);
    run(cx, "tab-legacy-2", false);
}

#[gpui::test]
fn inline_chooser_hint_focus_banner_states_and_b1_b3_b6_b9(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    use crate::assistant::providers::{
        self, Driver, Instance,
        account::{Auth, Status as Acc},
        store_path,
    };
    let acc = |auth, email: Option<&str>| Acc {
        version: None,
        auth,
        email: email.map(str::to_owned),
        program: None,
        home: None,
        checked: std::time::Instant::now(),
    };

    // B1: legacy colliding id with ANY surviving instance of that id (including a synthesized
    // default slot from the preceding native build) is ambiguous and must ask instead of
    // silently switching document text to another maker.
    for extra in [
        "",
        r#",{"id":"claude","driver":"claude","displayName":"Claude","enabled":true}"#,
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("assistant")).unwrap();
        std::fs::write(store_path(dir.path()), format!(r#"{{"version":1,"instances":[{{"id":"claude","driver":"codex","displayName":"Mislabelled","enabled":true}}{extra}]}}"#)).unwrap();
        std::fs::write(
            models::Preferences::path(dir.path()),
            r#"{"version":1,"selected":"claude","choices":{"claude":{"model":"claude-sonnet"}}}"#,
        )
        .unwrap();
        let owner = start(dir.path(), cx);
        cx.update(|cx| {
            assert_eq!(runtime::selected_for(&owner, cx), None);
            assert!(!header::awaiting_choice(&owner, cx), "none is checked yet");
            find_all(cx);
            assert!(header::awaiting_choice(&owner, cx));
            let ids: Vec<String> = header::chooser_candidates(&owner, cx)
                .0
                .into_iter()
                .map(|i| i.id)
                .collect();
            assert!(ids.iter().any(|id| id == "claude"));
            assert!(ids.iter().any(|id| id == "codex_mislabelled"));
        });
        let saved = std::fs::read_to_string(models::Preferences::path(dir.path())).unwrap();
        assert!(
            !saved.contains("codex_mislabelled"),
            "ambiguous legacy selection must not be persisted as the remapped Codex id"
        );
    }

    // Disambiguated names (maker + name; email when maker+name collide; stable id when still equal).
    let named = |d, id| {
        let mut i = Instance::slot(d, id);
        i.display_name = "B".into();
        i.binary_path = Some(std::path::PathBuf::from("/nonexistent-evb-test-provider"));
        i
    };
    let (c1, cl1, c2) = (
        named(Driver::Codex, "c1"),
        named(Driver::Claude, "cl1"),
        named(Driver::Codex, "c2"),
    );
    let pool = [c1.clone(), cl1.clone(), c2.clone()];
    let empty_statuses = std::collections::HashMap::new();
    assert_eq!(
        providers::clear_label(&c1, &pool, &empty_statuses, true),
        "Codex · B · c1"
    );
    assert_eq!(
        providers::clear_label(&c2, &pool, &empty_statuses, true),
        "Codex · B · c2"
    );
    let same_email = std::collections::HashMap::from([
        (
            "c1".into(),
            acc(
                Auth::SignedIn(Some("ChatGPT".into())),
                Some("same@example.test"),
            ),
        ),
        (
            "c2".into(),
            acc(
                Auth::SignedIn(Some("ChatGPT".into())),
                Some("same@example.test"),
            ),
        ),
    ]);
    assert_eq!(
        providers::clear_label(&c1, &pool, &same_email, true),
        "Codex · B · same@example.test · c1"
    );
    assert_eq!(
        providers::clear_label(&c2, &pool, &same_email, true),
        "Codex · B · same@example.test · c2"
    );
    let statuses = std::collections::HashMap::from([
        (
            "c1".into(),
            acc(
                Auth::SignedIn(Some("ChatGPT".into())),
                Some("a@example.test"),
            ),
        ),
        (
            "c2".into(),
            acc(
                Auth::SignedIn(Some("ChatGPT".into())),
                Some("b@example.test"),
            ),
        ),
    ]);
    assert_eq!(
        providers::clear_label(&cl1, &pool, &statuses, false),
        "Claude · B"
    );
    assert_eq!(
        providers::clear_label(&c1, &pool, &statuses, true),
        "Codex · B · a@example.test"
    );
    assert_eq!(
        providers::clear_label(&c2, &pool, &statuses, false),
        "Codex · B · b@example.test"
    );

    let (_dir, owner, _key, _host, visual) = setup_send_harness(cx, "tab-custom-endpoint");
    visual.simulate_accessibility_activation();
    visual.update(|w, cx| {
        let a = cx.global_mut::<Assistant>();
        a.selected = None;
        a.panels.get_mut(&owner).unwrap().instance = None;
        a.instances = Some(vec![c1.clone(), c2.clone()]);
        a.statuses = statuses.clone();
        a.statuses.get_mut("c1").unwrap().auth = Auth::Endpoint;
        assert!(!providers::clear_label(&c1, &pool, &a.statuses, true).contains("a@example.test"));
        find_all(cx);
        w.draw(cx).clear(cx);
        let nodes = crate::ui::a11y_nodes(w);
        for label in [
            "Codex · B · Custom API endpoint · c1",
            "Codex · B · b@example.test",
        ] {
            assert!(
                nodes
                    .values()
                    .any(|n| n["aria"]["role"] == "Button" && n["aria"]["label"] == label),
                "{label}"
            );
        }
    });

    // Hinted provider gets button 0 & focus; Enter selects & focuses composer; B9 failed provider in chooser & picker rail.
    let (dir, owner, key, host, visual) = setup_send_harness(cx, "tab-hint-states");
    std::fs::create_dir_all(dir.path().join("assistant")).unwrap();
    std::fs::write(
        store_path(dir.path()),
        r#"{"version":1,"instances":[{"id":"codex","driver":"codex","displayName":"Codex","enabled":false},{"id":"claude","driver":"claude","displayName":"Claude","enabled":false},{"id":"c1","driver":"codex","displayName":"B","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"},{"id":"cl1","driver":"claude","displayName":"B","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"}]}"#,
    )
    .unwrap();
    visual.update(|w, cx| {
        runtime::load_instances(cx);
        let a = cx.global_mut::<Assistant>();
        a.selected = None;
        a.panels.get_mut(&owner).unwrap().instance = None;
        a.choices.insert(
            "cl1".into(),
            models::Choice {
                model: Some("claude-sonnet".into()),
                ..Default::default()
            },
        );
        find_all(cx);
        let viewer = host.read(cx).viewer.clone();
        set_open(&owner, Some(&viewer), true, w, cx);
        cx.global_mut::<Assistant>()
            .catalogs
            .insert("c1".into(), runtime::Catalog::Failed("unsupported".into()));
        w.draw(cx).clear(cx);
        assert!(cx.global::<Assistant>().panels[&owner].chooser_focus["cl1"].is_focused(w));
    });
    assert!(visual.debug_bounds("assistant-choose-c1").is_some());
    visual.simulate_keystrokes("enter");
    visual.update(|w, cx| {
        w.draw(cx).clear(cx);
        assert_eq!(runtime::selected_for(&owner, cx).as_deref(), Some("cl1"));
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .focus_handle(cx)
                .is_focused(w)
        );
        picker::open_picker(&owner, w, cx);
        w.draw(cx).clear(cx);
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .picker_state
                .rail_focus
                .contains_key("c1")
        );
        picker::close_picker(&owner, true, w, cx);
    });
    visual.run_until_parked();

    // Four banner states with exact single buttons + auto-recheck clearing stale SignedOut/Failed.
    let btns = |v: &mut gpui::VisualTestContext, label: &str, retry: bool, settings: bool| {
        v.update(|w, cx| {
            host.update(cx, |_, cx| cx.notify());
            cx.refresh_windows();
            w.draw(cx).clear(cx);
        });
        assert_eq!(
            v.debug_bounds("assistant-banner-refresh-btn").is_some(),
            retry,
            "{label}: retry"
        );
        assert_eq!(
            v.debug_bounds("assistant-banner-settings-btn").is_some(),
            settings,
            "{label}: settings"
        );
    };
    visual.update(|_, cx| {
        cx.global_mut::<Assistant>()
            .instances
            .as_mut()
            .unwrap()
            .iter_mut()
            .find(|i| i.id == "cl1")
            .unwrap()
            .enabled = false;
    });
    btns(visual, "chosen-disabled", false, true);
    visual.update(|_, cx| {
        let a = cx.global_mut::<Assistant>();
        a.instances
            .as_mut()
            .unwrap()
            .iter_mut()
            .find(|i| i.id == "cl1")
            .unwrap()
            .enabled = true;
        a.catalogs
            .insert("cl1".into(), runtime::Catalog::Ready(Vec::new()));
        a.statuses.insert("cl1".into(), acc(Auth::SignedOut, None));
    });
    btns(visual, "signed-out", true, false);
    visual.update(|_, cx| {
        runtime::recheck_on_return(cx);
        assert!(!cx.global::<Assistant>().statuses.contains_key("cl1"));
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let a = cx.global_mut::<Assistant>();
        a.selected = None;
        a.panels.get_mut(&owner).unwrap().instance = None;
        for id in ["c1", "cl1"] {
            a.catalogs.insert(
                id.into(),
                runtime::Catalog::Blocked(providers::Blocked::Missing),
            );
        }
    });
    btns(visual, "none-installed", false, true);
    visual.update(|_, cx| {
        cx.global_mut::<Assistant>()
            .instances
            .as_mut()
            .unwrap()
            .iter_mut()
            .for_each(|i| i.enabled = false)
    });
    btns(visual, "none-enabled", false, true);

    // One provider on: chosen automatically unless choose_again (after removal), which asks inline.
    visual.update(|_, cx| {
        {
            let a = cx.global_mut::<Assistant>();
            a.selected = None;
            a.panels.get_mut(&owner).unwrap().instance = None;
            a.catalogs.remove("c1");
            a.instances = Some(vec![c1.clone()]);
        }
        assert_eq!(runtime::selected_for(&owner, cx).as_deref(), Some("c1"));
        cx.global_mut::<Assistant>().choose_again = true;
        assert_eq!(runtime::selected_for(&owner, cx), None);
        find_all(cx);
        assert!(header::awaiting_choice(&owner, cx));
        cx.global_mut::<Assistant>().choose_again = false;
    });

    // B3: removing image, editing text, or changing model cancels pending send & preserves newer draft.
    visual.update(|w, cx| {
        let a = cx.global_mut::<Assistant>();
        a.instances = Some(vec![Instance::slot(Driver::Codex, "codex")]);
        a.selected = Some("codex".into());
        a.panels.get_mut(&owner).unwrap().instance = Some("codex".into());
        a.catalogs
            .insert("codex".into(), runtime::Catalog::Checking);
        let mut png = Vec::new();
        image::RgbImage::new(2, 2)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png,
        )));
        assert!(paste_image(&owner, cx));
        let f = cx.global::<Assistant>().panels[&owner].field.clone();
        f.update(cx, |f, cx| {
            f.replace_text_in_range(None, "Question A", w, cx)
        });
        focus_composer(&owner, w, cx);
        w.draw(cx).clear(cx);
    });
    for step in 0..3 {
        visual.simulate_keystrokes("enter");
        visual.update(|w, cx| {
            assert!(
                cx.global::<Assistant>().panels[&owner]
                    .pending_send
                    .is_some()
            );
            match step {
                0 => {
                    let id = cx.global::<Assistant>().panels[&owner].images[0]
                        .attachment
                        .id;
                    remove_image(&owner, id, w, cx);
                }
                1 => {
                    let f = cx.global::<Assistant>().panels[&owner].field.clone();
                    f.update(cx, |f, cx| {
                        f.clear_text(cx);
                        f.replace_text_in_range(None, "Question B", w, cx)
                    });
                }
                _ => {
                    runtime::update_choice(&owner, "codex", cx, |c| c.model = Some("gpt-5".into()))
                }
            }
        });
        visual.update(|_, cx| {
            assert!(
                cx.global::<Assistant>().panels[&owner]
                    .pending_send
                    .is_none(),
                "step {step} must cancel pending_send"
            );
        });
    }
    visual.update(|_, cx| {
        runtime::finish_probe(
            "codex",
            acc(Auth::SignedIn(None), None),
            runtime::Catalog::Ready(Vec::new()),
            cx,
        );
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .text(),
            "Question B"
        );
        assert!(
            cx.global::<Assistant>()
                .chats
                .as_ref()
                .unwrap()
                .get(&key)
                .unwrap()
                .messages
                .is_empty()
        );
    });

    // B6: unwritable preferences shows session-only notice without blocking Send.
    let broken = tempfile::tempdir().unwrap();
    let pref = models::Preferences::path(broken.path());
    std::fs::create_dir_all(pref.parent().unwrap()).unwrap();
    std::fs::write(&pref, b"{ broken").unwrap();
    let b6 = start(broken.path(), cx);
    cx.update(|cx| {
        assert!(cx.global::<Assistant>().choice_session_only());
        runtime::select_instance(&b6, "claude".into(), cx);
        assert!(provider_disabled_reason(&b6, true, cx).is_none());
        assert!(header::render_provider_banner(&b6, None, Theme::new(false), cx).is_some());
    });
}

#[gpui::test]
fn inherited_open_panel_keeps_focus_on_page_and_space_chooses_nothing(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    use crate::assistant::providers::store_path;

    let (dir, owner, _key, host, visual) = setup_send_harness(cx, "tab-inherited-chooser");
    std::fs::create_dir_all(dir.path().join("assistant")).unwrap();
    std::fs::write(
        store_path(dir.path()),
        r#"{"version":1,"instances":[{"id":"codex","driver":"codex","displayName":"Codex","enabled":false},{"id":"claude","driver":"claude","displayName":"Claude","enabled":false},{"id":"c1","driver":"codex","displayName":"B","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"},{"id":"cl1","driver":"claude","displayName":"B","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"}]}"#,
    )
    .unwrap();
    visual.update(|w, cx| {
        let viewer = host.read(cx).viewer.clone();
        set_open(&owner, Some(&viewer), false, w, cx);
        runtime::load_instances(cx);
        let a = cx.global_mut::<Assistant>();
        a.selected = None;
        a.panels.remove(&owner);
        a.choices.insert(
            "cl1".into(),
            models::Choice {
                model: Some("claude-sonnet".into()),
                ..Default::default()
            },
        );
        a.catalogs
            .insert("cl1".into(), runtime::Catalog::Ready(Vec::new()));
        a.catalogs
            .insert("c1".into(), runtime::Catalog::Ready(Vec::new()));
        // Simulate a new tab inheriting an already-open panel while the page holds focus.
        let page_focus = viewer.read(cx).focus_handle(cx);
        w.focus(&page_focus, cx);
        inherit_open(true, Some(owner.tab.as_str()), Some(&viewer), cx);
        w.draw(cx).clear(cx);
        assert!(is_open(&owner.tab, viewer.read(cx), cx));
        assert!(
            page_focus.is_focused(w),
            "drawing an inherited open panel must keep keyboard focus on the page"
        );
        assert!(
            !cx.global::<Assistant>().panels[&owner].chooser_focus["cl1"].is_focused(w),
            "chooser button must not steal focus on draw alone"
        );
    });
    assert!(visual.debug_bounds("assistant-choose-cl1").is_some());
    visual.simulate_keystrokes("space");
    visual.update(|w, cx| {
        w.draw(cx).clear(cx);
        let viewer = host.read(cx).viewer.clone();
        assert_eq!(
            runtime::selected_for(&owner, cx),
            None,
            "Space on the page must not choose a provider"
        );
        assert!(viewer.read(cx).focus_handle(cx).is_focused(w));

        // Explicitly opening the panel DOES move focus to the hinted button, once.
        set_open(&owner, Some(&viewer), true, w, cx);
        w.draw(cx).clear(cx);
        assert!(cx.global::<Assistant>().panels[&owner].chooser_focus["cl1"].is_focused(w));

        // Returning focus to the page and redrawing must not steal focus back.
        let page_focus = viewer.read(cx).focus_handle(cx);
        w.focus(&page_focus, cx);
        w.draw(cx).clear(cx);
        assert!(page_focus.is_focused(w));

        // Typing a question and pressing Send moves focus to the first chooser button.
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |f, cx| f.replace_text_in_range(None, "Question", w, cx));
        focus_composer(&owner, w, cx);
        w.draw(cx).clear(cx);
    });
    visual.simulate_keystrokes("enter");
    visual.update(|w, cx| {
        w.draw(cx).clear(cx);
        assert!(cx.global::<Assistant>().panels[&owner].chooser_focus["cl1"].is_focused(w));
    });
}

#[gpui::test]
fn two_pending_sends_keep_second_tab_chooser_until_chosen_or_edited(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    use crate::assistant::providers::store_path;

    let (dir, owner1, _key1, host1, visual1) = setup_send_harness(cx, "tab-pending-1");
    std::fs::create_dir_all(dir.path().join("assistant")).unwrap();
    std::fs::write(
        store_path(dir.path()),
        r#"{"version":1,"instances":[{"id":"codex","driver":"codex","displayName":"Codex","enabled":false},{"id":"claude","driver":"claude","displayName":"Claude","enabled":false},{"id":"c1","driver":"codex","displayName":"B","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"},{"id":"cl1","driver":"claude","displayName":"B","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"}]}"#,
    )
    .unwrap();
    let owner2 = DocumentTab {
        tab: "tab-pending-2".into(),
        document: owner1.document,
    };
    let owner3 = DocumentTab {
        tab: "tab-pending-3".into(),
        document: owner1.document,
    };
    visual1.update(|w, cx| {
        runtime::load_instances(cx);
        let viewer = host1.read(cx).viewer.clone();
        let a = cx.global_mut::<Assistant>();
        a.selected = None;
        a.catalogs
            .insert("c1".into(), runtime::Catalog::Ready(Vec::new()));
        a.catalogs
            .insert("cl1".into(), runtime::Catalog::Ready(Vec::new()));
        for tab in [&owner1, &owner2, &owner3] {
            ensure(tab, cx);
            set_open(tab, Some(&viewer), true, w, cx);
            cx.global_mut::<Assistant>()
                .panels
                .get_mut(tab)
                .unwrap()
                .instance = None;
        }
        w.draw(cx).clear(cx);
        for (tab, q) in [
            (&owner1, "Question 1"),
            (&owner2, "Question 2"),
            (&owner3, "Question 3"),
        ] {
            let field = cx.global::<Assistant>().panels[tab].field.clone();
            field.update(cx, |f, cx| f.replace_text_in_range(None, q, w, cx));
            let target = Target {
                owner: tab.clone(),
                viewer: viewer.clone(),
            };
            composer::send(&target, w, cx);
            assert!(
                cx.global::<Assistant>().panels[tab].pending_send.is_some(),
                "{q} must queue an unbound pending_send"
            );
        }
        // Choose provider in the first tab only.
        let user_msgs = |tab: &DocumentTab, cx: &App| -> usize {
            cx.global::<Assistant>()
                .chats
                .as_ref()
                .map(|c| {
                    c.conversations
                        .iter()
                        .filter(|(k, _)| k.owner == *tab)
                        .flat_map(|(_, conv)| conv.messages.iter())
                        .filter(|m| m.role == crate::assistant::chat::Role::User)
                        .count()
                })
                .unwrap_or(0)
        };
        header::choose_inline(&owner1, "c1".into(), w, cx);
        assert_eq!(runtime::selected_for(&owner1, cx).as_deref(), Some("c1"));
        assert!(
            cx.global::<Assistant>().panels[&owner1]
                .pending_send
                .is_none()
        );
        assert_eq!(user_msgs(&owner1, cx), 1);

        // Second and third tabs keep their own waiting question and chooser; neither auto-sends.
        for (tab, q) in [(&owner2, "Question 2"), (&owner3, "Question 3")] {
            assert_eq!(runtime::selected_for(tab, cx), None);
            assert!(header::awaiting_choice(tab, cx));
            assert!(cx.global::<Assistant>().panels[tab].pending_send.is_some());
            assert_eq!(
                cx.global::<Assistant>().panels[tab].field.read(cx).text(),
                q
            );
            assert_eq!(user_msgs(tab, cx), 0);
        }

        // Choosing in tab 2 resolves tab 2 without getting stuck or stealing tab 1 / tab 3.
        header::choose_inline(&owner2, "cl1".into(), w, cx);
        assert_eq!(runtime::selected_for(&owner1, cx).as_deref(), Some("c1"));
        assert_eq!(runtime::selected_for(&owner2, cx).as_deref(), Some("cl1"));
        assert!(
            cx.global::<Assistant>().panels[&owner2]
                .pending_send
                .is_none()
        );
        assert_eq!(user_msgs(&owner2, cx), 1);
        assert_eq!(user_msgs(&owner3, cx), 0);
        assert_eq!(runtime::selected_for(&owner3, cx), None);
        assert!(header::awaiting_choice(&owner3, cx));

        // Editing tab 3 cancels its pending send, preserves the new draft, and restores Send.
        let field3 = cx.global::<Assistant>().panels[&owner3].field.clone();
        field3.update(cx, |f, cx| {
            f.clear_text(cx);
            f.replace_text_in_range(None, "Question 3 edited", w, cx);
        });
    });
    visual1.update(|_, cx| {
        assert!(
            cx.global::<Assistant>().panels[&owner3]
                .pending_send
                .is_none()
        );
        assert_eq!(
            cx.global::<Assistant>().panels[&owner3]
                .field
                .read(cx)
                .text(),
            "Question 3 edited"
        );
        assert_eq!(runtime::selected_for(&owner3, cx).as_deref(), Some("cl1"));
        assert!(!header::awaiting_choice(&owner3, cx));
        let sent3 = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .map(|c| {
                c.conversations
                    .iter()
                    .filter(|(k, _)| k.owner == owner3)
                    .flat_map(|(_, conv)| conv.messages.iter())
                    .filter(|m| m.role == crate::assistant::chat::Role::User)
                    .count()
            })
            .unwrap_or(0);
        assert_eq!(sent3, 0);
    });
}

#[gpui::test]
fn legacy_colliding_id_persists_inline_choice_across_restarts_and_asks_if_unanswered(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    use crate::assistant::providers::store_path;

    for choice in [None, Some("claude"), Some("codex_mislabelled")] {
        let dir = tempfile::tempdir().unwrap();
        let prof = dir.path().to_path_buf();
        std::fs::create_dir_all(prof.join("assistant")).unwrap();
        std::fs::write(
            store_path(&prof),
            r#"{"version":1,"instances":[{"id":"claude","driver":"codex","displayName":"Mislabelled","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"}]}"#,
        )
        .unwrap();
        std::fs::write(
            models::Preferences::path(&prof),
            r#"{"version":1,"selected":"claude","choices":{"claude":{"model":"claude-sonnet"}}}"#,
        )
        .unwrap();

        // Start 1: ambiguous legacy colliding record asks inline.
        let (_tmp1, owner1, _key1, host1, visual1) = setup_send_harness(cx, "tab-b1-restart-1");
        visual1.update(|w, cx| {
            runtime::install_with(Some(prof.clone()), false, Vec::new(), cx);
            runtime::load_instances(cx);
            let viewer = host1.read(cx).viewer.clone();
            ensure(&owner1, cx);
            set_open(&owner1, Some(&viewer), true, w, cx);
            assert_eq!(runtime::selected_for(&owner1, cx), None);
            find_all(cx);
            assert!(header::awaiting_choice(&owner1, cx));
            if let Some(pick) = choice {
                header::choose_inline(&owner1, pick.into(), w, cx);
                assert_eq!(runtime::selected_for(&owner1, cx).as_deref(), Some(pick));
                assert!(!header::awaiting_choice(&owner1, cx));
            }
            runtime::shutdown(cx);
        });

        // Start 2 with the exact same profile (legacy record still in providers.json).
        let (_tmp2, owner2, _key2, host2, visual2) = setup_send_harness(cx, "tab-b1-restart-2");
        visual2.update(|w, cx| {
            runtime::install_with(Some(prof.clone()), false, Vec::new(), cx);
            runtime::load_instances(cx);
            let viewer = host2.read(cx).viewer.clone();
            ensure(&owner2, cx);
            set_open(&owner2, Some(&viewer), true, w, cx);
            assert_eq!(runtime::selected_for(&owner2, cx).as_deref(), choice);
            find_all(cx);
            assert_eq!(header::awaiting_choice(&owner2, cx), choice.is_none());
            runtime::shutdown(cx);
        });
    }
}

#[gpui::test]
fn chooser_focus_follows_provider_id_and_never_sends_to_replacement_candidate(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    use crate::assistant::providers::store_path;

    let (dir, owner, _key, host, visual) = setup_send_harness(cx, "tab-focus-id");
    std::fs::create_dir_all(dir.path().join("assistant")).unwrap();
    std::fs::write(
        store_path(dir.path()),
        r#"{"version":1,"instances":[{"id":"codex","driver":"codex","displayName":"Codex","enabled":false},{"id":"claude","driver":"claude","displayName":"Claude","enabled":false},{"id":"a","driver":"codex","displayName":"Alpha","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"},{"id":"b","driver":"codex","displayName":"Beta","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"},{"id":"c","driver":"claude","displayName":"Gamma","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"},{"id":"d","driver":"claude","displayName":"Delta","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"}]}"#,
    )
    .unwrap();
    let user_msgs = |cx: &App| -> usize {
        cx.global::<Assistant>()
            .chats
            .as_ref()
            .map(|c| {
                c.conversations
                    .values()
                    .flat_map(|conv| conv.messages.iter())
                    .filter(|m| m.role == crate::assistant::chat::Role::User)
                    .count()
            })
            .unwrap_or(0)
    };
    visual.update(|w, cx| {
        runtime::load_instances(cx);
        let viewer = host.read(cx).viewer.clone();
        let a = cx.global_mut::<Assistant>();
        a.selected = None;
        for id in ["a", "b", "c", "d"] {
            a.catalogs
                .insert(id.into(), runtime::Catalog::Ready(Vec::new()));
        }
        set_open(&owner, Some(&viewer), true, w, cx);
        cx.global_mut::<Assistant>()
            .panels
            .get_mut(&owner)
            .unwrap()
            .instance = None;
        w.draw(cx).clear(cx);
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |f, cx| {
            f.replace_text_in_range(None, "Sensitive question", w, cx)
        });
        let target = Target {
            owner: owner.clone(),
            viewer,
        };
        composer::send(&target, w, cx);
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .pending_send
                .is_some()
        );
        // Focus candidate B (middle button).
        let fh_b = cx.global::<Assistant>().panels[&owner].chooser_focus["b"].clone();
        w.focus(&fh_b, cx);
        assert!(fh_b.is_focused(w));

        // 1. Disable A (preceding button disappears): focus must stay on B, never jump to C.
        cx.global_mut::<Assistant>()
            .instances
            .as_mut()
            .unwrap()
            .iter_mut()
            .find(|i| i.id == "a")
            .unwrap()
            .enabled = false;
        w.draw(cx).clear(cx);
        assert!(
            !cx.global::<Assistant>().panels[&owner]
                .chooser_focus
                .contains_key("a")
        );
        assert!(cx.global::<Assistant>().panels[&owner].chooser_focus["b"].is_focused(w));
        assert!(!cx.global::<Assistant>().panels[&owner].chooser_focus["c"].is_focused(w));

        // 2. Reorder candidates (hint moves C to index 0, B to index 1): focus must still follow B.
        cx.global_mut::<Assistant>().choices.insert(
            "c".into(),
            models::Choice {
                model: Some("claude-sonnet".into()),
                ..Default::default()
            },
        );
        w.draw(cx).clear(cx);
        assert_eq!(header::chooser_candidates(&owner, cx).0[0].id, "c");
        assert!(cx.global::<Assistant>().panels[&owner].chooser_focus["b"].is_focused(w));
        assert!(!cx.global::<Assistant>().panels[&owner].chooser_focus["c"].is_focused(w));

        // 3. Disable B (focused candidate disabled while C and D remain): focus goes to composer.
        cx.global_mut::<Assistant>()
            .instances
            .as_mut()
            .unwrap()
            .iter_mut()
            .find(|i| i.id == "b")
            .unwrap()
            .enabled = false;
        w.draw(cx).clear(cx);
        assert!(
            !cx.global::<Assistant>().panels[&owner]
                .chooser_focus
                .contains_key("b")
        );
        assert!(!cx.global::<Assistant>().panels[&owner].chooser_focus["c"].is_focused(w));
        assert!(!cx.global::<Assistant>().panels[&owner].chooser_focus["d"].is_focused(w));
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .focus_handle(cx)
                .is_focused(w)
        );
    });
    // Pressing Enter and Space after the focused candidate was disabled must send nothing.
    visual.simulate_keystrokes("enter");
    visual.simulate_keystrokes("space");
    visual.update(|w, cx| {
        w.draw(cx).clear(cx);
        assert_eq!(runtime::selected_for(&owner, cx), None);
        assert_eq!(user_msgs(cx), 0);

        // 4. Re-enable A, focus C, then remove C completely: focus goes to composer, never A or D.
        let instances = cx.global_mut::<Assistant>().instances.as_mut().unwrap();
        instances.iter_mut().find(|i| i.id == "a").unwrap().enabled = true;
        w.draw(cx).clear(cx);
        let viewer = host.read(cx).viewer.clone();
        let target = Target {
            owner: owner.clone(),
            viewer,
        };
        composer::send(&target, w, cx);
        let fh_c = cx.global::<Assistant>().panels[&owner].chooser_focus["c"].clone();
        w.focus(&fh_c, cx);
        assert!(fh_c.is_focused(w));
        cx.global_mut::<Assistant>()
            .instances
            .as_mut()
            .unwrap()
            .retain(|i| i.id != "c");
        w.draw(cx).clear(cx);
        assert!(
            !cx.global::<Assistant>().panels[&owner]
                .chooser_focus
                .contains_key("c")
        );
        assert!(!cx.global::<Assistant>().panels[&owner].chooser_focus["a"].is_focused(w));
        assert!(!cx.global::<Assistant>().panels[&owner].chooser_focus["d"].is_focused(w));
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .focus_handle(cx)
                .is_focused(w)
        );
    });
    visual.simulate_keystrokes("enter");
    visual.simulate_keystrokes("space");
    visual.update(|w, cx| {
        w.draw(cx).clear(cx);
        assert_eq!(runtime::selected_for(&owner, cx), None);
        assert_eq!(user_msgs(cx), 0);

        // 5. Stale activation of a removed candidate is refused by choose_inline.
        header::choose_inline(&owner, "c".into(), w, cx);
        assert_eq!(runtime::selected_for(&owner, cx), None);
        assert_eq!(user_msgs(cx), 0);
        assert!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .focus_handle(cx)
                .is_focused(w)
        );
    });
}

#[gpui::test]
fn narrow_chooser_shows_distinguishing_detail_inside_button_for_long_equal_names(
    cx: &mut gpui::TestAppContext,
) {
    cx.executor().allow_parking();
    use crate::assistant::providers::{self, store_path};
    use crate::shell::settings::{ASSISTANT_WIDTH_MIN, PreferenceEdit};

    let long_a = "codex_very_long_shared_provider_configuration_name_alpha";
    let long_b = "codex_very_long_shared_provider_configuration_name_beta";
    let short_a = header::shorten_start(long_a, 24);
    let short_b = header::shorten_start(long_b, 24);
    assert!(short_a.starts_with('…') && short_a.ends_with("_alpha"));
    assert!(short_b.starts_with('…') && short_b.ends_with("_beta"));
    assert_ne!(short_a, short_b);

    for locale in ["en", "de", "ru"] {
        let (dir, owner, _key, host, visual) =
            setup_send_harness(cx, &format!("tab-narrow-{locale}"));
        std::fs::create_dir_all(dir.path().join("assistant")).unwrap();
        std::fs::write(
            store_path(dir.path()),
            format!(
                r#"{{"version":1,"instances":[{{"id":"codex","driver":"codex","displayName":"Codex","enabled":false}},{{"id":"claude","driver":"claude","displayName":"Claude","enabled":false}},{{"id":"{long_a}","driver":"codex","displayName":"Very Long Shared Enterprise Provider Configuration Name","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"}},{{"id":"{long_b}","driver":"codex","displayName":"Very Long Shared Enterprise Provider Configuration Name","enabled":true,"binaryPath":"/nonexistent-evb-test-provider"}}]}}"#
            ),
        )
        .unwrap();
        visual.simulate_resize(gpui::size(gpui::px(780.), gpui::px(700.)));
        visual.update(|w, cx| {
            Settings::set_preference(
                PreferenceEdit::Locale(crate::shell::catalog::language(locale)),
                cx,
            );
            Settings::set_preference(PreferenceEdit::AssistantWidth(ASSISTANT_WIDTH_MIN), cx);
            runtime::load_instances(cx);
            let viewer = host.read(cx).viewer.clone();
            let a = cx.global_mut::<Assistant>();
            a.selected = None;
            a.catalogs
                .insert(long_a.into(), runtime::Catalog::Ready(Vec::new()));
            a.catalogs
                .insert(long_b.into(), runtime::Catalog::Ready(Vec::new()));
            set_open(&owner, Some(&viewer), true, w, cx);
            cx.global_mut::<Assistant>()
                .panels
                .get_mut(&owner)
                .unwrap()
                .instance = None;
            let (cands, _) = header::chooser_candidates(&owner, cx);
            let statuses = &cx.global::<Assistant>().statuses;
            let (_, d_a) = providers::clear_label_parts(&cands[0], &cands, statuses, true);
            let (_, d_b) = providers::clear_label_parts(&cands[1], &cands, statuses, true);
            assert_eq!(d_a.as_deref(), Some(long_a));
            assert_eq!(d_b.as_deref(), Some(long_b));
            w.draw(cx).clear(cx);
        });
        let banner = visual
            .debug_bounds("assistant-provider-banner")
            .expect("chooser banner");
        for (btn_sel, detail_sel) in [
            (
                "assistant-choose-codex_very_long_shared_provider_configuration_name_alpha",
                "assistant-choose-detail-codex_very_long_shared_provider_configuration_name_alpha",
            ),
            (
                "assistant-choose-codex_very_long_shared_provider_configuration_name_beta",
                "assistant-choose-detail-codex_very_long_shared_provider_configuration_name_beta",
            ),
        ] {
            let btn = visual.debug_bounds(btn_sel).expect("chooser button");
            let detail = visual
                .debug_bounds(detail_sel)
                .expect("distinguishing detail line");
            assert!(
                detail.size.width > gpui::px(0.) && detail.size.height > gpui::px(0.),
                "{locale}/{detail_sel}: detail line must have visible size"
            );
            assert!(
                detail.left() >= btn.left()
                    && detail.right() <= btn.right()
                    && detail.top() >= btn.top()
                    && detail.bottom() <= btn.bottom(),
                "{locale}/{detail_sel}: detail {detail:?} must lie inside button {btn:?}"
            );
            assert!(
                btn.right() <= banner.right(),
                "{locale}/{btn_sel}: button {btn:?} must stay inside narrow banner {banner:?}"
            );
        }
    }
}

#[gpui::test]
fn probe_blocked_uses_localized_notice_and_secret_paste_failure_reports_error(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::{
        providers::{Blocked, Driver, Instance},
        runtime::Catalog,
        secrets::{
            Secret,
            double::{Memory, Mode},
        },
    };

    let dir = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        crate::field::install(cx);
        cx.set_global(Settings::load(None));
        Settings::set_preference(PreferenceEdit::AssistantPanelEnabled(true), cx);
        crate::ui::install(cx);
        runtime::install_with(Some(dir.path().to_path_buf()), true, Vec::new(), cx);
        let memory = Memory::new();
        *memory.mode.lock().unwrap() = Mode::FailWrites;
        let assistant = cx.global_mut::<Assistant>();
        assistant.test_keyring = Some(memory);
        let mut codex = Instance::slot(Driver::Codex, "codex");
        codex.display_name = "Work Codex".into();
        let claude = Instance::slot(Driver::Claude, "claude");
        assistant.instances = Some(vec![codex, claude]);
        assistant.selected = Some("codex".into());
        assistant
            .catalogs
            .insert("codex".into(), Catalog::Blocked(Blocked::Missing));
        assistant
            .catalogs
            .insert("claude".into(), Catalog::Ready(Vec::new()));
    });

    let owner = DocumentTab {
        tab: "tab-b8a".into(),
        document: Some(7),
    };
    let secret_owner = owner.clone();
    struct SecretHost {
        owner: DocumentTab,
    }
    impl gpui::Render for SecretHost {
        fn render(
            &mut self,
            _: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            let theme = Theme::new(false);
            div().w(px(360.)).p_2().child(header::secret_row(
                &self.owner,
                "codex",
                0,
                "API_KEY",
                &Secret::NeedsReauthorization,
                theme,
                cx,
            ))
        }
    }
    let (_, visual) = cx.add_window_view(|_, cx| {
        ensure(&secret_owner, cx);
        SecretHost {
            owner: secret_owner.clone(),
        }
    });

    visual.update(|window, cx| {
        // Missing on one provider while another is installed must NEVER emit raw "Missing".
        let reason = composer::provider_disabled_reason(&owner, true, cx).unwrap();
        assert_ne!(reason, "Missing");
        assert!(
            reason.contains("Codex was not found"),
            "expected localized codexMissing notice, got: {reason}"
        );
        // Reauthorize must emit localized secretUnreadable, never Debug format.
        cx.global_mut::<Assistant>().catalogs.insert(
            "codex".into(),
            Catalog::Blocked(Blocked::Reauthorize("API_KEY".into())),
        );
        let reauth = composer::provider_disabled_reason(&owner, true, cx).unwrap();
        assert!(!reauth.contains("Reauthorize("));
        assert!(
            reauth.contains("Work Codex") && reauth.contains("API_KEY"),
            "expected localized secretUnreadable notice, got: {reauth}"
        );

        // Secret Paste failure must report panel.error without leaking the pasted secret.
        let secret_token = "sk-super-secret-value-never-echo";
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(secret_token.into()));
        window.draw(cx).clear(cx);
    });
    let paste_bounds = visual.debug_bounds("assistant-secret-paste-0").or_else(|| {
        visual.update(|w, cx| {
            w.draw(cx).clear(cx);
        });
        visual.debug_bounds("assistant-secret-paste-0")
    });
    if let Some(bounds) = paste_bounds {
        visual.simulate_mouse_move(bounds.center(), None, gpui::Modifiers::default());
        visual.simulate_mouse_down(
            bounds.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        visual.simulate_mouse_up(
            bounds.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
    } else {
        // Exercise the exact secret_row keyboard activation path if debug_selector is absent.
        visual.update(|window, cx| {
            window.blur(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
            let enter = gpui::Keystroke::parse("enter").unwrap();
            window.dispatch_keystroke(enter, cx);
        });
    }
    visual.run_until_parked();
    visual.update(|_, cx| {
        let error = cx.global::<Assistant>().panels[&owner]
            .error
            .clone()
            .expect("failed secret paste must report panel.error");
        assert!(
            !error.contains("sk-super-secret-value-never-echo"),
            "panel.error must never leak secret text: {error}"
        );
    });
}

#[gpui::test]
fn fixed_send_and_stop_never_shift_when_typing_and_waiting_strip_recovers_drafts_and_images(
    cx: &mut gpui::TestAppContext,
) {
    let (_tmp, owner, key, _host, visual) = setup_send_harness(cx, "composer-pr2");
    visual.simulate_resize(gpui::size(gpui::px(960.), gpui::px(600.)));
    visual.update(|window, cx| {
        crate::shell::settings::Settings::set_preference(
            crate::shell::settings::PreferenceEdit::AssistantWidth(320.0),
            cx,
        );
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let conversation = chats.open_for_test(&key, crate::assistant::providers::Driver::Codex);
        conversation.status = Status::Streaming;
        window.draw(cx).clear(cx);
    });
    visual.refresh().unwrap();
    visual.run_until_parked();

    // 1. Fixed side-by-side Send and Stop during a busy turn: typing the first letter
    //    never moves Stop (or Send) by even 1 px, and all footer controls fit at 320 px.
    let stop_before = visual
        .debug_bounds("assistant-stop")
        .expect("Stop must be visible while busy");
    let send_before = visual
        .debug_bounds("assistant-send")
        .expect("Send must stay at its fixed slot beside Stop while busy");
    let picker_before = visual
        .debug_bounds("assistant-model-picker-trigger")
        .expect("model picker trigger");
    let actions_before = visual
        .debug_bounds("assistant-composer-actions")
        .expect("composer footer action cluster");
    assert!(
        stop_before.right() <= send_before.left() + gpui::px(0.5),
        "Stop must sit to the left of Send: stop={stop_before:?} send={send_before:?}"
    );
    assert!(
        picker_before.right() < actions_before.left(),
        "model picker must truncate before the footer actions at 320 px: picker={picker_before:?} actions={actions_before:?}"
    );

    visual.update(|window, cx| {
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "First follow-up", window, cx);
        });
        window.draw(cx).clear(cx);
    });
    let stop_after = visual
        .debug_bounds("assistant-stop")
        .expect("Stop must remain visible while typing during a turn");
    let send_after = visual
        .debug_bounds("assistant-send")
        .expect("Send must remain visible while typing during a turn");
    assert_eq!(
        stop_after, stop_before,
        "Stop must never move under the pointer when the first letter is typed"
    );
    assert_eq!(
        send_after, send_before,
        "Send must stay at its fixed slot when typing"
    );

    // 2. Attach an image, queue two waiting follow-ups, expand the multi-message strip,
    //    cancel the first into an empty composer (restoring BOTH text and image), then
    //    type new text and cancel the second (keeping newer typing untouched + stashed Restore).
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        2,
        2,
        image::Rgba([20, 90, 160, 255]),
    ))
    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
    .unwrap();
    visual.update(|window, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            png,
        )));
        assert!(composer::paste_image_explicit(&owner, cx));
        window.draw(cx).clear(cx);
    });
    visual.simulate_click(send_after.center(), gpui::Modifiers::none());
    visual.run_until_parked();

    visual.update(|window, cx| {
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.update(cx, |field, cx| {
            field.replace_text_in_range(None, "Second follow-up", window, cx);
        });
        window.draw(cx).clear(cx);
    });
    visual.simulate_click(send_after.center(), gpui::Modifiers::none());
    visual.run_until_parked();

    // Multiple waiting messages collapse to one toggle row with count; Enter opens once and
    // closes once without double-flipping, and clicking opens the list.
    let toggle = visual
        .debug_bounds("assistant-waiting-toggle")
        .expect("2 waiting messages must collapse into one expandable strip");
    assert!(visual.debug_bounds("assistant-waiting-row-0").is_none());
    visual.update(|window, cx| {
        window.activate_window();
        let field = cx.global::<Assistant>().panels[&owner].field.clone();
        field.read(cx).focus_handle(cx).focus(window, cx);
        window.focus_prev(cx);
        window.draw(cx).clear(cx);
    });
    crate::ui::switch::tests::activate_key(visual, "enter");
    visual.run_until_parked();
    assert!(
        visual.debug_bounds("assistant-waiting-row-0").is_some(),
        "Enter on the waiting-list toggle must flip once and open the list"
    );
    crate::ui::switch::tests::activate_key(visual, "enter");
    visual.run_until_parked();
    assert!(visual.debug_bounds("assistant-waiting-row-0").is_none());
    visual.simulate_click(toggle.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    assert!(visual.debug_bounds("assistant-waiting-row-0").is_some());
    assert!(visual.debug_bounds("assistant-waiting-row-1").is_some());

    // Cancel first waiting message while composer is empty -> text AND image return directly.
    let cancel0 = visual
        .debug_bounds("assistant-waiting-cancel-0")
        .expect("cancel button on waiting row 0");
    visual.simulate_click(cancel0.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.field.read(cx).text(), "First follow-up");
        assert_eq!(
            panel.images.len(),
            1,
            "attached image must return to composer"
        );
        let queued = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .unwrap()
            .get(&key)
            .unwrap()
            .queued();
        assert_eq!(queued, vec!["Second follow-up"]);
    });

    // Now the composer is non-empty ("First follow-up"): cancelling the second waiting message
    // asks nothing, preserves newer typing untouched, and keeps the second draft reachable.
    let cancel_second = visual
        .debug_bounds("assistant-waiting-cancel-0")
        .expect("single waiting row cancel button");
    visual.simulate_click(cancel_second.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        assert_eq!(panel.field.read(cx).text(), "First follow-up");
        assert_eq!(panel.stashed_drafts.len(), 1);
        assert!(
            cx.global::<Assistant>()
                .chats
                .as_ref()
                .unwrap()
                .get(&key)
                .unwrap()
                .queued()
                .is_empty()
        );
    });
    let restore = visual
        .debug_bounds("assistant-stashed-restore")
        .expect("kept draft Restore button must be reachable above the composer");
    visual.simulate_click(restore.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        let text = panel.field.read(cx).text();
        assert!(
            text.contains("First follow-up"),
            "newer typing kept: {text}"
        );
        assert!(
            text.contains("Second follow-up"),
            "kept draft restored: {text}"
        );
        assert!(panel.stashed_drafts.is_empty());
    });
}

#[gpui::test]
fn waiting_cancel_is_bound_to_exact_conversation_and_submission_id(cx: &mut gpui::TestAppContext) {
    use crate::assistant::{
        chat::Outgoing,
        providers::{Driver, Instance},
        runtime::Catalog,
    };

    let (_tmp, owner, codex_key, host, visual) = setup_send_harness(cx, "waiting-bound");
    let claude_key = Key {
        instance: "claude".into(),
        owner: owner.clone(),
    };
    visual.simulate_resize(gpui::size(gpui::px(960.), gpui::px(600.)));

    // Configure both Codex and Claude as enabled and ready.
    visual.update(|window, cx| {
        let mut codex = Instance::slot(Driver::Codex, "codex");
        codex.enabled = true;
        let mut claude = Instance::slot(Driver::Claude, "claude");
        claude.enabled = true;
        let assistant = cx.global_mut::<Assistant>();
        assistant.instances = Some(vec![codex.clone(), claude.clone()]);
        assistant.selected = Some("codex".into());
        assistant
            .catalogs
            .insert("codex".into(), Catalog::Ready(Vec::new()));
        assistant
            .catalogs
            .insert("claude".into(), Catalog::Ready(Vec::new()));
        if let Some(panel) = assistant.panels.get_mut(&owner) {
            panel.instance = Some("codex".into());
            panel.waiting_expanded = true;
        }
        let guard = host.read(cx).viewer.read(cx).agent_tab(cx);
        let guard = crate::assistant::workspace::Guard {
            tab_id: owner.tab.clone(),
            instance: guard.instance,
            content: guard.content,
        };
        let win = window.window_handle().window_id().as_u64();
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let c = chats.open_for_test(&codex_key, Driver::Codex);
        c.status = Status::Streaming;
        c.set_active_turn_for_test(Some(1));
        chats
            .send(
                &codex_key,
                &codex,
                win,
                guard.clone(),
                Outgoing {
                    shown: "First waiting".into(),
                    text: "First waiting".into(),
                    ..Outgoing::default()
                },
            )
            .unwrap();
        // Force distinct guards so all three stay separate queued entries and the
        // expanded 2+ row layout keeps row-0 at the exact same Y after row-0 starts.
        let mut guard2 = guard.clone();
        guard2.content = Some("rev-2".into());
        chats
            .send(
                &codex_key,
                &codex,
                win,
                guard2,
                Outgoing {
                    shown: "Second waiting".into(),
                    text: "Second waiting".into(),
                    ..Outgoing::default()
                },
            )
            .unwrap();
        let mut guard3 = guard.clone();
        guard3.content = Some("rev-3".into());
        chats
            .send(
                &codex_key,
                &codex,
                win,
                guard3,
                Outgoing {
                    shown: "Third waiting".into(),
                    text: "Third waiting".into(),
                    ..Outgoing::default()
                },
            )
            .unwrap();
        window.draw(cx).clear(cx);
    });

    // Sub-case A: first waiting message starts between paint and click.
    // The stale X painted for row 0 must NOT cancel "Second waiting" (now at index 0).
    let cancel0 = visual
        .debug_bounds("assistant-waiting-cancel-0")
        .expect("cancel button for first waiting row");
    let first_id = visual.update(|_, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let first_id = chats.get(&codex_key).unwrap().queued_entries()[0].0;
        // Simulate the first waiting message starting (popped from front of queue without repaint).
        chats.open_for_test(&codex_key, Driver::Codex).status = Status::Idle;
        assert!(chats.take_ready_queued(&codex_key).is_some());
        chats.open_for_test(&codex_key, Driver::Codex).status = Status::Streaming;
        assert_eq!(
            chats.get(&codex_key).unwrap().queued(),
            vec!["Second waiting", "Third waiting"],
            "first waiting message should have started, leaving Second waiting at index 0"
        );
        first_id
    });
    // Click the already-painted X without redrawing first (testing the exact stale handler).
    visual.update(|window, cx| {
        window.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: cancel0.center(),
                modifiers: gpui::Modifiers::none(),
                button: gpui::MouseButton::Left,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: cancel0.center(),
                modifiers: gpui::Modifiers::none(),
                button: gpui::MouseButton::Left,
                click_count: 1,
            }),
            cx,
        );
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        // Direct stale-id cancel is also a no-op once that submission is gone.
        assert!(chats.cancel_queued(&codex_key, first_id).is_none());
        assert_eq!(
            chats.get(&codex_key).unwrap().queued(),
            vec!["Second waiting", "Third waiting"],
            "clicking stale X for the started message must NOT cancel Second waiting"
        );
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .text(),
            "",
            "composer must remain empty when stale X does nothing"
        );
    });

    // Sub-case B: provider changes from codex to claude between paint and click.
    visual.update(|window, cx| {
        let claude = cx
            .global::<Assistant>()
            .instances
            .as_ref()
            .unwrap()
            .iter()
            .find(|i| i.id == "claude")
            .unwrap()
            .clone();
        let guard = host.read(cx).viewer.read(cx).agent_tab(cx);
        let guard = crate::assistant::workspace::Guard {
            tab_id: owner.tab.clone(),
            instance: guard.instance,
            content: guard.content,
        };
        let win = window.window_handle().window_id().as_u64();
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        // Keep codex non-busy briefly so queuing on claude does not retire codex's queue.
        chats.open_for_test(&codex_key, Driver::Codex).status = Status::Idle;
        let claude_chat = chats.open_for_test(&claude_key, Driver::Claude);
        claude_chat.status = Status::Streaming;
        claude_chat.set_active_turn_for_test(Some(10));
        chats
            .send(
                &claude_key,
                &claude,
                win,
                guard,
                Outgoing {
                    shown: "Claude waiting".into(),
                    text: "Claude waiting".into(),
                    ..Outgoing::default()
                },
            )
            .unwrap();
        chats.open_for_test(&codex_key, Driver::Codex).status = Status::Streaming;
        // Paint with codex selected (showing "Second waiting").
        window.draw(cx).clear(cx);
    });
    let cancel_codex = visual
        .debug_bounds("assistant-waiting-cancel-0")
        .expect("cancel button for codex waiting row");
    // Switch provider to claude without redrawing, then click the painted X.
    visual.update(|_, cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.selected = Some("claude".into());
        assistant.panels.get_mut(&owner).unwrap().instance = Some("claude".into());
    });
    visual.simulate_click(cancel_codex.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let chats = cx.global::<Assistant>().chats.as_ref().unwrap();
        assert_eq!(
            chats.get(&claude_key).unwrap().queued(),
            vec!["Claude waiting"],
            "stale X from codex must NEVER cancel claude's waiting message"
        );
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .text(),
            "",
            "stale X from codex must NOT inject codex draft into claude's composer"
        );
    });
}

#[gpui::test]
fn stop_is_bound_to_conversation_and_turn_and_waiting_can_cancel_while_stopping(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::{
        chat::Outgoing,
        providers::{Driver, Instance},
        runtime::Catalog,
    };

    let (_tmp, owner, codex_key, host, visual) = setup_send_harness(cx, "stop-bound");
    let claude_key = Key {
        instance: "claude".into(),
        owner: owner.clone(),
    };
    visual.simulate_resize(gpui::size(gpui::px(960.), gpui::px(600.)));

    visual.update(|window, cx| {
        let mut codex = Instance::slot(Driver::Codex, "codex");
        codex.enabled = true;
        let mut claude = Instance::slot(Driver::Claude, "claude");
        claude.enabled = true;
        let assistant = cx.global_mut::<Assistant>();
        assistant.instances = Some(vec![codex, claude]);
        assistant.selected = Some("codex".into());
        assistant
            .catalogs
            .insert("codex".into(), Catalog::Ready(Vec::new()));
        assistant
            .catalogs
            .insert("claude".into(), Catalog::Ready(Vec::new()));
        assistant.panels.get_mut(&owner).unwrap().instance = Some("codex".into());

        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let c = chats.open_for_test(&codex_key, Driver::Codex);
        c.status = Status::Streaming;
        c.set_active_turn_for_test(Some(1));
        window.draw(cx).clear(cx);
    });

    // Sub-case A: Stop painted for turn 1 must NOT stop turn 2 if turn 2 starts before click.
    // Exercise both an immediate pre-repaint click (stale handler) and a mid-click repaint.
    let stop_bounds = visual
        .debug_bounds("assistant-stop")
        .expect("Stop button painted for turn 1");
    visual.update(|window, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let c = chats.open_for_test(&codex_key, Driver::Codex);
        c.status = Status::Streaming;
        c.set_active_turn_for_test(Some(2));
        window.dispatch_event(
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                position: stop_bounds.center(),
                modifiers: gpui::Modifiers::none(),
                button: gpui::MouseButton::Left,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                position: stop_bounds.center(),
                modifiers: gpui::Modifiers::none(),
                button: gpui::MouseButton::Left,
                click_count: 1,
            }),
            cx,
        );
    });
    visual.run_until_parked();
    visual.update(|_, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        assert!(!chats.stop_turn(&codex_key, Some(1)));
        let c = chats.get(&codex_key).unwrap();
        assert_eq!(
            c.status,
            Status::Streaming,
            "Stop painted for turn 1 must NOT stop turn 2"
        );
        assert_eq!(c.active_turn(), Some(2));
    });

    // Sub-case B: Stop painted for codex must NOT stop claude after switching provider.
    visual.update(|window, cx| {
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let claude_chat = chats.open_for_test(&claude_key, Driver::Claude);
        claude_chat.status = Status::Streaming;
        claude_chat.set_active_turn_for_test(Some(2));
        window.draw(cx).clear(cx);
    });
    let stop_codex = visual
        .debug_bounds("assistant-stop")
        .expect("Stop button painted for codex");
    visual.update(|_, cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.selected = Some("claude".into());
        assistant.panels.get_mut(&owner).unwrap().instance = Some("claude".into());
    });
    visual.simulate_click(stop_codex.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let claude_chat = cx
            .global::<Assistant>()
            .chats
            .as_ref()
            .unwrap()
            .get(&claude_key)
            .unwrap();
        assert_eq!(
            claude_chat.status,
            Status::Streaming,
            "Stop painted for codex must NOT stop claude"
        );
    });

    // Sub-case C: While Stopping, a waiting message can still be taken back cleanly.
    visual.update(|window, cx| {
        let assistant = cx.global_mut::<Assistant>();
        assistant.selected = Some("codex".into());
        assistant.panels.get_mut(&owner).unwrap().instance = Some("codex".into());
        let codex = assistant
            .instances
            .as_ref()
            .unwrap()
            .iter()
            .find(|i| i.id == "codex")
            .unwrap()
            .clone();
        let guard = host.read(cx).viewer.read(cx).agent_tab(cx);
        let guard = crate::assistant::workspace::Guard {
            tab_id: owner.tab.clone(),
            instance: guard.instance,
            content: guard.content,
        };
        let win = window.window_handle().window_id().as_u64();
        let chats = cx.global_mut::<Assistant>().chats.as_mut().unwrap();
        let c = chats.open_for_test(&codex_key, Driver::Codex);
        c.status = Status::Streaming;
        c.set_active_turn_for_test(Some(3));
        // Queuing a steer transitions the turn into Status::Stopping.
        chats
            .send(
                &codex_key,
                &codex,
                win,
                guard,
                Outgoing {
                    shown: "Take back while stopping".into(),
                    text: "Take back while stopping".into(),
                    ..Outgoing::default()
                },
            )
            .unwrap();
        assert_eq!(chats.get(&codex_key).unwrap().status, Status::Stopping);
        window.draw(cx).clear(cx);
    });
    let cancel_stopping = visual
        .debug_bounds("assistant-waiting-cancel-0")
        .expect("waiting cancel button must stay available while Stopping");
    visual.simulate_click(cancel_stopping.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let chats = cx.global::<Assistant>().chats.as_ref().unwrap();
        let c = chats.get(&codex_key).unwrap();
        assert_eq!(c.status, Status::Stopping);
        assert!(
            c.queued().is_empty(),
            "waiting message must be removable while Stopping"
        );
        assert_eq!(
            cx.global::<Assistant>().panels[&owner]
                .field
                .read(cx)
                .text(),
            "Take back while stopping"
        );
    });
}

#[gpui::test]
fn restore_stashed_draft_waits_while_ime_is_composing_and_keeps_draft_intact(
    cx: &mut gpui::TestAppContext,
) {
    use crate::assistant::chat::Outgoing;
    use gpui::EntityInputHandler as _;

    let (_tmp, owner, _key, _host, visual) = setup_send_harness(cx, "restore-ime");
    visual.simulate_resize(gpui::size(gpui::px(960.), gpui::px(600.)));

    visual.update(|window, cx| {
        let panel = cx.global_mut::<Assistant>().panels.get_mut(&owner).unwrap();
        panel.stashed_drafts.push(Outgoing {
            shown: "Kept waiting draft".into(),
            text: "Kept waiting draft".into(),
            ..Outgoing::default()
        });
        let field = panel.field.clone();
        field.update(cx, |field, cx| {
            field.replace_and_mark_text_in_range(None, "nihon", None, window, cx);
        });
        assert!(
            field.read(cx).is_composing(),
            "IME composition must be active before clicking Restore"
        );
        window.draw(cx).clear(cx);
    });

    let restore = visual
        .debug_bounds("assistant-stashed-restore")
        .expect("Restore button for kept draft");
    visual.simulate_click(restore.center(), gpui::Modifiers::none());
    visual.run_until_parked();

    // While composing: IME preedit must remain active & uncommitted, and the kept draft must stay.
    visual.update(|window, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        let field = panel.field.read(cx);
        assert!(
            field.is_composing(),
            "Restore must NOT commit unfinished IME composition"
        );
        assert_eq!(field.text(), "nihon");
        assert_eq!(
            panel.stashed_drafts.len(),
            1,
            "kept draft must remain in stashed_drafts while composing"
        );
        assert_eq!(panel.stashed_drafts[0].shown, "Kept waiting draft");

        // Now finish IME composition and draw again.
        let field_entity = panel.field.clone();
        field_entity.update(cx, |field, cx| {
            field.replace_text_in_range(None, "日本", window, cx);
        });
        assert!(!field_entity.read(cx).is_composing());
        window.draw(cx).clear(cx);
    });

    // After composition finishes, clicking Restore accepts the draft and removes it from stashed_drafts.
    let restore = visual
        .debug_bounds("assistant-stashed-restore")
        .expect("Restore button after IME commits");
    visual.simulate_click(restore.center(), gpui::Modifiers::none());
    visual.run_until_parked();
    visual.update(|_, cx| {
        let panel = &cx.global::<Assistant>().panels[&owner];
        let text = panel.field.read(cx).text();
        assert!(text.contains("日本"), "committed IME text kept: {text}");
        assert!(
            text.contains("Kept waiting draft"),
            "kept draft restored once IME finished: {text}"
        );
        assert!(
            panel.stashed_drafts.is_empty(),
            "kept draft removed only after field accepted it"
        );
    });
}
