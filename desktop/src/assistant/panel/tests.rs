use super::{
    composer::{PRESETS, composer_field_width, paste_image, remove_image, workflow},
    header::next_instance,
    timeline::{busy_status_text, copy_transcript_text, render_markdown},
    *,
};
use crate::assistant::{chat::Status, models, runtime::CopiedTarget};
use gpui::EntityInputHandler;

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
    });
}

#[test]
fn presets_carry_electrons_workflows() {
    for (_, _, prompt) in PRESETS {
        assert!(workflow(prompt).len() > 900, "{prompt}");
    }
    assert!(
        workflow("evb_rebuild_verified_bookmarks").starts_with("Build or correct PDF bookmarks")
    );
    assert!(
        workflow("evb_number_pages_from_printed_pages")
            .starts_with("Reconstruct the PDF page labels")
    );
    assert!(
        workflow("evb_check_document_prep")
            .starts_with("Check whether the active EVB Viewer document")
    );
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
                Some(CopiedTarget::Code(0, 0)),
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
            composer_field_width(ASSISTANT_WIDTH_MAX as f32)
        );
    });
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
