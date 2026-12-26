use super::model::{
    FF_COMB, FF_COMBO, FF_FILE_SELECT, FF_MULTI_SELECT, FF_NO_TOGGLE_TO_OFF, FF_PASSWORD,
    FF_PUSHBUTTON, FF_RADIO, FF_RADIOS_IN_UNISON, FF_REQUIRED, FF_RICH_TEXT, MAX_FORM_TEXT_BYTES,
};
use super::*;
use crate::pdf_source::SourcePdf;
use flate2::{write::ZlibEncoder, Compression};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream, StringFormat};
use std::io::Write as _;

fn s(text: &str) -> Object {
    Object::string_literal(text)
}

fn rect(x1: i64, y1: i64, x2: i64, y2: i64) -> Object {
    Object::Array(vec![x1.into(), y1.into(), x2.into(), y2.into()])
}

fn base_doc(n: usize) -> (Document, ObjectId, Vec<ObjectId>) {
    let mut doc = Document::with_version("1.7");
    let pid = doc.new_object_id();
    let pages: Vec<_> = (0..n)
        .map(|_| doc.add_object(dictionary! { "Type" => "Page", "Parent" => pid, "MediaBox" => rect(0, 0, 612, 792) }))
        .collect();
    let kids: Vec<Object> = pages.iter().copied().map(Object::Reference).collect();
    doc.objects.insert(
        pid,
        Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => n as i64, "Kids" => kids }),
    );
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pid });
    doc.trailer.set("Root", cat);
    (doc, cat, pages)
}

fn set_form(doc: &mut Document, cat: ObjectId, form: Dictionary) -> ObjectId {
    let id = doc.add_object(form);
    doc.get_dictionary_mut(cat).unwrap().set("AcroForm", id);
    id
}

fn set_fields(doc: &mut Document, cat: ObjectId, ids: &[ObjectId]) -> ObjectId {
    let arr: Vec<Object> = ids.iter().copied().map(Object::Reference).collect();
    set_form(doc, cat, dictionary! { "Fields" => arr })
}

fn push_annot(doc: &mut Document, page: ObjectId, annot: Object) {
    let pd = doc.get_dictionary_mut(page).unwrap();
    if let Ok(Object::Array(arr)) = pd.get_mut(b"Annots") {
        arr.push(annot);
    } else {
        pd.set("Annots", Object::Array(vec![annot]));
    }
}

fn w(doc: &mut Document, page: ObjectId, mut d: Dictionary) -> ObjectId {
    d.set("Subtype", "Widget");
    if !d.has(b"Rect") {
        d.set("Rect", rect(0, 0, 50, 20));
    }
    let id = doc.add_object(d);
    push_annot(doc, page, id.into());
    id
}

fn tx(doc: &mut Document, page: ObjectId, name: &str) -> ObjectId {
    w(doc, page, dictionary! { "FT" => "Tx", "T" => s(name) })
}

fn link(doc: &mut Document, parent: ObjectId, kids: &[ObjectId]) {
    for &k in kids {
        doc.get_dictionary_mut(k).unwrap().set("Parent", parent);
    }
}

fn ap(doc: &mut Document, names: &[&[u8]]) -> Dictionary {
    let mut n = Dictionary::new();
    for &name in names {
        let st = doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
        n.set(name.to_vec(), Object::Reference(st));
    }
    dictionary! { "N" => Object::Dictionary(n) }
}

fn utf16be(text: &str) -> Object {
    let mut b = vec![0xFE, 0xFF];
    text.encode_utf16()
        .for_each(|u| b.extend_from_slice(&u.to_be_bytes()));
    Object::String(b, StringFormat::Hexadecimal)
}

fn zlib(raw: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).unwrap();
    enc.finish().unwrap()
}

fn f<'a>(form: &'a FormDocument, name: &str) -> &'a FormField {
    form.fields
        .iter()
        .find(|x| x.full_name == name)
        .unwrap_or_else(|| panic!("missing {name:?}"))
}

fn is_cannot_fill(form: &FormDocument, name: &str, want: CannotFillReason) -> bool {
    matches!(f(form, name).kind, FormFieldKind::CannotFill { reason, .. } if reason == want)
}

#[test]
fn empty_document_has_no_form() {
    let (doc, _, _) = base_doc(1);
    let form = read_form_document(&doc).unwrap();
    assert!(!form.has_acro_form && form.xfa == XfaKind::None && form.fields.is_empty());
    assert_eq!(form.pages.len(), 1);
    assert!(form.diagnostics.is_empty());
}

#[test]
fn hierarchical_text_inheritance_comb_password_maxlen0_fileselect_and_rtl() {
    let (mut doc, cat, p) = base_doc(1);
    let name = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("fullName"), "TU" => s("Applicant"), "V" => utf16be("שלום עולם"), "MaxLen" => 0 },
    );
    let comb = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("pin"), "Ff" => (FF_COMB | FF_REQUIRED) as i64, "MaxLen" => 6, "V" => s("123456"), "Q" => 1 },
    );
    let pw = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("secret"), "Ff" => (FF_PASSWORD | FF_COMB) as i64, "MaxLen" => 8 },
    );
    let file = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("upload"), "Ff" => FF_FILE_SELECT as i64 },
    );
    let par = doc.add_object(dictionary! {
        "FT" => "Tx", "T" => s("applicant"), "DA" => s("/Helv 11 Tf 0 0 1 rg"),
        "Kids" => vec![name.into(), comb.into(), pw.into(), file.into()],
    });
    link(&mut doc, par, &[name, comb, pw, file]);
    set_form(
        &mut doc,
        cat,
        dictionary! { "Fields" => vec![par.into()], "NeedAppearances" => true },
    );

    let form = read_form_document(&doc).unwrap();
    assert!(form.need_appearances);
    let full = f(&form, "applicant.fullName");
    assert_eq!(full.tooltip.as_deref(), Some("Applicant"));
    assert_eq!(
        full.default_appearance
            .as_ref()
            .unwrap()
            .font_name
            .as_deref(),
        Some("Helv")
    );
    assert!(
        matches!(&full.kind, FormFieldKind::Text(t) if t.value == "שלום עולם" && t.max_len.is_none())
    );
    assert!(
        matches!(&f(&form, "applicant.pin").kind, FormFieldKind::Text(t) if t.comb && t.max_len == Some(6))
    );
    assert!(
        matches!(&f(&form, "applicant.secret").kind, FormFieldKind::Text(t) if t.password && !t.comb)
    );
    assert!(is_cannot_fill(
        &form,
        "applicant.upload",
        CannotFillReason::FileSelect
    ));
}

#[test]
fn checkbox_empty_v_bogus_v_and_distinct_export_widgets() {
    let (mut doc, cat, p) = base_doc(1);
    let ap_y = ap(&mut doc, &[b"Yes", b"Off"]);
    let empty_v = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Btn", "T" => s("cbEmpty"), "V" => s(""), "AS" => "Yes", "AP" => ap_y.clone() },
    );
    let bogus_v = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Btn", "T" => s("cbBogus"), "V" => "Bogus", "AS" => "Off", "AP" => ap_y },
    );
    let (ap_a, ap_b) = (
        ap(&mut doc, &[b"YesA", b"Off"]),
        ap(&mut doc, &[b"YesB", b"Off"]),
    );
    let wa = w(&mut doc, p[0], dictionary! { "AS" => "Off", "AP" => ap_a });
    let wb = w(&mut doc, p[0], dictionary! { "AS" => "YesB", "AP" => ap_b });
    let multi = doc.add_object(dictionary! { "FT" => "Btn", "T" => s("cbDistinct"), "V" => "YesB", "Kids" => vec![wa.into(), wb.into()] });
    link(&mut doc, multi, &[wa, wb]);
    set_fields(&mut doc, cat, &[empty_v, bogus_v, multi]);

    let form = read_form_document(&doc).unwrap();
    assert!(
        matches!(&f(&form, "cbEmpty").kind, FormFieldKind::CheckBox(cb) if !cb.checked && cb.value == "Off")
    );
    assert!(
        matches!(&f(&form, "cbBogus").kind, FormFieldKind::CheckBox(cb) if !cb.checked && cb.value == "Off")
    );
    let d = f(&form, "cbDistinct");
    assert!(matches!(&d.kind, FormFieldKind::CheckBox(cb) if cb.checked && cb.value == "YesB"));
    assert_eq!(
        d.widgets.iter().map(|x| x.is_selected).collect::<Vec<_>>(),
        [false, true]
    );
}

#[test]
fn radio_numeric_opt_short_opt_unison_broken_middle_kid_and_ambiguous_fail_closed() {
    let (mut doc, cat, p) = base_doc(1);
    let (ap1, ap2, ap3) = (
        ap(&mut doc, &[b"1", b"Off"]),
        ap(&mut doc, &[b"2", b"Off"]),
        ap(&mut doc, &[b"3", b"Off"]),
    );
    let (r1, r2, r3) = (
        w(&mut doc, p[0], dictionary! { "AS" => "1", "AP" => ap1 }),
        w(&mut doc, p[0], dictionary! { "AS" => "Off", "AP" => ap2 }),
        w(&mut doc, p[0], dictionary! { "AS" => "Off", "AP" => ap3 }),
    );
    let rating = doc.add_object(dictionary! {
        "FT" => "Btn", "Ff" => (FF_RADIO | FF_NO_TOGGLE_TO_OFF) as i64, "T" => s("rating"), "V" => "1",
        "Opt" => vec![s("1"), s("2"), s("3")], "Kids" => vec![r1.into(), r2.into(), r3.into()],
    });
    link(&mut doc, rating, &[r1, r2, r3]);

    let ap_y = ap(&mut doc, &[b"Yes", b"Off"]);
    let (u0, u1, u2) = (
        w(
            &mut doc,
            p[0],
            dictionary! { "AS" => "Off", "AP" => ap_y.clone() },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "AS" => "Yes", "AP" => ap_y.clone() },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "AS" => "Off", "AP" => ap_y.clone() },
        ),
    );
    let unison = doc.add_object(dictionary! {
        "FT" => "Btn", "Ff" => (FF_RADIO | FF_RADIOS_IN_UNISON) as i64, "T" => s("unison"), "V" => "1",
        "Opt" => vec![s("OnlyFirst")], "Kids" => vec![u0.into(), u1.into(), u2.into()],
    });
    link(&mut doc, unison, &[u0, u1, u2]);

    let (b0, b2) = (
        w(
            &mut doc,
            p[0],
            dictionary! { "AS" => "Off", "AP" => ap_y.clone() },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "AS" => "Yes", "AP" => ap_y.clone() },
        ),
    );
    let broken = doc.add_object(dictionary! {
        "FT" => "Btn", "Ff" => FF_RADIO as i64, "T" => s("brokenMid"), "V" => "2",
        "Opt" => vec![s("First"), s("Second"), s("Third")],
        "Kids" => vec![b0.into(), Object::Reference((9999, 0)), b2.into()],
    });
    link(&mut doc, broken, &[b0, b2]);

    let (a0, a1) = (
        w(&mut doc, p[0], dictionary! { "AP" => ap_y.clone() }),
        w(&mut doc, p[0], dictionary! { "AP" => ap_y }),
    );
    let ambig = doc.add_object(dictionary! { "FT" => "Btn", "Ff" => FF_RADIO as i64, "T" => s("ambig"), "V" => "Yes", "Kids" => vec![a0.into(), a1.into()] });
    link(&mut doc, ambig, &[a0, a1]);
    set_fields(&mut doc, cat, &[rating, unison, broken, ambig]);

    let form = read_form_document(&doc).unwrap();
    assert!(
        matches!(&f(&form, "rating").kind, FormFieldKind::RadioGroup(r) if r.selected_widget_index == Some(0) && r.selected_value.as_deref() == Some("1"))
    );
    assert_eq!(
        f(&form, "unison")
            .widgets
            .iter()
            .map(|x| x.is_selected)
            .collect::<Vec<_>>(),
        [false, true, false]
    );
    let bm = f(&form, "brokenMid");
    assert_eq!(bm.widgets[1].kid_index, Some(2));
    assert!(
        matches!(&bm.kind, FormFieldKind::RadioGroup(r) if r.selected_widget_index == Some(1) && r.selected_value.as_deref() == Some("Third"))
    );
    assert!(is_cannot_fill(
        &form,
        "ambig",
        CannotFillReason::AmbiguousState
    ));
    assert!(form.diagnostics.iter().any(|d| matches!(d, FormDiagnostic::AmbiguousWidgetState { field_name } if field_name == "ambig")));
}

#[test]
fn choice_stale_i_empty_v_combo_multiselect_malformed_opt_and_non_inheritable_i() {
    let (mut doc, cat, p) = base_doc(1);
    let country = w(
        &mut doc,
        p[0],
        dictionary! {
            "FT" => "Ch", "T" => s("country"), "Ff" => (FF_COMBO | FF_MULTI_SELECT) as i64,
            "Opt" => vec![Object::Array(vec![s("US"), s("United States")]), Object::Array(vec![s("DE"), s("Germany")])],
            "V" => s("DE"), "I" => vec![0.into()],
        },
    );
    let tags = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Ch", "T" => s("tags"), "Ff" => FF_MULTI_SELECT as i64, "Opt" => vec![s("A"), s("B")], "V" => Object::Array(vec![]), "I" => vec![1.into()] },
    );
    let dups = w(
        &mut doc,
        p[0],
        dictionary! {
            "FT" => "Ch", "T" => s("dups"), "Ff" => FF_MULTI_SELECT as i64, "TI" => 1,
            "Opt" => vec![Object::Array(vec![s("X"), s("1st")]), Object::Array(vec![s("X"), s("2nd")]), Object::Array(vec![s("Y"), s("Y")])],
            "V" => vec![s("X"), s("Y")], "I" => vec![1.into(), 2.into()],
        },
    );
    let bad = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Ch", "T" => s("badOpt"), "Opt" => vec![Object::Integer(42)] },
    );
    let child = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("child"), "Opt" => vec![s("P"), s("Q")] },
    );
    let grp = doc.add_object(dictionary! { "FT" => "Ch", "T" => s("grp"), "I" => vec![1.into()], "Kids" => vec![child.into()] });
    link(&mut doc, grp, &[child]);
    set_fields(&mut doc, cat, &[country, tags, dups, bad, grp]);

    let form = read_form_document(&doc).unwrap();
    assert!(
        matches!(&f(&form, "country").kind, FormFieldKind::Choice(c) if c.combo && !c.multi_select && c.selected_indices == [1] && c.selected_values == ["DE"])
    );
    assert!(
        matches!(&f(&form, "tags").kind, FormFieldKind::Choice(c) if c.selected_indices.is_empty() && c.selected_values.is_empty())
    );
    assert!(
        matches!(&f(&form, "dups").kind, FormFieldKind::Choice(c) if c.selected_indices == [1, 2] && c.top_index == Some(1))
    );
    assert!(is_cannot_fill(
        &form,
        "badOpt",
        CannotFillReason::UnreadableValue
    ));
    assert!(
        matches!(&f(&form, "grp.child").kind, FormFieldKind::Choice(c) if c.selected_indices.is_empty())
    );
}

#[test]
fn scripts_page_aa_next_chains_overflow_and_child_action_override() {
    let (mut doc, cat, p) = base_doc(2);
    let page_js = doc.add_object(dictionary! { "S" => "JavaScript", "JS" => s("app.alert(1);") });
    doc.get_dictionary_mut(p[0])
        .unwrap()
        .set("AA", dictionary! { "O" => page_js });
    let only_page_aa = read_form_document(&doc).unwrap();
    assert!(only_page_aa.has_any_scripts);

    let submit =
        doc.add_object(dictionary! { "S" => "SubmitForm", "F" => s("https://example.invalid") });
    let btn_next = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Btn", "Ff" => FF_PUSHBUTTON as i64, "T" => s("chainBtn"), "MK" => dictionary! { "CA" => s("Send") }, "A" => dictionary! { "S" => "GoTo", "Next" => submit } },
    );
    let mut next_id = doc.add_object(dictionary! { "S" => "GoTo" });
    for _ in 0..35 {
        next_id = doc.add_object(dictionary! { "S" => "GoTo", "Next" => next_id });
    }
    let long_btn = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Btn", "Ff" => FF_PUSHBUTTON as i64, "T" => s("longChain"), "A" => next_id },
    );
    let child_btn = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("sub"), "A" => submit },
    );
    let par_btn = doc.add_object(dictionary! { "FT" => "Btn", "Ff" => FF_PUSHBUTTON as i64, "T" => s("grp"), "A" => dictionary! { "S" => "GoTo" }, "Kids" => vec![child_btn.into()] });
    link(&mut doc, par_btn, &[child_btn]);
    set_form(
        &mut doc,
        cat,
        dictionary! { "Fields" => vec![btn_next.into(), long_btn.into(), par_btn.into()], "CO" => vec![btn_next.into()] },
    );

    let form = read_form_document(&doc).unwrap();
    assert!(form.has_calculations && form.has_any_scripts);
    let cb = f(&form, "chainBtn");
    assert!(cb.calculated);
    assert!(
        matches!(&cb.kind, FormFieldKind::PushButton { caption, .. } if caption.as_deref() == Some("Send"))
    );
    assert!(matches!(
        &f(&form, "grp.sub").kind,
        FormFieldKind::PushButton {
            action_kind: Some(WidgetActionKind::SubmitForm),
            ..
        }
    ));

    // Keep the other actions out of the orphan scan as well as /Fields.
    doc.get_dictionary_mut(p[0]).unwrap().remove(b"AA");
    for id in [btn_next, long_btn] {
        doc.get_dictionary_mut(p[0])
            .unwrap()
            .set("Annots", vec![Object::Reference(id)]);
        set_fields(&mut doc, cat, &[id]);
        assert!(read_form_document(&doc).unwrap().has_any_scripts);
    }
}

#[test]
fn r1_perms_ur3_non_sig_docmdp_unknown_p_and_docmdp_fieldmdp() {
    let (mut doc, cat, _) = base_doc(1);
    let ur3 = doc.add_object(
        dictionary! { "Type" => "Sig", "ByteRange" => vec![0.into()], "Contents" => s("x") },
    );
    doc.get_dictionary_mut(cat)
        .unwrap()
        .set("Perms", dictionary! { "UR3" => ur3 });
    assert!(read_form_document(&doc).unwrap().is_signed);

    let (mut doc, cat, p) = base_doc(1);
    let (fa, fb) = (tx(&mut doc, p[0], "locked"), tx(&mut doc, p[0], "open"));
    set_fields(&mut doc, cat, &[fa, fb]);
    let fake = doc.add_object(dictionary! { "Reference" => vec![Object::Dictionary(dictionary! { "TransformMethod" => "DocMDP", "TransformParams" => dictionary! { "P" => 1 } })] });
    doc.get_dictionary_mut(cat)
        .unwrap()
        .set("Perms", dictionary! { "DocMDP" => fake });
    let form = read_form_document(&doc).unwrap();
    assert!(
        !form.is_signed
            && form.doc_mdp_permission.is_none()
            && !f(&form, "locked").locked_by_signature
    );

    let mdp = doc.add_object(dictionary! {
        "Type" => "Sig",
        "Reference" => vec![
            Object::Dictionary(dictionary! { "TransformMethod" => "DocMDP", "TransformParams" => dictionary! { "P" => 2 } }),
            Object::Dictionary(dictionary! { "TransformMethod" => "FieldMDP", "TransformParams" => dictionary! { "Action" => "Include", "Fields" => vec![s("locked")] } }),
        ],
    });
    doc.get_dictionary_mut(cat)
        .unwrap()
        .set("Perms", dictionary! { "DocMDP" => mdp });
    let form = read_form_document(&doc).unwrap();
    assert!(form.is_signed && form.doc_mdp_permission == Some(DocMdpPermission::FormFillAndSign));
    assert!(f(&form, "locked").locked_by_signature && !f(&form, "open").locked_by_signature);

    doc.get_dictionary_mut(mdp).unwrap().set("Reference", vec![Object::Dictionary(dictionary! { "TransformMethod" => "DocMDP", "TransformParams" => dictionary! { "P" => 99 } })]);
    let form = read_form_document(&doc).unwrap();
    assert_eq!(form.doc_mdp_permission, Some(DocMdpPermission::Unknown(99)));
    assert!(f(&form, "open").locked_by_signature);
}

#[test]
fn r1_deep_branch_keeps_siblings_and_sigflags_truncation_locks_all() {
    let (mut doc, cat, _) = base_doc(1);
    let mut chain = doc.add_object(
        dictionary! { "FT" => "Sig", "T" => s("deepSig"), "V" => dictionary! { "Type" => "Sig" } },
    );
    for i in 0..70 {
        let par = doc
            .add_object(dictionary! { "T" => s(&format!("d{i}")), "Kids" => vec![chain.into()] });
        link(&mut doc, par, &[chain]);
        chain = par;
    }
    let after = doc.add_object(dictionary! { "FT" => "Tx", "T" => s("afterDeep") });
    set_form(
        &mut doc,
        cat,
        dictionary! { "Fields" => vec![chain.into(), after.into()], "SigFlags" => 3 },
    );
    let form = read_form_document(&doc).unwrap();
    assert!(form.is_signed && f(&form, "afterDeep").locked_by_signature);
    let sig = doc.add_object(dictionary! { "FT" => "Sig", "V" => dictionary! { "Type" => "Sig" } });
    set_fields(&mut doc, cat, &[chain, after, sig]);
    let form = read_form_document(&doc).unwrap();
    assert!(form.is_signed && f(&form, "afterDeep").locked_by_signature);
}

#[test]
fn r1_multiple_fieldmdp_field_lock_p1_and_literal_dot_exclude() {
    let (mut doc, cat, p) = base_doc(1);
    let (fa, fb, fc) = (
        tx(&mut doc, p[0], "a"),
        tx(&mut doc, p[0], "b"),
        tx(&mut doc, p[0], "c"),
    );
    let lit = tx(&mut doc, p[0], "x.secret");
    let xok = tx(&mut doc, p[0], "ok");
    let xpar = doc.add_object(dictionary! { "T" => s("x"), "Kids" => vec![xok.into()] });
    link(&mut doc, xpar, &[xok]);
    let sig = doc.add_object(dictionary! {
        "FT" => "Sig", "T" => s("sig1"),
        "V" => dictionary! {
            "Type" => "Sig",
            "Reference" => vec![
                Object::Dictionary(dictionary! { "TransformMethod" => "FieldMDP", "TransformParams" => dictionary! { "Action" => "Include", "Fields" => vec![s("a")] } }),
                Object::Dictionary(dictionary! { "TransformMethod" => "FieldMDP", "TransformParams" => dictionary! { "Action" => "Include", "Fields" => vec![s("b")] } }),
            ],
        },
        "Lock" => dictionary! { "Action" => "Include", "Fields" => vec![s("c"), s("")] },
    });
    set_fields(&mut doc, cat, &[fa, fb, fc, lit, xpar, sig]);

    let form = read_form_document(&doc).unwrap();
    assert!(
        f(&form, "a").locked_by_signature
            && f(&form, "b").locked_by_signature
            && f(&form, "c").locked_by_signature
    );
    assert!(!f(&form, "x.secret").locked_by_signature);

    doc.get_dictionary_mut(sig).unwrap().set(
        "Lock",
        dictionary! { "Action" => "Exclude", "Fields" => vec![s("x")] },
    );
    let form = read_form_document(&doc).unwrap();
    assert!(!f(&form, "x.ok").locked_by_signature && f(&form, "x.secret").locked_by_signature);

    doc.get_dictionary_mut(sig).unwrap().set(
        "Lock",
        dictionary! { "P" => 1, "Action" => "Include", "Fields" => vec![s("a")] },
    );
    assert!(f(&read_form_document(&doc).unwrap(), "x.ok").locked_by_signature);
}

#[test]
fn r2_encrypted_document_is_refused() {
    let (mut doc, cat, _) = base_doc(1);
    let enc = doc.add_object(dictionary! { "Filter" => "Standard", "V" => 2, "R" => 3 });
    doc.trailer.set("Encrypt", enc);
    set_fields(&mut doc, cat, &[]);
    let err = read_form_document(&doc).unwrap_err();
    let native = err
        .downcast_ref::<evb_native_support::NativeError>()
        .expect("NativeError");
    assert_eq!(native.code, evb_native_support::NativeErrorCode::Encrypted);
}

#[test]
fn r3_streams_fail_closed_indirect_filter_utf8_rv_lazy_source_and_ram_cap() {
    let (mut doc, cat, p) = base_doc(1);
    let flate = doc.add_object(Object::Name(b"FlateDecode".to_vec()));
    let parms = doc.add_object(dictionary! {});
    let s_big = doc.add_object(Stream::new(
        dictionary! { "Filter" => "FlateDecode" },
        zlib(&vec![b'A'; MAX_FORM_TEXT_BYTES + 16]),
    ));
    let s_bad = doc.add_object(Stream::new(
        dictionary! { "Filter" => "FlateDecode" },
        b"not-zlib".to_vec(),
    ));
    let mut cut = zlib(b"apparently readable");
    cut.truncate(cut.len() - 3);
    let s_cut = doc.add_object(Stream::new(dictionary! { "Filter" => "FlateDecode" }, cut));
    let s_lzw = doc.add_object(Stream::new(
        dictionary! { "Filter" => "LZWDecode" },
        b"\x80\x00".to_vec(),
    ));
    let s_good = doc.add_object(Stream::new(
        dictionary! { "Filter" => vec![flate.into()], "DecodeParms" => vec![parms.into()] },
        zlib("Stream café".as_bytes()),
    ));
    let s_rv = doc.add_object(Stream::new(
        dictionary! { "Filter" => "FlateDecode" },
        zlib("<body><p>café</p></body>".as_bytes()),
    ));

    let ids = [
        w(
            &mut doc,
            p[0],
            dictionary! { "FT" => "Tx", "T" => s("big"), "V" => s_big },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "FT" => "Tx", "T" => s("corrupt"), "V" => s_bad },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "FT" => "Tx", "T" => s("cut"), "V" => s_cut },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "FT" => "Tx", "T" => s("lzw"), "V" => s_lzw },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "FT" => "Tx", "T" => s("good"), "V" => s_good },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "FT" => "Tx", "Ff" => FF_RICH_TEXT as i64, "T" => s("rvOk"), "RV" => s_rv },
        ),
        w(
            &mut doc,
            p[0],
            dictionary! { "FT" => "Tx", "Ff" => FF_RICH_TEXT as i64, "T" => s("rvBad"), "RV" => s("<!DOCTYPE x><p>no</p>") },
        ),
    ];
    set_fields(&mut doc, cat, &ids);

    let form = read_form_document(&doc).unwrap();
    for bad in ["cut", "big", "corrupt", "lzw", "rvBad"] {
        assert!(
            is_cannot_fill(&form, bad, CannotFillReason::UnreadableValue),
            "expected unreadable stream for {bad}"
        );
    }
    assert!(matches!(&f(&form, "good").kind, FormFieldKind::Text(t) if t.value == "Stream café"));
    assert!(
        matches!(&f(&form, "rvOk").kind, FormFieldKind::Text(t) if t.value == "café" && t.has_rich_text_value)
    );

    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let src = SourcePdf::open_append_base(bytes.as_slice(), bytes.len() as u64).unwrap();
    let lazy_ok = read_form_document_from_source(&src).unwrap();
    assert!(
        matches!(&f(&lazy_ok, "good").kind, FormFieldKind::Text(t) if t.value == "Stream café")
    );
    assert!(matches!(&f(&lazy_ok, "rvOk").kind, FormFieldKind::Text(t) if t.value == "café"));
    assert!(is_cannot_fill(
        &read_form_document(&src.document).unwrap(),
        "good",
        CannotFillReason::UnreadableValue
    ));

    let (mut amp, amp_cat, amp_p) = base_doc(1);
    let shared = amp.add_object(Stream::new(
        dictionary! { "Filter" => "FlateDecode" },
        zlib(&vec![b'Z'; 250 * 1024]),
    ));
    let kids: Vec<Object> = (0..40)
        .map(|i| {
            w(
                &mut amp,
                amp_p[0],
                dictionary! { "T" => s(&format!("c{i}")) },
            )
            .into()
        })
        .collect();
    let par = amp
        .add_object(dictionary! { "FT" => "Tx", "T" => s("amp"), "V" => shared, "Kids" => kids });
    set_fields(&mut amp, amp_cat, &[par]);
    let af = read_form_document(&amp).unwrap();
    assert!(af
        .fields
        .iter()
        .any(|x| matches!(x.kind, FormFieldKind::Text(_))));
    assert!(af.fields.iter().any(|x| matches!(
        x.kind,
        FormFieldKind::CannotFill {
            reason: CannotFillReason::UnreadableValue,
            ..
        }
    )));
}

#[test]
fn r5_child_before_parent_unlisted_parent_empty_t_widget_da_q_and_orphan_merge() {
    let (mut doc, cat, p) = base_doc(1);
    let c1 = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("first"), "V" => s("ok") },
    );
    let p1 =
        doc.add_object(dictionary! { "FT" => "Tx", "T" => s("p1"), "Kids" => vec![c1.into()] });
    link(&mut doc, p1, &[c1]);

    let ws = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s(""), "DA" => s("/Cour 9 Tf"), "Q" => 2 },
    );
    let ul = doc.add_object(dictionary! { "FT" => "Tx", "T" => s("unlisted"), "V" => s("hi"), "Kids" => vec![ws.into()] });
    link(&mut doc, ul, &[ws]);

    let ap_y = ap(&mut doc, &[b"Yes", b"Off"]);
    let k1 = w(
        &mut doc,
        p[0],
        dictionary! { "AS" => "Off", "AP" => ap_y.clone() },
    );
    let k2 = w(&mut doc, p[0], dictionary! { "AS" => "Yes", "AP" => ap_y });
    let sh = doc
        .add_object(dictionary! { "FT" => "Btn", "T" => s("mergedCb"), "Kids" => vec![k1.into()] });
    link(&mut doc, sh, &[k1, k2]);
    set_fields(&mut doc, cat, &[c1, p1, ws, sh]);

    let form = read_form_document(&doc).unwrap();
    assert!(matches!(&f(&form, "p1.first").kind, FormFieldKind::Text(t) if t.value == "ok"));
    let u = f(&form, "unlisted");
    assert_eq!(u.alignment, TextAlignment::Right);
    assert_eq!(
        u.default_appearance.as_ref().unwrap().font_name.as_deref(),
        Some("Cour")
    );
    assert_eq!(u.widgets[0].alignment, Some(TextAlignment::Right));
    let merged: Vec<_> = form
        .fields
        .iter()
        .filter(|x| x.full_name == "mergedCb")
        .collect();
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].widgets.len(), 2);
}

#[test]
fn r7_non_stream_ap_n_ignored_and_non_utf8_names_roundtrip() {
    assert_eq!(
        decode_pdf_name_lossless(&encode_pdf_name_lossless(b"Oui\xE9")),
        b"Oui\xE9"
    );
    assert_ne!(
        encode_pdf_name_lossless(b"A#E9"),
        encode_pdf_name_lossless(b"A\xE9")
    );
    assert_eq!(
        decode_pdf_name_lossless(&encode_pdf_name_lossless(b"A#E9")),
        b"A#E9"
    );

    let (mut doc, cat, p) = base_doc(1);
    let (sy, s9, s8) = (
        doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec())),
        doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec())),
        doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec())),
    );
    let mut bad_ap = Dictionary::new();
    bad_ap.set("Broken", Object::Null);
    bad_ap.set("Yes", Object::Reference(sy));
    let cb = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Btn", "T" => s("cleanAp"), "AP" => dictionary! { "N" => Object::Dictionary(bad_ap) }, "V" => "Yes" },
    );

    let (mut ap9, mut ap8) = (Dictionary::new(), Dictionary::new());
    ap9.set(b"Oui\xE9".to_vec(), Object::Reference(s9));
    ap8.set(b"Oui\xE8".to_vec(), Object::Reference(s8));
    let w0 = w(
        &mut doc,
        p[0],
        dictionary! { "AP" => dictionary! { "N" => Object::Dictionary(ap9) } },
    );
    let w1 = w(
        &mut doc,
        p[0],
        dictionary! { "AP" => dictionary! { "N" => Object::Dictionary(ap8) } },
    );
    let rad = doc.add_object(dictionary! { "FT" => "Btn", "Ff" => FF_RADIO as i64, "T" => s("latin1"), "V" => Object::Name(b"Oui\xE8".to_vec()), "Kids" => vec![w0.into(), w1.into()] });
    link(&mut doc, rad, &[w0, w1]);
    set_fields(&mut doc, cat, &[cb, rad]);

    let form = read_form_document(&doc).unwrap();
    assert_eq!(
        f(&form, "cleanAp").widgets[0].on_state.as_deref(),
        Some("Yes")
    );
    let lr = f(&form, "latin1");
    assert_ne!(lr.widgets[0].on_state, lr.widgets[1].on_state);
    assert!(
        matches!(&lr.kind, FormFieldKind::RadioGroup(r) if r.selected_widget_index == Some(1) && decode_pdf_name_lossless(r.selected_value.as_deref().unwrap()) == b"Oui\xE8")
    );
}

#[test]
fn tab_order_row_column_rotated_and_hostile_struct_tree() {
    let (mut doc, cat, p) = base_doc(3);
    doc.get_dictionary_mut(p[0]).unwrap().set("Tabs", "R");
    let br = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Tx", "T" => s("br"), "Rect" => rect(200, 100, 300, 120) },
    );
    let tr = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Tx", "T" => s("tr"), "Rect" => rect(200, 700, 300, 720) },
    );
    let bl = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Tx", "T" => s("bl"), "Rect" => rect(50, 100, 150, 120) },
    );
    let tl = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Tx", "T" => s("tl"), "Rect" => rect(50, 700, 150, 720) },
    );

    doc.get_dictionary_mut(p[1]).unwrap().set("Tabs", "S");
    let (s1, s2) = (tx(&mut doc, p[1], "s1"), tx(&mut doc, p[1], "s2"));
    let mut deep = doc.add_object(dictionary! { "S" => "Div" });
    for _ in 0..135 {
        deep = doc.add_object(dictionary! { "S" => "Div", "K" => deep });
    }
    let cyc = doc.new_object_id();
    doc.objects
        .insert(cyc, Object::Array(vec![cyc.into(), cyc.into()]));
    let mcids = doc.add_object(Object::Array((0..70_000).map(Object::Integer).collect()));
    let (o2, o1) = (
        doc.add_object(dictionary! { "Type" => "OBJR", "Obj" => s2 }),
        doc.add_object(dictionary! { "Type" => "OBJR", "Obj" => s1 }),
    );
    let st = doc.add_object(dictionary! { "Type" => "StructTreeRoot", "K" => vec![deep.into(), cyc.into(), mcids.into(), o2.into(), o1.into()] });
    doc.get_dictionary_mut(cat)
        .unwrap()
        .set("StructTreeRoot", st);

    doc.get_dictionary_mut(p[2]).unwrap().set("Rotate", 90);
    doc.get_dictionary_mut(p[2]).unwrap().set("Tabs", "C");
    let ra = w(
        &mut doc,
        p[2],
        dictionary! { "FT" => "Tx", "T" => s("rotA"), "Rect" => rect(100, 500, 140, 520) },
    );
    let rb = w(
        &mut doc,
        p[2],
        dictionary! { "FT" => "Tx", "T" => s("rotB"), "Rect" => rect(100, 100, 140, 120) },
    );
    set_fields(&mut doc, cat, &[br, tr, bl, tl, s1, s2, ra, rb]);

    let form = read_form_document(&doc).unwrap();
    let names = |pi: usize| {
        form.pages[pi]
            .tab_widgets
            .iter()
            .map(|r| form.fields[r.field_index].full_name.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(0), ["tl", "tr", "bl", "br"]);
    assert_eq!(names(1), ["s2", "s1"]);
    assert_eq!(names(2), ["rotB", "rotA"]);
}

#[test]
fn xfa_corrupt_page_inline_unplaced_dedup_null_clear_dangling_v_and_negative_ff() {
    let (mut doc, cat, p) = base_doc(1);
    let stub = doc.add_object(dictionary! { "T" => s("form1") });
    let zsig = w(
        &mut doc,
        p[0],
        dictionary! { "FT" => "Sig", "T" => s("z"), "Rect" => rect(0, 0, 10, 0) },
    );
    let fid = set_form(
        &mut doc,
        cat,
        dictionary! { "Fields" => vec![stub.into(), zsig.into()], "XFA" => Object::Array(vec![]) },
    );
    assert_eq!(read_form_document(&doc).unwrap().xfa, XfaKind::None);
    let xfa_s = doc.add_object(Stream::new(dictionary! {}, b"<xdp/>".to_vec()));
    doc.get_dictionary_mut(fid).unwrap().set("XFA", xfa_s);
    assert_eq!(read_form_document(&doc).unwrap().xfa, XfaKind::Pure);

    let (mut doc, cat, p) = base_doc(2);
    doc.objects.insert(p[1], Object::Integer(999));
    let cleared = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("cleared"), "V" => Object::Null, "Ff" => -1 },
    );
    let dangling = w(
        &mut doc,
        p[0],
        dictionary! { "T" => s("dangling"), "V" => Object::Reference((7777, 0)) },
    );
    let par = doc.add_object(dictionary! { "FT" => "Tx", "T" => s("p"), "V" => s("inherited"), "Kids" => vec![cleared.into(), dangling.into()] });
    link(&mut doc, par, &[cleared, dangling]);
    let phantom = doc.add_object(dictionary! { "FT" => "Tx", "T" => s("phantom"), "Kids" => vec![Object::Reference((8888, 0))] });
    let unplaced = doc.add_object(dictionary! { "FT" => "Tx", "T" => s("unplaced"), "Kids" => vec![Object::Dictionary(dictionary! { "Subtype" => "Widget", "Rect" => rect(0, 0, 20, 20) })] });
    push_annot(&mut doc, p[0], cleared.into());
    push_annot(
        &mut doc,
        p[0],
        Object::Dictionary(
            dictionary! { "FT" => "Tx", "Subtype" => "Widget", "T" => s("inline"), "Rect" => rect(60, 0, 100, 20) },
        ),
    );
    set_fields(&mut doc, cat, &[par, phantom, unplaced]);

    let form = read_form_document(&doc).unwrap();
    assert_eq!(form.pages.len(), 1);
    assert!(form.fields.iter().all(|x| x.full_name != "phantom"));
    let cl = f(&form, "p.cleared");
    assert_eq!(cl.widgets.len(), 1);
    assert!(!cl.read_only && !cl.required);
    assert!(matches!(&cl.kind, FormFieldKind::Text(t) if t.value.is_empty()));
    assert!(is_cannot_fill(
        &form,
        "p.dangling",
        CannotFillReason::UnreadableValue
    ));
    assert_eq!(
        f(&form, "unplaced").widgets[0].location,
        WidgetLocation::Unplaced
    );
    assert!(matches!(
        f(&form, "inline").widgets[0].location,
        WidgetLocation::Inline {
            page_index: 0,
            annot_index: 3
        }
    ));
}

#[test]
fn shared_options_cannot_expand_without_limit() {
    let (mut doc, cat, _) = base_doc(1);
    let label = doc.add_object(s(&"a".repeat(8192)));
    let opts = doc.add_object(Object::Array(vec![label.into(); 256]));
    let ids: Vec<_> = (0..6)
        .map(|i| {
            doc.add_object(dictionary! {
                "FT" => "Ch", "T" => s(&format!("choice{i}")), "Opt" => opts,
            })
        })
        .collect();
    set_fields(&mut doc, cat, &ids);
    let form = read_form_document(&doc).unwrap();
    assert!(matches!(f(&form, "choice0").kind, FormFieldKind::Choice(_)));
    assert!(is_cannot_fill(
        &form,
        "choice5",
        CannotFillReason::TruncatedOptions
    ));
}

#[test]
fn lock_budget_exhaustion_cannot_leave_a_field_editable() {
    let (mut doc, cat, p) = base_doc(1);
    let open = tx(&mut doc, p[0], "open");
    let name = doc.add_object(s(&"a".repeat(8192)));
    let sig = doc.add_object(dictionary! {
        "FT" => "Sig", "V" => dictionary! { "Type" => "Sig" },
        "Lock" => dictionary! { "Action" => "Include", "Fields" => vec![Object::Reference(name); 1025] },
    });
    set_fields(&mut doc, cat, &[open, sig]);
    assert!(f(&read_form_document(&doc).unwrap(), "open").locked_by_signature);
}

#[test]
fn unresolved_radio_value_cannot_be_read_as_no_selection() {
    let (mut doc, cat, p) = base_doc(1);
    let ap = ap(&mut doc, &[b"Off", b"Yes"]);
    let id = w(
        &mut doc,
        p[0],
        dictionary! {
            "FT" => "Btn", "Ff" => FF_RADIO as i64, "AP" => ap, "T" => s("radio"), "V" => "Missing",
        },
    );
    set_fields(&mut doc, cat, &[id]);
    assert!(is_cannot_fill(
        &read_form_document(&doc).unwrap(),
        "radio",
        CannotFillReason::AmbiguousState
    ));
}

#[test]
fn stale_display_match_cannot_override_an_export_or_custom_combo_text() {
    let (mut doc, cat, p) = base_doc(1);
    let options = vec![
        Object::Array(vec![s("A"), s("B")]),
        Object::Array(vec![s("B"), s("C")]),
    ];
    let stale = w(
        &mut doc,
        p[0],
        dictionary! {
            "FT" => "Ch", "T" => s("stale"), "Opt" => options.clone(), "V" => s("B"), "I" => vec![0.into()],
        },
    );
    let custom = w(
        &mut doc,
        p[0],
        dictionary! {
            "FT" => "Ch", "Ff" => (FF_COMBO | model::FF_EDIT) as i64, "T" => s("custom"), "Opt" => options, "V" => s("C"), "I" => vec![1.into()],
        },
    );
    set_fields(&mut doc, cat, &[stale, custom]);
    let form = read_form_document(&doc).unwrap();
    assert!(
        matches!(&f(&form, "stale").kind, FormFieldKind::Choice(c) if c.selected_indices == [1] && c.selected_values == ["B"])
    );
    assert!(
        matches!(&f(&form, "custom").kind, FormFieldKind::Choice(c) if c.selected_indices.is_empty() && c.selected_values == ["C"])
    );
}
