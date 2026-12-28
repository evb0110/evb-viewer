use super::*;

/// All indirect annotation object IDs listed in `page`'s `/Annots` array.
pub(crate) fn page_listed_annotation_ids(
    source: &Document,
    page: ObjectId,
) -> Result<HashSet<ObjectId>> {
    #[cfg(test)]
    THREAD_OWNER_ANNOTS_SCANS.with(|count| count.set(count.get().saturating_add(1)));
    Ok(page_annotation_array(source, source.get_dictionary(page)?)?
        .iter()
        .filter_map(|entry| entry.as_reference().ok())
        .collect())
}

#[cfg(test)]
thread_local! {
    static THREAD_OWNER_ANNOTS_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_thread_owner_annots_scans() {
    THREAD_OWNER_ANNOTS_SCANS.with(|count| count.set(0));
}

#[cfg(test)]
pub(crate) fn thread_owner_annots_scans() -> usize {
    THREAD_OWNER_ANNOTS_SCANS.with(std::cell::Cell::get)
}

/// The terminal owner of an annotation's thread, found by following reply and
/// popup links to the note that every member answers to.
pub(crate) fn thread_owner<'a>(
    source: &'a Document,
    annotation: &'a Dictionary,
    page: ObjectId,
    listed: &HashSet<ObjectId>,
) -> Result<&'a Dictionary> {
    let mut owner = annotation;
    let mut seen = HashSet::new();
    while let Some((id, parent)) = [b"IRT".as_slice(), b"Parent".as_slice()]
        .into_iter()
        .filter_map(|key| annotation_related_ref(owner, key))
        .filter_map(|id| source.get_dictionary(id).ok().map(|parent| (id, parent)))
        .find(|(id, parent)| {
            parent.has(b"Subtype")
                && (listed.contains(id)
                    || parent.get(b"P").and_then(Object::as_reference).ok() == Some(page))
        })
    {
        if !seen.insert(id) {
            break;
        }
        if seen.len() > 127 {
            return Err("annotation ownership is too deep".into());
        }
        owner = parent;
    }
    Ok(owner)
}

/// The owner of a thread and what a split asks about it.
struct SplitOwner<'a> {
    source: &'a Document,
    owner: &'a Dictionary,
    note: bool,
    rect: Option<PdfRect>,
}

fn holds_centre(area: PdfRect, rect: PdfRect) -> bool {
    let (x, y) = ((rect.x1 + rect.x2) / 2.0, (rect.y1 + rect.y2) / 2.0);
    x >= area.x1 && x < area.x2 && y >= area.y1 && y < area.y2
}

impl SplitOwner<'_> {
    /// A note sits on the output that holds its marker centre, as an overlay note
    /// does, so a thread is placed as a unit by the centre of its owner. A page box
    /// wider than its crop can reach a note the facing output owns by its source
    /// clip; that note is the facing output's alone. Non-note owners are kept on
    /// every output their geometry touches (so one crossing a cut stays on both).
    /// An owner without a readable positive-area rectangle is kept rather than dropped.
    fn shown_on(&self, output: &crate::split_output::SplitOutputPage) -> bool {
        let Some(rect) = self.rect else {
            return true;
        };
        let matrix = crate::split_output::split_annotation_matrix(output.transform);
        let placed = PdfMatrix::from_values(matrix).bounds(rect);
        if self.note {
            let facing_owns = output.facing_clip.is_some_and(|clip| {
                holds_centre(clip, rect)
                    && !(output.source_output_index == 0
                        && output
                            .source_clip
                            .is_some_and(|own| holds_centre(own, rect)))
            });
            return holds_centre(output.crop, placed) && !facing_owns;
        }
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return true;
        }
        let meets =
            |matrix, rect, view| annotation_meets_view(self.source, self.owner, matrix, rect, view);
        output
            .source_clip
            .is_none_or(|clip| meets([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], rect, clip))
            && meets(matrix, placed, output.crop)
    }

    /// Whether the owner belongs to the part of the source page that was kept on
    /// purpose. A note goes by its marker centre, as on an output; so does a mark
    /// without area, such as a level line.
    fn in_kept_region(&self, output: &crate::split_output::SplitOutputPage) -> bool {
        let (Some((matrix, kept)), Some(rect)) = (output.kept_region, self.rect) else {
            return true;
        };
        let placed = PdfMatrix::from_values(matrix).bounds(rect);
        if self.note || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return holds_centre(kept, placed);
        }
        annotation_meets_view(self.source, self.owner, matrix, placed, kept)
    }

    /// How far the owner's centre lies, in source units, from what `output` shows.
    /// Endless for a note whose marker is larger than the page: it cannot stay there.
    fn distance_to(&self, output: &crate::split_output::SplitOutputPage) -> f64 {
        let Some(rect) = self.rect else {
            return 0.0;
        };
        let matrix = crate::split_output::split_annotation_matrix(output.transform);
        let placed = PdfMatrix::from_values(matrix).bounds(rect);
        let page = output.crop;
        if self.note && (placed.width() > page.width() || placed.height() > page.height()) {
            return f64::INFINITY;
        }
        let (area, rect, scale) = output
            .source_clip
            .map_or((page, placed, matrix[0]), |clip| (clip, rect, 1.0));
        let outside = |at: f64, low: f64, high: f64| (low - at).max(at - high).max(0.0);
        let (x, y) = ((rect.x1 + rect.x2) / 2.0, (rect.y1 + rect.y2) / 2.0);
        outside(x, area.x1, area.x2).hypot(outside(y, area.y1, area.y2)) / scale
    }
}

/// Whether output `index` keeps `annotation`: when it shows the owner of its
/// thread, or when no output cut from the same source page does and this one is
/// the nearest, so cropping a margin or the space between two halves loses no
/// comment. A note stays out when the source page did not show it either, and
/// every annotation does when its part of the page was left out on purpose.
pub(crate) fn keep_split_annotation(
    source: &Document,
    outputs: &[crate::split_output::SplitOutputPage],
    index: usize,
    annotation: &Dictionary,
    listed: &HashSet<ObjectId>,
    source_view: PdfRect,
    source_rotation: i64,
    page_operation: bool,
) -> Result<bool> {
    let output = &outputs[index];
    let owner = thread_owner(source, annotation, output.source_id, listed)?;
    let subtype = owner
        .get(b"Subtype")
        .ok()
        .and_then(|object| source.resolved(object).ok())
        .and_then(|object| object.as_name().ok());
    let note = matches!(subtype, Some(b"Text" | b"Popup"))
        || is_free_text_note_marker(source, owner, source_view, source_rotation);
    let owner = SplitOwner {
        source,
        owner,
        note,
        rect: if note {
            read_pdf_rect_from_dict(source, owner)
        } else {
            annotation_bounds(source, owner)
        },
    };
    if page_operation && note && owner.rect.is_none() {
        return Err("cannot keep a note on its output page".into());
    }
    if !owner.in_kept_region(output) {
        return Ok(false);
    }
    if owner.shown_on(output) {
        return Ok(true);
    }
    if !page_operation && note
        && !owner
            .rect
            .is_some_and(|rect| holds_centre(source_view, rect))
    {
        return Ok(false);
    }
    // The outputs of one source page stand side by side, at most two of them.
    let first = index - output.source_output_index;
    let siblings = first..outputs.len().min(first + 2);
    let siblings = siblings.filter(|&at| {
        outputs[at].source_id == output.source_id && outputs[at].source_output_index == at - first
    });
    let mut nearest = (None, f64::INFINITY);
    for at in siblings {
        if owner.shown_on(&outputs[at]) {
            return Ok(false);
        }
        let distance = owner.distance_to(&outputs[at]);
        if distance < nearest.1 {
            nearest = (Some(at), distance);
        }
    }
    if page_operation && note && nearest.0.is_none() {
        return Err("cannot keep a note on its output page".into());
    }
    Ok(nearest.0 == Some(index))
}

/// Allocate from all retained page lists before rebinding any thread link.
/// Each related annotation resolves to its listed copy on this output, or to
/// its first listed output on another page. A removed target loses its link,
/// leaving the text intact instead of inventing an unlisted annotation.
pub(crate) fn transform_split_annotations(
    source: &Document,
    target: &mut Document,
    pages: &mut [crate::split_output::SplitOutputPage],
    page_index: &HashMap<ObjectId, usize>,
    detach: Option<&crate::page_structure_edit::FormDetachment>,
    poll: &mut dyn FnMut() -> Result<()>,
) -> Result<crate::split_output::SplitAnnotationMap> {
    let (copies, pending) = crate::split_output::allocate_split_annotations(source, target, pages, detach.is_some(), poll)?;
    let named_destinations = crate::internal_destinations::NamedDestinations::new(source);
    let mut previous = None;
    for (index, copy_id, mut annotation) in pending {
        if previous != Some(index) { poll()?; previous = Some(index); }
        let output = &pages[index];
        for key in [b"IRT".as_slice(), b"Parent".as_slice(), b"Popup".as_slice()] {
            let Some(related) = annotation_related_ref(&annotation, key) else {
                continue;
            };
            // Widget /Parent links are field-tree edges, rewritten by the form owner.
            if !source
                .get_dictionary(related)
                .is_ok_and(|member| member.has(b"Subtype"))
            {
                continue;
            }
            match copies.get(&related).and_then(|copies| {
                copies
                    .iter()
                    .find(|(page, _)| *page == output.id)
                    .or_else(|| copies.first())
            }) {
                Some((_, id)) => annotation.set(key, *id),
                None => {
                    annotation.remove(key);
                    if key == b"IRT" {
                        annotation.remove(b"RT");
                    }
                }
            }
        }
        if annotation.has(b"P") {
            annotation.set("P", output.id);
        }
        let note_copy = NoteCopy {
            source,
            source_page_id: output.source_id,
            matrix: crate::split_output::split_annotation_matrix(output.transform),
            view: output.crop,
            rotation: resolve_page_rotation(source, output.source_id)?,
        };
        (|| -> Result<()> {
            if let Some(detach) = detach {
                if detach.signed && crate::page_structure_edit::has_signature_value(source, &annotation) {
                    annotation.remove(b"V");
                }
                // Source coordinates do not move in a page split. Keep even an invisible
                // signature's appearance bytes; only fit a note whose marker needs it.
                if output.preserve_page {
                    return Ok(());
                }
                let note = crate::note_placement::prepare_note_copy(source, &mut annotation, source, output.source_id)?;
                crate::note_placement::fit_note_to_view(source, &mut annotation, output.crop, note_copy.rotation, note)
            } else {
                crate::split_navigation::place_split_copy(
                    target, &mut annotation, source, &note_copy, page_index, &named_destinations,
                )
            }
        })().map_err(|error| match page_index.get(&output.source_id) {
            Some(index) => evb_native_support::page_error(index + 1, error).into(),
            None => error,
        })?;
        target.set_object(copy_id, annotation);
    }
    Ok(copies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    #[test]
    fn thread_ownership_builds_annots_set_once_for_5000_annotations_and_preserves_semantics() {
        let mut source = Document::with_version("1.5");
        let pages_id = source.new_object_id();
        let page_id = source.new_object_id();

        let mut annots = Vec::with_capacity(5_000);
        // 1. Cycle pair (A <-> B) must terminate cleanly.
        let cycle_a = source.new_object_id();
        let cycle_b = source.new_object_id();
        source.objects.insert(
            cycle_a,
            Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
                "IRT" => cycle_b,
                "P" => page_id,
            }),
        );
        source.objects.insert(
            cycle_b,
            Object::Dictionary(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Text",
                "Rect" => vec![10.into(), 10.into(), 20.into(), 20.into()],
                "IRT" => cycle_a,
                "P" => page_id,
            }),
        );
        annots.push(Object::Reference(cycle_a));
        annots.push(Object::Reference(cycle_b));

        // 2. Unlisted root matched only via /P reference.
        let unlisted_owner = source.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![15.into(), 15.into(), 25.into(), 25.into()],
            "Contents" => Object::string_literal("Unlisted /P owner"),
            "P" => page_id,
        });
        let reply_to_unlisted = source.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![180.into(), 15.into(), 190.into(), 25.into()],
            "IRT" => unlisted_owner,
            "P" => page_id,
        });
        annots.push(Object::Reference(reply_to_unlisted));

        // 3. Fill up to 5,000 annotations with root/reply/popup triples.
        let mut expected_left_threads = 0usize;
        let mut expected_right_threads = 0usize;
        for index in 0..1_665_usize {
            let on_left = index % 2 == 0;
            let x = if on_left { 20 } else { 150 };
            if on_left {
                expected_left_threads += 1;
            } else {
                expected_right_threads += 1;
            }
            let root = source.new_object_id();
            let reply = source.new_object_id();
            let popup = source.new_object_id();
            source.objects.insert(
                root,
                Object::Dictionary(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Text",
                    "Rect" => vec![x.into(), 20.into(), (x + 10).into(), 30.into()],
                    "Popup" => popup,
                    "P" => page_id,
                }),
            );
            source.objects.insert(
                reply,
                Object::Dictionary(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Text",
                    // Deliberately place reply on opposite half to prove thread follows owner centre.
                    "Rect" => vec![(170 - x).into(), 20.into(), (180 - x).into(), 30.into()],
                    "IRT" => root,
                    "P" => page_id,
                }),
            );
            source.objects.insert(
                popup,
                Object::Dictionary(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Popup",
                    "Rect" => vec![(170 - x).into(), 40.into(), (190 - x).into(), 60.into()],
                    "Parent" => root,
                    "P" => page_id,
                }),
            );
            annots.push(Object::Reference(root));
            annots.push(Object::Reference(reply));
            annots.push(Object::Reference(popup));
        }
        assert!(annots.len() >= 4_998);

        source.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 100.into()],
                "Annots" => annots,
            }),
        );
        source.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![Object::Reference(page_id)],
                "Count" => 1,
            }),
        );
        let catalog_id = source.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        source.trailer.set("Root", catalog_id);

        let mut target = Document::with_version("1.5");
        let left_id = target.new_object_id();
        let right_id = target.new_object_id();
        let mut split_pages = vec![
            crate::split_output::SplitOutputPage {
                preserve_page: false,
                source_id: page_id,
                id: left_id,
                page: dictionary! {
                    "Type" => "Page",
                    "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
                    "Annots" => Vec::<Object>::new(),
                },
                crop: PdfRect {
                    x1: 0.0,
                    y1: 0.0,
                    x2: 100.0,
                    y2: 100.0,
                },
                source_clip: None,
                facing_clip: None,
                source_output_index: 0,
                kept_region: None,
                transform: None,
            },
            crate::split_output::SplitOutputPage {
                preserve_page: false,
                source_id: page_id,
                id: right_id,
                page: dictionary! {
                    "Type" => "Page",
                    "MediaBox" => vec![100.into(), 0.into(), 200.into(), 100.into()],
                    "Annots" => Vec::<Object>::new(),
                },
                crop: PdfRect {
                    x1: 100.0,
                    y1: 0.0,
                    x2: 200.0,
                    y2: 100.0,
                },
                source_clip: None,
                facing_clip: None,
                source_output_index: 1,
                kept_region: None,
                transform: None,
            },
        ];

        reset_thread_owner_annots_scans();
        let page_index = HashMap::from([(page_id, 0)]);
        let _copies =
            transform_split_annotations(&source, &mut target, &mut split_pages, &page_index, None, &mut || Ok(()))
                .unwrap();
        // Built ONCE for the shared source page across both split halves (not 10,000 times!).
        assert_eq!(thread_owner_annots_scans(), 1);

        let left_annots = split_pages[0]
            .page
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        let right_annots = split_pages[1]
            .page
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        // Left holds: 2 cycle annots + 1 reply_to_unlisted (whose /P owner is at x=15..25) + 3 * expected_left_threads
        assert_eq!(left_annots.len(), 3 + expected_left_threads * 3);
        // Right holds: 3 * expected_right_threads
        assert_eq!(right_annots.len(), expected_right_threads * 3);
    }

    #[test]
    fn split_keeps_non_note_annotations_only_on_halves_they_touch_and_crossing_on_both() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();

        let left_square = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![22.into(), 40.into(), 47.into(), 80.into()],
            "Contents" => Object::string_literal("left note"),
            "P" => page_id,
        });
        let left_reply = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Text",
            "Rect" => vec![180.into(), 40.into(), 195.into(), 55.into()],
            "Contents" => Object::string_literal("reply to left"),
            "IRT" => left_square,
            "P" => page_id,
        });
        let right_square = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![170.into(), 40.into(), 195.into(), 80.into()],
            "Contents" => Object::string_literal("right note"),
            "P" => page_id,
        });
        let crossing_square = doc.add_object(dictionary! {
            "Type" => "Annot",
            "Subtype" => "Square",
            "Rect" => vec![100.into(), 100.into(), 140.into(), 130.into()],
            "Contents" => Object::string_literal("crossing note"),
            "P" => page_id,
        });

        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 240.into(), 160.into()],
                "Annots" => vec![
                    left_square.into(),
                    left_reply.into(),
                    right_square.into(),
                    crossing_square.into(),
                ],
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);

        let mut input = Vec::new();
        doc.save_to(&mut input).unwrap();

        let read_contents = |bytes: &[u8], page_num: u32| -> Vec<String> {
            let out = Document::load_mem(bytes).unwrap();
            let pid = out.get_pages()[&page_num];
            let annots = page_annotation_array(&out, out.get_dictionary(pid).unwrap()).unwrap();
            annots
                .iter()
                .map(|entry| {
                    let dict = out.resolved(entry).unwrap().as_dict().unwrap();
                    pdf_string_to_text(out.resolved(dict.get(b"Contents").unwrap()).unwrap())
                        .unwrap()
                })
                .collect()
        };

        // 1. Plain split at x=120 without contentTransform.
        let plain_split = br#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":120,"height":160}},{"cropRect":{"x":120,"y":0,"width":120,"height":160}}]}]}"#;
        let out = crate::split_pages::split_pages_bytes(&input, plain_split).unwrap();
        assert_eq!(
            read_contents(&out.data, 1),
            vec!["left note", "reply to left", "crossing note"]
        );
        assert_eq!(
            read_contents(&out.data, 2),
            vec!["right note", "crossing note"]
        );

        // 2. Padded-canvas split with sourceClipRect wider output box: sourceClipRect still excludes the other half.
        let clipped_split = br#"{"pages":[{"sourcePageIndex":0,"rotationQuarterTurns":0,"outputs":[{"cropRect":{"x":0,"y":0,"width":220,"height":180},"sourceClipRect":{"x":0,"y":0,"width":120,"height":160},"contentTransform":{"scale":1,"translateX":10,"translateY":10}},{"cropRect":{"x":0,"y":0,"width":220,"height":180},"sourceClipRect":{"x":120,"y":0,"width":120,"height":160},"contentTransform":{"scale":1,"translateX":-110,"translateY":10}}]}]}"#;
        let out_clipped = crate::split_pages::split_pages_bytes(&input, clipped_split).unwrap();
        assert_eq!(
            read_contents(&out_clipped.data, 1),
            vec!["left note", "reply to left", "crossing note"]
        );
        assert_eq!(
            read_contents(&out_clipped.data, 2),
            vec!["right note", "crossing note"]
        );
    }

    #[test]
    fn split_keeps_a_comment_no_output_shows_once_on_the_nearest_one() {
        let mut doc = Document::with_version("1.7");
        let pages_id = doc.new_object_id();
        let page_id = doc.new_object_id();
        let annots: Vec<Object> = [
            ("Square", [112, 60, 126, 80], "gutter box"),
            ("Text", [224, 60, 236, 72], "margin note"),
            ("Text", [300, 60, 312, 72], "off the page"),
        ]
        .into_iter()
        .map(|(subtype, rect, text)| {
            doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => subtype,
                "Rect" => rect.map(Object::from).to_vec(),
                "Contents" => Object::string_literal(text),
                "P" => page_id,
            })
            .into()
        })
        .collect();
        doc.objects.insert(
            page_id,
            Object::Dictionary(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 240.into(), 160.into()],
                "Annots" => annots,
            }),
        );
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut input = Vec::new();
        doc.save_to(&mut input).unwrap();

        let split = |page: &str| -> Vec<Vec<(String, PdfRect)>> {
            let plan =
                format!(r#"{{"pages":[{{"sourcePageIndex":0,"rotationQuarterTurns":0,{page}}}]}}"#);
            let out = crate::split_pages::split_pages_bytes(&input, plan.as_bytes()).unwrap();
            let out = Document::load_mem(&out.data).unwrap();
            out.get_pages()
                .values()
                .map(|page| {
                    page_annotation_array(&out, out.get_dictionary(*page).unwrap())
                        .unwrap()
                        .iter()
                        .map(|entry| {
                            let note = out.resolved(entry).unwrap().as_dict().unwrap();
                            let text = out.resolved(note.get(b"Contents").unwrap()).unwrap();
                            (
                                pdf_string_to_text(text).unwrap(),
                                read_pdf_rect_from_dict(&out, note).unwrap(),
                            )
                        })
                        .collect()
                })
                .collect()
        };
        let names = |pages: &[Vec<(String, PdfRect)>]| -> Vec<Vec<String>> {
            pages
                .iter()
                .map(|page| page.iter().map(|(name, _)| name.clone()).collect())
                .collect()
        };

        // Two halves whose crops leave the gutter and the outer margin out.
        let halves = split(
            r#""outputs":[{"cropRect":{"x":20,"y":20,"width":80,"height":120}},{"cropRect":{"x":130,"y":20,"width":80,"height":120}}]"#,
        );
        assert_eq!(
            names(&halves),
            [vec![], vec!["gutter box", "margin note"]],
            "each comment stays once, on the nearest half"
        );
        // A note is moved onto its page, where a reader shows it.
        assert_eq!((halves[1][1].1.x1, halves[1][1].1.x2), (198.0, 210.0));

        let one = r#""outputs":[{"cropRect":{"x":20,"y":20,"width":80,"height":120}}]"#;
        assert_eq!(
            names(&split(one)),
            [vec!["gutter box", "margin note"]],
            "one page that nobody cut on purpose keeps every comment"
        );
        // A page smaller than the marker cannot take the note; the split still succeeds.
        let narrow = split(
            r#""outputs":[{"cropRect":{"x":20,"y":20,"width":80,"height":120}},{"cropRect":{"x":214,"y":20,"width":8,"height":120}}]"#,
        );
        assert_eq!(names(&narrow), [vec!["gutter box", "margin note"], vec![]]);
        // The left half was kept on purpose, in the space of a raster twice as fine.
        // Marks of the other half leave the file, also where a wide page box shows them.
        let kept = |x: i32, width: i32| {
            format!(
                r#""keptRegion":{{"matrix":[2,0,0,-2,0,320],"rect":{{"x":{x},"y":0,"width":{width},"height":320}}}}"#
            )
        };
        assert_eq!(
            names(&split(&format!("{},{one}", kept(0, 200)))),
            [Vec::<String>::new()]
        );
        let wide = r#""outputs":[{"cropRect":{"x":0,"y":0,"width":240,"height":160}}]"#;
        assert_eq!(
            names(&split(&format!("{},{wide}", kept(0, 200)))),
            [Vec::<String>::new()]
        );
        // What the crop of the kept half took off stays with it.
        assert_eq!(
            names(&split(&format!("{},{one}", kept(0, 240)))),
            [vec!["gutter box"]]
        );
        let right = r#""outputs":[{"cropRect":{"x":130,"y":20,"width":80,"height":120}}]"#;
        assert_eq!(
            names(&split(&format!("{},{right}", kept(260, 220)))),
            [vec!["margin note"]]
        );
    }
}
