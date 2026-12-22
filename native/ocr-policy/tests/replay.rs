//! Public policy calls recorded from the TypeScript unit suites before cutover.
use evb_ocr_policy::{layer::*, raster::*, recognition::*, selection::*, *};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{from_value, Value};

fn read<T: DeserializeOwned>(v: &Value) -> T {
    from_value(v.clone()).unwrap()
}

// Serialize ML f32 outputs through their wire representation, so 0.82
// compares exactly with the recorded JSON instead of a widened f32.
fn value(x: impl Serialize) -> Value {
    serde_json::from_str(&serde_json::to_string(&x).unwrap()).unwrap()
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| same(a, b))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

fn replay(data: &str) {
    let mut failures = vec![];
    for (i, (name, args, expected)) in serde_json::from_str::<Vec<(String, Value, Value)>>(data)
        .unwrap()
        .into_iter()
        .enumerate()
    {
        let a = &args[0];
        let b = &args[1];
        let c = &args[2];
        let d = &args[3];
        let actual = match name.as_str() {
            "classifyOcrPageText" => value(classify(
                read_str(&a["extractedText"]),
                &optional(&a["visibility"]),
                &optional::<Vec<_>>(&a["languages"]),
            )),
            "shouldOcrClassifiedPage" => value(read::<Classification>(a).should_ocr(
                read(b),
                &optional(c),
                d.as_str().unwrap_or(""),
                &[],
            )),
            "selectOcrPagesByExistingText" => value(select(read(a))),
            "planMultilingualScriptPasses" => value(plan(&read::<Vec<_>>(a)).unwrap()),
            "canReadEarlyPrint" => value(can_read_early_print(&read::<Vec<_>>(a))),
            "resolveTesseractLanguageConfig" => value(language_config(
                &read::<Vec<_>>(a),
                optional(&b["preserveDictionaries"]),
            )),
            "createTesseractPassPlan" => value(
                recipe(
                    &read::<Vec<_>>(&a["languages"]),
                    read(&a["dpi"]),
                    &optional(&a["options"]),
                    optional(&a["characters"]),
                )
                .unwrap(),
            ),
            "resolveOcrExtractionDpi" => value(extraction_dpi(read(a))),
            "resolveOcrPageDpi" => value(page_dpi(read(a), read(b))),
            "resolveSmallTextUpsampleDpi" => {
                value(upsample_dpi(read(a), &read(b), &read::<Vec<_>>(c)))
            }
            "quarterTurnInverseAffine" => value(inverse_turn(read(a), read(b), read(c))),
            "composeOcrAffines" => value(compose(read(a), read(b))),
            "scoreHocrReadability" => value(readability(&read::<Vec<_>>(a))),
            "needsSyriacReread" => value(syriac::needs_reread(&read(a))),
            "resolveSyriacRereadCropBox" => value(syriac::crop(&read(a))),
            "applySyriacReread" => {
                let mut page = read(a);
                syriac::apply(&mut page, &read(b), read(c));
                value(page)
            }
            "buildOcrPageLayer" => value(build(
                &read::<Vec<_>>(a),
                &read(b),
                &optional(c),
                &optional::<Vec<_>>(d),
            )),
            "normalizeGreekMicroSign" => {
                value(normalize_micro(read_str(&a["text"]), a["lang"].as_str()))
            }
            "filterOcrLayerPaintedWords" => {
                let mut layer: Layer = read(a);
                layer.filter_painted(&read::<Vec<_>>(b));
                value(layer)
            }
            "applyTableGridsToStructuredLayer" => {
                let mut l = read(a);
                tables::apply(&mut l, &read::<Vec<_>>(b));
                value(l)
            }
            "tableRegionWords" => value(tables::region_words(&read(a), read(b))),
            "applyPageLayoutToStructuredLayer" => {
                let mut l: Layer = read(a);
                if let Some(grid) =
                    layout::Layout::new(&read(b), l.raster_width_px, l.raster_height_px)
                {
                    grid.apply(&mut l)
                }
                value(l)
            }
            "findBridgedColumnGutter" => value(
                layout::Layout::new(&read(b), read(c), read(d))
                    .unwrap()
                    .bridged(&read::<Vec<_>>(a)),
            ),
            "filterFigureNoiseHocrPages" | "filterFigureNoiseHocrPagesWithEdits" => {
                let mut p: Vec<Page> = read(a);
                let i = usize::from(args.as_array().unwrap().len() == 5);
                let mut edits = if i == 1 { read(b) } else { Edits::new() };
                if let Some(grid) =
                    layout::Layout::new(&read(&args[i + 1]), read(&args[i + 2]), read(&args[i + 3]))
                {
                    grid.filter_figures(&mut p, &mut edits)
                }
                if i == 1 {
                    serde_json::json!({"pages":p,"edits":edits})
                } else {
                    value(p)
                }
            }
            "offsetHocrPages" => {
                let mut p: Vec<Page> = read(a);
                layout::offset(&mut p, read(b), read(c));
                value(p)
            }
            "replaceBridgedGutterLines" => {
                let mut p = read(a);
                layout::replace_columns(
                    &mut p,
                    read(b),
                    read(c),
                    &read(d),
                    read(&args[4]),
                    read(&args[5]),
                );
                value(p)
            }
            "hasLongSSignature" => value(early::signature(
                read::<Vec<String>>(a).iter().map(String::as_str),
            )),
            "confirmsEarlyPrintLongS" => {
                value(early::confirms(&read::<Vec<_>>(a), &read::<Vec<_>>(b)))
            }
            "hasAlignedLongSUnderBaseF" => {
                value(early::aligned(&read::<Vec<_>>(a), &read::<Vec<_>>(b)))
            }
            "planEarlyPrintWordEdits" => value(early::edits(&read(a), &read(b), read(&c["latin"]))),
            "fuseMultilingualHocrPages" => value(fusion::fuse(&read::<Vec<_>>(a))),
            _ => panic!("{name}"),
        };
        if name == "buildOcrPageLayer" || name == "filterOcrLayerPaintedWords" {
            let layer: Layer = read(&actual);
            assert_eq!(
                layer.into_replacement().is_some(),
                !expected["blocks"].as_array().unwrap().is_empty(),
                "{name} #{i}"
            );
        }
        if !same(&actual, &expected) {
            if failures.len() < 2 {
                eprintln!("{name} #{i}\nexpected {expected}\nactual {actual}")
            }
            failures.push(i);
        }
    }
    assert!(failures.is_empty(), "failed rows {failures:?}");
}

fn optional<T: DeserializeOwned + Default>(v: &Value) -> T {
    read::<Option<T>>(v).unwrap_or_default()
}

fn read_str(v: &Value) -> &str {
    v.as_str().unwrap()
}

macro_rules! families {
    ($($name:ident),*) => {
        $(
            #[test]
            fn $name() {
                replay(include_str!(concat!("../../protocol-fixtures/ocr-policy/", stringify!($name), ".json")))
            }
        )*
    }
}

families!(
    selection,
    recognition,
    raster,
    syriac,
    layer,
    layout,
    tables,
    early,
    fusion
);
