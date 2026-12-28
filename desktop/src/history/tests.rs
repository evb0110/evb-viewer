//! Replays `goldens/scenarios.json` and compares every step with `goldens/traces.json`, which the
//! TypeScript ledger, annotation store and annotation history wrote for the same steps (`.devkit` keeps
//! the driver, `m13Goldens.test.ts`).

use super::annotations::{Binding, Entity, Identity, Kind, RecoveryFile};
use super::document::{DocumentHistory, PendingSave, Settled};
use super::ledger::{Direction, Ledger, Outcome, Registration, Source, Ticket};
use super::plan::{self, Scope};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

fn goldens() -> (Value, Value) {
    let scenarios = serde_json::from_str(include_str!("goldens/scenarios.json")).unwrap();
    let traces = serde_json::from_str(include_str!("goldens/traces.json")).unwrap();
    (scenarios, traces)
}

fn source(name: &str) -> Source {
    match name {
        "file" => Source::File,
        "metadata" => Source::Metadata,
        "annotation" => Source::Annotation,
        "scan-cleanup" => Source::ScanCleanup,
        other => panic!("source {other}"),
    }
}

fn compare(kind: &str, name: &str, steps: &[Value], actual: Vec<Value>, traces: &Value) {
    let expected = traces[kind][name]
        .as_array()
        .unwrap_or_else(|| panic!("no golden for {name}"));
    assert_eq!(actual.len(), expected.len(), "{name}");
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(
            actual, expected,
            "{kind} scenario {name:?}, step {index} {}",
            steps[index]
        );
    }
}

#[derive(Clone)]
struct Named {
    name: String,
    undo: RefCell<VecDeque<Value>>,
    redo: RefCell<VecDeque<Value>>,
}

fn ledger_state<C: Clone>(ledger: &Ledger<C>) -> Map<String, Value> {
    let mut state = Map::new();
    state.insert("canUndo".into(), ledger.can_undo().into());
    state.insert("canRedo".into(), ledger.can_redo().into());
    state.insert(
        "nextUndo".into(),
        ledger.next_undo_source().map(Source::name).into(),
    );
    state.insert(
        "nextRedo".into(),
        ledger.next_redo_source().map(Source::name).into(),
    );
    state
}

fn run_ledger(steps: &[Value]) -> Vec<Value> {
    let mut ledger: Ledger<Named> = Ledger::default();
    let mut events: Vec<String> = Vec::new();
    let mut pending: Option<Ticket> = None;
    let discard = |events: &mut Vec<String>, discarded: Vec<Named>| {
        events.extend(discarded.into_iter().map(|c| format!("discard:{}", c.name)));
    };
    let register = |ledger: &mut Ledger<Named>,
                    events: &mut Vec<String>,
                    name: String,
                    source_name: &str,
                    step: &Value| {
        let queue = |key: &str| {
            RefCell::new(
                step[key]
                    .as_array()
                    .map(|list| list.iter().cloned().collect())
                    .unwrap_or_default(),
            )
        };
        let mut registration = Registration::new(
            source(source_name),
            Named {
                name,
                undo: queue("undo"),
                redo: queue("redo"),
            },
        );
        registration.bytes = step["bytes"].as_u64();
        registration.entities = step["entities"].as_array().map(|ids| {
            ids.iter()
                .map(|id| id.as_str().unwrap().to_owned())
                .collect()
        });
        discard(events, ledger.register(registration));
    };
    // Runs one Undo or Redo: `Some(result)` when it settled at once, `None` when it is pending.
    let step_once = |ledger: &mut Ledger<Named>,
                     events: &mut Vec<String>,
                     pending: &mut Option<Ticket>,
                     direction: Direction|
     -> Value {
        let begun = match direction {
            Direction::Undo => ledger.begin_undo(),
            Direction::Redo => ledger.begin_redo(),
        };
        let Some((ticket, command)) = begun else {
            return false.into();
        };
        let (label, queue) = match direction {
            Direction::Undo => ("undo", &command.undo),
            Direction::Redo => ("redo", &command.redo),
        };
        events.push(format!("{label}:{}", command.name));
        let next = queue.borrow_mut().pop_front().unwrap_or(Value::Bool(true));
        if next == "defer" {
            *pending = Some(ticket);
            return "pending".into();
        }
        let outcome = if next == true {
            Outcome::Done
        } else {
            Outcome::NoWork
        };
        let (moved, retired) = ledger.finish(ticket, outcome);
        discard(events, retired.into_iter().collect());
        moved.into()
    };
    let mut trace = Vec::new();
    for step in steps {
        let op = step["op"].as_str().unwrap();
        let mut result = Value::Null;
        match op {
            "register" => register(
                &mut ledger,
                &mut events,
                step["name"].as_str().unwrap().to_owned(),
                step["source"].as_str().unwrap(),
                step,
            ),
            "registerMany" => {
                let sources = step["sources"].as_array().unwrap();
                for index in 0..step["count"].as_u64().unwrap() as usize {
                    let name = format!("{}{index}", step["prefix"].as_str().unwrap());
                    let source_name = sources[index % sources.len()].as_str().unwrap();
                    register(&mut ledger, &mut events, name, source_name, step);
                }
            }
            "undo" | "redo" => {
                let direction = if op == "undo" {
                    Direction::Undo
                } else {
                    Direction::Redo
                };
                result = step_once(&mut ledger, &mut events, &mut pending, direction);
            }
            "undoMany" | "redoMany" => {
                let direction = if op == "undoMany" {
                    Direction::Undo
                } else {
                    Direction::Redo
                };
                let mut moved = 0;
                for _ in 0..step["count"].as_u64().unwrap() {
                    if step_once(&mut ledger, &mut events, &mut pending, direction) == true {
                        moved += 1;
                    }
                }
                result = moved.into();
            }
            "forget" => {
                let ids: BTreeSet<String> = step["ids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| id.as_str().unwrap().to_owned())
                    .collect();
                let discarded = ledger.forget(source(step["source"].as_str().unwrap()), &ids);
                discard(&mut events, discarded);
            }
            "reset" => {
                let discarded = ledger.reset_source(step["source"].as_str().map(source));
                discard(&mut events, discarded);
            }
            "settle" => {
                let ticket = pending.take().expect("a pending inverse");
                let outcome = &step["outcome"];
                let (value, outcome) = if outcome == "reject" {
                    (None, Outcome::Failed)
                } else if outcome == true {
                    (Some(()), Outcome::Done)
                } else {
                    (Some(()), Outcome::NoWork)
                };
                let (moved, retired) = ledger.finish(ticket, outcome);
                discard(&mut events, retired.into_iter().collect());
                result = match value {
                    None => "rejected".into(),
                    Some(()) => moved.into(),
                };
            }
            other => panic!("op {other}"),
        }
        let mut observation = ledger_state(&ledger);
        observation.insert("op".into(), op.into());
        observation.insert("result".into(), result);
        observation.insert(
            "events".into(),
            std::mem::take(&mut events)
                .into_iter()
                .map(Value::from)
                .collect(),
        );
        trace.push(Value::Object(observation));
    }
    trace
}

fn note(input: &Value, persisted: bool) -> Entity {
    let mut fields = Map::new();
    fields.insert("createdAt".into(), Value::Null);
    fields.insert("modifiedAt".into(), Value::Null);
    fields.insert("contents".into(), input["contents"].clone());
    fields.insert(
        "position".into(),
        json!({ "left": 0.1, "top": 0.2, "width": 0.02, "height": 0.02 }),
    );
    fields.insert("color".into(), "#ffcc00".into());
    fields.insert("open".into(), false.into());
    if let Some(data) = input.get("recoveryData") {
        fields.insert("recoveryData".into(), data.clone());
    }
    Entity {
        kind: Kind::Note,
        identity: Identity {
            id: input["id"].as_str().unwrap().to_owned(),
            pdf_ref: input["pdfRef"].as_str().map(str::to_owned),
        },
        page_index: 0,
        revision: 0,
        persisted_revision: if persisted { 0 } else { -1 },
        deleted: false,
        author: None,
        materialized: false,
        image_data: None,
        fields,
    }
}

#[test]
fn indexed_import_preserves_parse_order_and_rolls_back_a_duplicate() {
    use super::annotations::{AnnotationStore, Error};
    let mut store = AnnotationStore::default();
    let z = note(
        &json!({"id":"z","contents":"first", "pdfRef":"9 0 R"}),
        true,
    );
    let a = note(
        &json!({"id":"a","contents":"second", "pdfRef":"8 0 R"}),
        true,
    );
    store
        .replace_from_document(vec![z.clone(), a.clone()], false, None, &[], None)
        .unwrap();
    let ids = |store: &AnnotationStore| {
        store
            .list()
            .map(|e| e.identity.id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&store), ["z", "a"]);
    let renamed = note(
        &json!({"id":"renamed","contents":"new","pdfRef":"9 0 R"}),
        true,
    );
    assert!(
        matches!(store.replace_from_document(vec![renamed.clone(),z],false,None,&[],None),
                     Err(Error::DuplicateParse(id)) if id=="z")
    );
    assert_eq!(store.get("z").unwrap().fields["contents"], "first");
    assert!(!store.has_changes_since_saved_baseline());
    let by_content = note(
        &json!({"id":"moved","contents":"second","pdfRef":"10 0 R"}),
        true,
    );
    store
        .replace_from_document(vec![by_content, renamed], false, None, &[], None)
        .unwrap();
    assert_eq!(ids(&store), ["z", "a"]);
    assert_eq!(store.get("z").unwrap().fields["contents"], "new");
    assert_eq!(
        store.get("a").unwrap().identity.pdf_ref.as_deref(),
        Some("10 0 R")
    );
}

/// Each view holds a copy of the history, so an edit copies the store: only the annotation it changes may
/// be made again, in a book that holds thousands.
#[test]
fn an_edit_shares_the_annotations_it_leaves_alone_with_the_copies_views_hold() {
    let mut history = DocumentHistory::default();
    let entities = (0..4).map(|index| on_page(&format!("a{index}"), index));
    history
        .read(entities.collect(), false, None, &[], None)
        .unwrap();
    let view = history.clone();
    let patch = Map::from_iter([("contents".into(), json!("edited"))]);
    history.update("a1", patch, 1).unwrap();
    let shared = |id: &str| {
        let (live, seen) = (history.annotations().get(id), view.annotations().get(id));
        std::ptr::eq(live.unwrap(), seen.unwrap())
    };
    assert_eq!(
        ["a0", "a1", "a2", "a3"].map(shared),
        [true, false, true, true]
    );
    assert_eq!(contents_of(&view, "a1"), "a1");
    assert_eq!(contents_of(&history, "a1"), "edited");
}

/// The annotations by page say what a walk over all of them says, after every kind of change.
#[test]
fn annotations_by_page_follow_every_change() {
    fn check(history: &DocumentHistory, step: &str) {
        let store = history.annotations();
        let live = || store.list().filter(|entity| !entity.deleted);
        for page in 0..4 {
            let walked: Vec<&Entity> = live().filter(|entity| entity.page_index == page).collect();
            assert_eq!(store.on_page(page).collect::<Vec<_>>(), walked, "{step}");
        }
        let walked: Vec<&Entity> = live()
            .filter(|entity| entity.kind == Kind::PlacedImage)
            .collect();
        assert_eq!(store.pictures().collect::<Vec<_>>(), walked, "{step}");
    }
    let picture = |id: &str, page_index| Entity {
        kind: Kind::PlacedImage,
        ..on_page(id, page_index)
    };
    let mut history = DocumentHistory::default();
    check(&history, "empty");
    let read = vec![
        on_page("a", 0),
        picture("p", 2),
        on_page("b", 0),
        on_page("c", 1),
    ];
    history.read(read, false, None, &[], None).unwrap();
    check(&history, "read");
    let patch = Map::from_iter([("contents".into(), json!("edited"))]);
    history.update("a", patch, 1).unwrap();
    check(&history, "update");
    history.delete("p", 2).unwrap();
    assert_eq!(history.annotations().pictures().count(), 0);
    check(&history, "delete");
    history
        .create(note(&json!({"id": "d", "contents": "new"}), false))
        .unwrap();
    assert_eq!(history.annotations().on_page(0).count(), 3);
    check(&history, "create");
    for step in ["undo create", "undo delete", "undo update"] {
        assert!(history.undo());
        check(&history, step);
    }
    assert!(history.redo() && history.redo());
    check(&history, "redo");
    let map = super::pages::PageMap::delete(3, &[0]).unwrap();
    let after = vec![on_page("c", 0)];
    history
        .record_pages(2, map, after, Default::default(), None, &[])
        .unwrap();
    assert_eq!(history.annotations().on_page(0).count(), 1);
    check(&history, "pages");
    assert!(history.undo());
    assert_eq!(history.annotations().on_page(0).count(), 2);
    check(&history, "undo pages");
}

#[test]
fn saved_comparison_tracks_undo_pending_save_and_page_exchange() {
    use super::annotations::AnnotationStore;
    let mut store = AnnotationStore::default();
    let original = note(&json!({"id":"a","contents":"original"}), true);
    store
        .replace_from_document(vec![original], false, None, &[], None)
        .unwrap();
    assert!(!store.has_changes_since_saved_baseline());
    let edit = store
        .update(
            "a",
            Map::from_iter([("contents".into(), json!("edited"))]),
            1,
        )
        .unwrap();
    assert!(store.has_changes_since_saved_baseline());
    store.replay(&edit, true);
    assert!(!store.has_changes_since_saved_baseline());
    store.replay(&edit, false);
    let saving = store.begin_save(None);
    let later = store.delete("a", 2).unwrap();
    assert!(store.has_changes_since_saved_baseline());
    store.mark_persisted(&saving, &[], None, false).unwrap();
    assert!(store.has_changes_since_saved_baseline());
    store.replay(&later, true);
    assert!(!store.has_changes_since_saved_baseline());
    let mut previous = store
        .take_pages(Vec::new(), None, &[], &super::pages::PageMap::identity(1))
        .unwrap();
    assert!(store.has_changes_since_saved_baseline());
    let empty = store.begin_save(None);
    store.mark_persisted(&empty, &[], None, false).unwrap();
    assert!(!store.has_changes_since_saved_baseline());
    store.exchange(&mut previous);
    assert!(store.has_changes_since_saved_baseline());
    store.exchange(&mut previous);
    assert!(!store.has_changes_since_saved_baseline());
}

fn plan_observation(save: &PendingSave) -> Value {
    let plan = &save.plan;
    json!({
        "steps": plan.steps.iter().map(|step| json!({
            "id": step.id,
            "operation": step.operation.name(),
            "dependsOn": step.depends_on,
            "pdfRef": step.fields.get("identity").and_then(|identity| identity.get("pdfRef")).cloned().unwrap_or(Value::Null),
            "knownPdfRefs": step.fields.get("knownPdfRefs").cloned().unwrap_or(Value::Null),
        })).collect::<Vec<_>>(),
        "expected": plan.expected.iter().map(|entity| json!({
            "id": entity.identity.id,
            "deleted": entity.deleted,
            "persistedRevision": entity.persisted_revision,
            "pdfRef": entity.identity.pdf_ref,
        })).collect::<Vec<_>>(),
        "changedObjectRefs": plan.changed_object_refs,
    })
}

fn store_observation(history: &DocumentHistory, op: &str, result: Value) -> Value {
    let store = history.annotations();
    let mut observation = ledger_state(history.ledger());
    observation.insert("op".into(), op.into());
    observation.insert("result".into(), result);
    observation.insert(
        "entities".into(),
        store
            .list()
            .map(|entity| {
                json!({
                    "id": entity.identity.id,
                    "pdfRef": entity.identity.pdf_ref,
                    "revision": entity.revision,
                    "persistedRevision": entity.persisted_revision,
                    "deleted": entity.deleted,
                    "contents": entity.fields.get("contents"),
                })
            })
            .collect(),
    );
    observation.insert(
        "dirty".into(),
        store
            .dirty_entities()
            .iter()
            .map(|entity| Value::from(entity.identity.id.clone()))
            .collect(),
    );
    observation.insert(
        "changed".into(),
        store.has_changes_since_saved_baseline().into(),
    );
    Value::Object(observation)
}

fn run_store(steps: &[Value]) -> Vec<Value> {
    let mut history = DocumentHistory::default();
    let mut saves: HashMap<String, PendingSave> = HashMap::new();
    let mut trace = Vec::new();
    let error = |error: super::annotations::Error| json!({ "error": error.to_string().split(':').next().unwrap() });
    for step in steps {
        let op = step["op"].as_str().unwrap();
        let id = step["id"].as_str().unwrap_or_default();
        let token = step["token"].as_str().map(str::to_owned);
        let result = match op {
            "import" => {
                history
                    .annotations_mut()
                    .import(note(step, step["persisted"] == true), false);
                Value::Null
            }
            "read" => {
                let entities = step["entities"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|entity| note(entity, true))
                    .collect();
                match history.read(entities, step["preserve"] == true, token, &[], None) {
                    Ok(_) => true.into(),
                    Err(e) => error(e),
                }
            }
            "create" => history
                .create(note(step, false))
                .map_or_else(error, |()| Value::Null),
            "update" => {
                let mut patch = Map::new();
                patch.insert("contents".into(), step["contents"].clone());
                history
                    .update(id, patch, 1)
                    .map_or_else(error, |()| Value::Null)
            }
            "delete" => history.delete(id, 1).map_or_else(error, |()| Value::Null),
            "undo" => history.undo().into(),
            "redo" => history.redo().into(),
            "resetTimeline" => {
                history.reset();
                Value::Null
            }
            "save" => {
                let save = history.begin_save(token);
                let observation = plan_observation(&save);
                saves.insert(step["frontier"].as_str().unwrap().to_owned(), save);
                observation
            }
            "ack" => {
                let save = &saves[step["frontier"].as_str().unwrap()];
                let bindings: Vec<Binding> = step["bindings"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .map(|pair| Binding {
                                annotation_id: pair[0].as_str().unwrap().to_owned(),
                                pdf_ref: pair[1].as_str().unwrap().to_owned(),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                history
                    .annotations_mut()
                    .mark_persisted(
                        save.frontier(),
                        &bindings,
                        token.as_deref(),
                        step["preserve"] == true,
                    )
                    .map_or_else(error, |()| Value::Null)
            }
            other => panic!("op {other}"),
        };
        trace.push(store_observation(&history, op, result));
    }
    trace
}

#[test]
fn the_ledger_reproduces_the_typescript_goldens() {
    let (scenarios, traces) = goldens();
    for scenario in scenarios["ledger"].as_array().unwrap() {
        let steps = scenario["steps"].as_array().unwrap();
        let name = scenario["name"].as_str().unwrap();
        compare("ledger", name, steps, run_ledger(steps), &traces);
    }
}

#[test]
fn the_annotation_history_reproduces_the_typescript_goldens() {
    let (scenarios, traces) = goldens();
    for scenario in scenarios["store"].as_array().unwrap() {
        let steps = scenario["steps"].as_array().unwrap();
        let name = scenario["name"].as_str().unwrap();
        compare("store", name, steps, run_store(steps), &traces);
    }
}

fn saved_note(contents: &str) -> Entity {
    note(
        &json!({ "id": "n", "pdfRef": "16 0 R", "contents": contents }),
        true,
    )
}

fn contents(history: &DocumentHistory) -> Value {
    history.annotations().get("n").unwrap().fields["contents"].clone()
}

#[test]
fn a27_undo_after_save_reverses_the_saved_edit_and_needs_a_new_write() {
    let mut history = DocumentHistory::default();
    history
        .read(vec![saved_note("before")], false, None, &[], None)
        .unwrap();
    let mut patch = Map::new();
    patch.insert("contents".into(), "after".into());
    history.update("n", patch, 1).unwrap();
    let save = history.begin_save(None);
    history.settle(save, Settled::Published(&[])).unwrap();
    assert!(!history.dirty());
    assert!(history.undo());
    assert_eq!(contents(&history), "before");
    assert!(history.dirty());
    let save = history.begin_save(None);
    assert!(
        save.plan
            .steps
            .iter()
            .any(|step| step.operation == plan::Operation::WriteFreeTextContents),
        "undo after a save writes the inverse, never truncates the file"
    );
    history.settle(save, Settled::Published(&[])).unwrap();
    assert!(!history.dirty());
    assert!(history.redo());
    assert_eq!(contents(&history), "after");
    assert!(history.dirty());
}

#[test]
fn a19_linked_views_replay_one_semantic_edit_once() {
    // Two views of one document hold the same history; each Redo replays the next edit, never one twice.
    let history = RefCell::new(DocumentHistory::default());
    history
        .borrow_mut()
        .read(vec![saved_note("one")], false, None, &[], None)
        .unwrap();
    for text in ["two", "three"] {
        let mut patch = Map::new();
        patch.insert("contents".into(), text.into());
        history.borrow_mut().update("n", patch, 1).unwrap();
    }
    let (left, right) = (&history, &history);
    assert!(left.borrow_mut().undo());
    assert!(right.borrow_mut().undo());
    assert_eq!(contents(&history.borrow()), "one");
    assert!(!right.borrow_mut().undo());
    assert!(left.borrow_mut().redo());
    assert_eq!(contents(&history.borrow()), "two");
    assert!(right.borrow_mut().redo());
    assert_eq!(contents(&history.borrow()), "three");
    assert!(!left.borrow_mut().redo());
    let revision = history.borrow().annotations().get("n").unwrap().revision;
    assert_eq!(
        revision, 6,
        "two edits, two undos and two redos: six revisions"
    );
}

#[test]
fn object_references_normalize_as_the_typescript_patterns_find_them() {
    let cases = [
        (Some("12 0 R"), Some("12 0 R")),
        (Some("12R"), Some("12 0 R")),
        (Some("12R3"), Some("12 3 R")),
        (Some(" 007 2 r "), Some("7 2 R")),
        (Some("annot-24R"), Some("24 0 R")),
        (Some("0 0 R"), None),
        (Some("0R"), None),
        (Some("12 0 R5"), None),
        (Some("pdf"), None),
        (Some(""), None),
        (None, None),
        (Some("99999999999999999 0 R"), None),
    ];
    for (input, expected) in cases {
        assert_eq!(
            plan::normalize_object_ref(input).as_deref(),
            expected,
            "{input:?}"
        );
    }
}

#[test]
fn identity_reports_are_validated_at_the_engine_boundary() {
    let ok = json!([{ "annotationId": " a ", "pdfRef": "12 0 R" }, { "annotationId": "b", "pdfRef": " 13 1 R" }]);
    assert_eq!(
        plan::normalize_bindings(Some(&ok), Scope::Save).unwrap(),
        vec![
            Binding {
                annotation_id: "a".into(),
                pdf_ref: "12 0 R".into()
            },
            Binding {
                annotation_id: "b".into(),
                pdf_ref: "13 1 R".into()
            },
        ]
    );
    assert_eq!(plan::normalize_bindings(None, Scope::Chunk), Ok(vec![]));
    let refused = [
        json!({}),
        json!([1]),
        json!([{ "annotationId": "a" }]),
        json!([{ "annotationId": "a", "pdfRef": "12 0 R", "extra": 1 }]),
        json!([{ "annotationId": " ", "pdfRef": "12 0 R" }]),
        json!([{ "annotationId": "a", "pdfRef": "12R" }]),
        json!([{ "annotationId": "a", "pdfRef": "012 0 R" }]),
        json!([{ "annotationId": "a", "pdfRef": 12 }]),
        json!([{ "annotationId": "a", "pdfRef": "12 0 R" }, { "annotationId": "a", "pdfRef": "13 0 R" }]),
        json!([{ "annotationId": "a", "pdfRef": "12 0 R" }, { "annotationId": "b", "pdfRef": "12 0 R" }]),
        json!([{ "annotationId": "x".repeat(plan::ANNOTATION_ID_BYTES + 1), "pdfRef": "12 0 R" }]),
    ];
    for value in refused {
        assert!(
            plan::normalize_bindings(Some(&value), Scope::Save).is_err(),
            "{value}"
        );
    }
    let many: Vec<Value> = (1..=plan::CHUNK_ITEMS + 1)
        .map(|n| json!({ "annotationId": format!("a{n}"), "pdfRef": format!("{n} 0 R") }))
        .collect();
    let many = Value::Array(many);
    assert!(plan::normalize_bindings(Some(&many), Scope::Chunk).is_err());
    assert_eq!(
        plan::normalize_bindings(Some(&many), Scope::Save)
            .unwrap()
            .len(),
        plan::CHUNK_ITEMS + 1
    );
}

#[test]
fn undo_while_another_view_saves_a_creation_queues_its_deletion() {
    let mut history = DocumentHistory::default();
    history
        .create(note(&json!({"id": "n", "contents": "new"}), false))
        .unwrap();
    let save = history.begin_save(Some("v1".into()));
    assert!(history.undo());
    let binding = Binding {
        annotation_id: "n".into(),
        pdf_ref: "16 0 R".into(),
    };
    history
        .settle(save, Settled::Published(&[binding]))
        .unwrap();
    assert!(history.dirty());
    let removed = history.annotations().get("n").unwrap();
    assert!(removed.deleted && removed.is_dirty());
    assert_eq!(removed.identity.pdf_ref.as_deref(), Some("16 0 R"));
    let inverse = history.begin_save(Some("v2".into()));
    assert_eq!(inverse.plan.steps.len(), 1);
    assert_eq!(
        inverse.plan.steps[0].operation,
        plan::Operation::DeleteAnnotation
    );
    history.settle(inverse, Settled::Published(&[])).unwrap();
    assert!(!history.dirty());
    assert!(history.redo());
    assert!(history.dirty());
    assert_eq!(
        history.annotations().get("n").unwrap().identity.pdf_ref,
        None
    );
}

fn picture_ref(name: &str) -> String {
    format!("{} 0 R", name.as_bytes()[0])
}

/// A picture read from a file.
fn saved_picture(name: &str) -> Entity {
    Entity {
        kind: Kind::PlacedImage,
        identity: Identity {
            id: name.into(),
            pdf_ref: Some(picture_ref(name)),
        },
        page_index: 0,
        revision: 0,
        persisted_revision: 0,
        deleted: false,
        author: None,
        materialized: false,
        image_data: None,
        fields: Map::from_iter([(
            "image".to_owned(),
            json!({"objectNumber": 5, "generationNumber": 0}),
        )]),
    }
}

/// A picture placed in this session, with 100 MiB of its own.
fn new_picture(name: &str) -> Entity {
    Entity {
        identity: Identity {
            id: name.into(),
            pdf_ref: None,
        },
        persisted_revision: -1,
        image_data: Some("a".repeat(100 * 1024 * 1024).into()),
        fields: Map::from_iter([("image".to_owned(), json!({"kind": "raster"}))]),
        ..saved_picture(name)
    }
}

/// A document read with these pictures in it.
fn with_pictures(names: &[&str]) -> DocumentHistory {
    let pictures = names.iter().map(|name| saved_picture(name)).collect();
    let mut history = DocumentHistory::default();
    history.read(pictures, false, None, &[], None).unwrap();
    history
}

/// Deletes a picture, saves that and keeps a copy of 100 MiB, so that the limit holds two.
fn delete_and_save(history: &mut DocumentHistory, name: &str) -> Arc<str> {
    let copy: Arc<str> = "a".repeat(100 * 1024 * 1024).into();
    history.delete(name, 1).unwrap();
    let save = history.begin_save(None);
    history.settle(save, Settled::Published(&[])).unwrap();
    history.keep_pictures(vec![(name.to_owned(), copy.clone())]);
    copy
}

fn has_copy(history: &DocumentHistory, name: &str) -> bool {
    let picture = history.annotations().get(name).unwrap();
    assert!(!picture.deleted, "{name}");
    picture.image_data.is_some()
}

/// The copies Undo keeps of saved picture deletions share one limit for the document, however many
/// Saves they came from: the oldest go first.
#[test]
fn the_copies_of_deleted_pictures_share_one_limit() {
    let names = ["first", "second", "third"];
    let mut history = with_pictures(&names);
    for name in names {
        delete_and_save(&mut history, name);
    }
    while history.undo() {}
    let kept = names.map(|name| has_copy(&history, name));
    assert_eq!(kept, [false, true, true]);
}

/// A copy over the limit is freed also when the picture was restored and deleted again meanwhile, by Redo
/// or, after another edit, anew. A picture that is shown keeps its copy.
#[test]
fn no_deleted_picture_holds_a_copy_outside_the_limit() {
    let mut held = Vec::new();
    for case in ["redone", "moved and deleted", "shown"] {
        let mut history = with_pictures(&["first", "second", "third"]);
        let copy = delete_and_save(&mut history, "first");
        assert!(history.undo());
        assert!(has_copy(&history, "first"));
        match case {
            "redone" => assert!(history.redo()),
            "moved and deleted" => {
                let patch = Map::from_iter([("rotation".to_owned(), json!(90))]);
                history.update("first", patch, 2).unwrap();
                assert!(has_copy(&history, "first"));
                history.delete("first", 3).unwrap();
                assert!(history.undo());
                assert!(has_copy(&history, "first"));
                assert!(history.redo());
            }
            _ => {}
        }
        delete_and_save(&mut history, "second");
        delete_and_save(&mut history, "third");
        if case == "shown" {
            assert!(has_copy(&history, "first"));
            // Deleted again it is the newest copy, and Undo still has it.
            history.delete("first", 4).unwrap();
            assert!(history.undo());
            assert!(has_copy(&history, "first"));
        } else if Arc::strong_count(&copy) > 1 {
            held.push(case);
        }
    }
    assert!(held.is_empty(), "copies outside the limit: {held:?}");
}

/// The bytes of a picture placed in this session count too once its deletion is saved, whether or not the
/// saved file was read again before. A new picture that is not saved is never dropped.
#[test]
fn a_placed_picture_counts_once_its_deletion_is_saved() {
    let mut held = Vec::new();
    for read_again in [false, true] {
        let mut history = with_pictures(&["second", "third"]);
        let picture = new_picture("first");
        let bytes = Arc::downgrade(picture.image_data.as_ref().unwrap());
        history.create(picture).unwrap();
        let save = history.begin_save(None);
        let binding = Binding {
            annotation_id: "first".into(),
            pdf_ref: picture_ref("first"),
        };
        history
            .settle(save, Settled::Published(&[binding]))
            .unwrap();
        if read_again {
            let read = ["first", "second", "third"].map(saved_picture).into();
            history.read(read, false, None, &[], None).unwrap();
            delete_and_save(&mut history, "first");
        } else {
            history.delete("first", 1).unwrap();
            let save = history.begin_save(None);
            history.settle(save, Settled::Published(&[])).unwrap();
        }
        // Below the limit every step still has the picture.
        assert!(history.undo() && has_copy(&history, "first"));
        assert!(history.undo() && history.redo());
        assert!(has_copy(&history, "first"));
        assert!(history.redo());

        delete_and_save(&mut history, "second");
        delete_and_save(&mut history, "third");
        if bytes.upgrade().is_some() {
            held.push(if read_again {
                "read again"
            } else {
                "not read again"
            });
        }
        history.create(new_picture("new")).unwrap();
        assert!(history.undo() && history.redo());
        assert!(has_copy(&history, "new"));
        history.delete("new", 2).unwrap();
        assert!(history.undo() && has_copy(&history, "new"));
    }
    assert!(held.is_empty(), "bytes outside the limit: {held:?}");
}

#[test]
fn a_refused_save_does_not_retain_an_undone_creation() {
    let mut history = DocumentHistory::default();
    history
        .create(note(&json!({"id": "n", "contents": "new"}), false))
        .unwrap();
    let save = history.begin_save(None);
    history.settle(save, Settled::Unwritten).unwrap();
    assert!(history.undo());
    assert!(history.annotations().get("n").is_none());
    assert!(!history.dirty());
}

/// M20: a file entry is one step of the same timeline: Undo and Redo name the revision to make current.
#[test]
fn file_entries_swap_the_revision_and_keep_twenty_states() {
    use super::document::{DocumentHistory, MAX_FILE_STATES};
    let mut history = DocumentHistory::default();
    assert_eq!(history.revision(), 1);
    history.record_file(2);
    assert_eq!(history.revision(), 2);
    assert!(history.undo());
    assert_eq!(history.revision(), 1);
    assert_eq!(history.file_revisions(), BTreeSet::from([2]));
    assert!(history.redo());
    assert_eq!(history.revision(), 2);
    // 20 file states at most: the oldest goes, and the store is told what to keep.
    for after in 3..=30 {
        history.record_file(after);
    }
    let kept = history.file_revisions();
    assert_eq!(kept.len() + 1, MAX_FILE_STATES);
    assert_eq!((kept.first(), kept.last()), (Some(&11), Some(&29)));
}

/// An annotation written after new bytes is not on their other side, and a Save of it under a new
/// revision leaves that side as it was: the step after the Save finds both sides whole.
#[test]
fn a_save_under_a_new_revision_changes_only_the_live_side() {
    use super::pages::PageMap;
    let mut history = DocumentHistory::default();
    history
        .read(
            vec![on_page("a", 0), on_page("b", 1)],
            false,
            None,
            &[],
            None,
        )
        .unwrap();
    let mut patch = Map::new();
    patch.insert("contents".into(), "before".into());
    history.update("b", patch, 1).unwrap();
    let mut read = on_page("b", 0);
    read.fields.insert("contents".into(), "before".into());
    history
        .record_pages(
            2,
            PageMap::delete(2, &[0]).unwrap(),
            vec![read],
            Default::default(),
            None,
            &[],
        )
        .unwrap();
    history
        .create(note(&json!({"id": "later", "contents": "later"}), false))
        .unwrap();
    let save = history.begin_save(None);
    history.settle(save, Settled::Published(&[])).unwrap();
    history.set_revision(3);
    assert!(!history.dirty());

    assert!(history.undo() && history.undo());
    assert_eq!(history.revision(), 1);
    assert_eq!(pages_of(&history), [("a".into(), 0), ("b".into(), 1)]);
    assert!(history.dirty());
    // The published file holds the older edit, but revision 1 does not: redone, it must still be written.
    assert!(history.undo());
    assert_eq!(contents_of(&history, "b"), "b");
    assert!(history.redo());
    assert!(history.annotations().get("b").unwrap().is_dirty());
    assert_eq!(history.annotations().pending_changes().len(), 1);

    assert!(history.redo() && history.redo());
    assert_eq!(history.revision(), 3);
    assert_eq!(pages_of(&history), [("b".into(), 0), ("later".into(), 0)]);
    assert!(!history.dirty(), "the file holds exactly this");
}

fn on_page(id: &str, page_index: u32) -> Entity {
    Entity {
        page_index,
        ..note(
            &json!({ "id": id, "pdfRef": format!("{} 0 R", 10 + page_index), "contents": id }),
            true,
        )
    }
}

fn pages_of(history: &DocumentHistory) -> Vec<(String, u32)> {
    history
        .annotations()
        .list()
        .filter(|entity| !entity.deleted)
        .map(|entity| (entity.identity.id.clone(), entity.page_index))
        .collect()
}

/// M18: a page operation's entry swaps the live annotations of its two sides, so Undo brings back the
/// unsaved edit on a removed page and Redo the read of the result.
#[test]
fn a_page_operation_swaps_its_sides_and_older_edits_replay_on_their_own_numbering() {
    use super::document::DocumentHistory;
    use super::pages::PageMap;
    let mut history = DocumentHistory::default();
    history
        .read(
            vec![on_page("a", 0), on_page("b", 2)],
            false,
            None,
            &[],
            None,
        )
        .unwrap();
    let mut patch = Map::new();
    patch.insert("contents".into(), "edited".into());
    history.update("b", patch, 1).unwrap();
    assert!(history.dirty());
    // Delete page 1 of 3: the result holds "a" on page 0 and the edited "b", now on page 1.
    let map = PageMap::delete(3, &[1]).unwrap();
    let read = Entity {
        fields: on_page("b", 1)
            .fields
            .into_iter()
            .chain([("contents".to_owned(), json!("edited"))])
            .collect(),
        ..on_page("b", 1)
    };
    history
        .record_pages(
            2,
            map,
            vec![on_page("a", 0), read],
            Default::default(),
            None,
            &[],
        )
        .unwrap();
    assert_eq!(pages_of(&history), [("a".into(), 0), ("b".into(), 1)]);
    assert!(
        history.annotations().pending_changes().is_empty(),
        "the result's bytes hold every edit"
    );
    assert_eq!(history.file_revisions(), BTreeSet::from([1]));
    assert!(history.undo());
    assert_eq!(pages_of(&history), [("a".into(), 0), ("b".into(), 2)]);
    assert_eq!(contents_of(&history, "b"), "edited");
    assert!(
        history.annotations().get("b").unwrap().is_dirty(),
        "unsaved again"
    );
    // The edit before the operation undoes in the numbering it was made in.
    assert!(history.undo());
    assert_eq!(contents_of(&history, "b"), "b");
    assert!(history.redo());
    assert!(history.redo());
    assert_eq!(pages_of(&history), [("a".into(), 0), ("b".into(), 1)]);
}

fn contents_of(history: &DocumentHistory, id: &str) -> Value {
    history.annotations().get(id).unwrap().fields["contents"].clone()
}

/// M18: when the bound of 20 file states drops the oldest page operation, the edits older than it,
/// which belong to the numbering before it, go too.
#[test]
fn the_oldest_page_operation_leaves_with_everything_older() {
    use super::document::DocumentHistory;
    use super::pages::PageMap;
    let mut history = DocumentHistory::default();
    history
        .read(vec![on_page("a", 0)], false, None, &[], None)
        .unwrap();
    let mut patch = Map::new();
    patch.insert("contents".into(), "edited".into());
    history.update("a", patch, 1).unwrap();
    for after in 2..=21 {
        history
            .record_pages(
                after,
                PageMap::touch(1, &[0]).unwrap(),
                vec![on_page("a", 0)],
                Default::default(),
                None,
                &[],
            )
            .unwrap();
    }
    let mut undone = 0;
    while history.undo() {
        undone += 1;
    }
    assert_eq!(undone, 19, "19 page operations, and nothing older");
}

/// M27 (E133, E073): a Save that publishes a page operation's result leaves the document clean. The
/// result's read replaces the live annotations, so what the file held before (a deleted annotation,
/// one the read names anew) is no longer live and must not linger in the saved baseline. Undo of the
/// operation after the Save still differs from the file.
#[test]
fn saving_a_page_operation_leaves_the_document_clean() {
    use super::pages::PageMap;
    let mut history = DocumentHistory::default();
    history
        .read(
            vec![on_page("a", 0), on_page("b", 2), on_page("gone", 2)],
            false,
            None,
            &[],
            None,
        )
        .unwrap();
    history.delete("gone", 1).unwrap();
    // Delete page 2 of 3; "b" is read again on page 1, and a note without /NM ("a") under a new name.
    let renamed = Entity {
        identity: Identity {
            id: "a-read-again".into(),
            pdf_ref: Some("10 0 R".into()),
        },
        ..on_page("a", 0)
    };
    history
        .record_pages(
            2,
            PageMap::delete(3, &[1]).unwrap(),
            vec![renamed, on_page("b", 1)],
            Default::default(),
            None,
            &[],
        )
        .unwrap();
    assert!(history.dirty(), "the operation is unsaved");
    let save = history.begin_save(Some("r2".into()));
    history.settle(save, Settled::Published(&[])).unwrap();
    assert!(!history.dirty(), "the Save published every change");
    let save = history.begin_save(Some("r2".into()));
    history.settle(save, Settled::Published(&[])).unwrap();
    assert!(!history.dirty());
    assert!(history.undo());
    assert!(
        history.dirty(),
        "Undo after the Save differs from the file again"
    );
}

#[test]
fn placing_and_editing_a_large_photo_keeps_30_earlier_undo_steps_and_shares_image_bytes() {
    use std::sync::Arc;

    let mut history = DocumentHistory::default();
    for i in 0..30 {
        history
            .create(note(
                &json!({ "id": format!("note-{i}"), "contents": format!("Step {i}") }),
                false,
            ))
            .unwrap();
    }

    // ~26 MiB base64 payload (~52 MiB UTF-16 estimate) exceeds MAX_COMMAND_BYTES (32 MiB).
    let large_b64 = "A".repeat(26 * 1024 * 1024);
    let mut fields = Map::new();
    fields.insert("createdAt".into(), 1.into());
    fields.insert("modifiedAt".into(), Value::Null);
    fields.insert(
        "rect".into(),
        json!({ "left": 0.1, "top": 0.1, "width": 0.4, "height": 0.4 }),
    );
    fields.insert("rotation".into(), 0.into());
    fields.insert(
        "image".into(),
        json!({
            "kind": "raster",
            "mimeType": "image/jpeg",
            "dataBase64": large_b64,
            "byteLength": 19_500_000,
            "sha256": "a".repeat(64),
            "width": 4000,
            "height": 3000,
        }),
    );
    let image_entity = Entity {
        kind: Kind::PlacedImage,
        identity: Identity {
            id: "large-photo".into(),
            pdf_ref: None,
        },
        page_index: 0,
        revision: 0,
        persisted_revision: -1,
        deleted: false,
        author: None,
        materialized: false,
        image_data: None,
        fields,
    };
    history.create(image_entity).unwrap();

    let placed = history.annotations().get("large-photo").unwrap();
    assert!(
        placed.fields["image"].get("dataBase64").is_none(),
        "base64 bytes must be detached out of JSON fields"
    );
    let initial_arc = Arc::clone(placed.image_data.as_ref().expect("detached image_data"));
    assert_eq!(initial_arc.len(), 26 * 1024 * 1024);

    // Move the placed image; before/after snapshots must share the same Arc<str> allocation.
    let mut move_patch = Map::new();
    move_patch.insert(
        "rect".into(),
        json!({ "left": 0.25, "top": 0.2, "width": 0.4, "height": 0.4 }),
    );
    history.update("large-photo", move_patch, 2).unwrap();
    let moved = history.annotations().get("large-photo").unwrap();
    assert!(
        Arc::ptr_eq(&initial_arc, moved.image_data.as_ref().unwrap()),
        "updating a placed image must share its raster buffer by reference"
    );

    // Undo move, undo image placement, and undo all 30 earlier steps.
    assert!(history.undo());
    let unmoved = history.annotations().get("large-photo").unwrap();
    assert_eq!(unmoved.fields["rect"]["left"], json!(0.1));
    assert!(Arc::ptr_eq(
        &initial_arc,
        unmoved.image_data.as_ref().unwrap()
    ));

    assert!(history.undo());
    assert!(history.annotations().get("large-photo").is_none());

    for remaining in (0..30).rev() {
        assert!(
            history.undo(),
            "earlier step {remaining} must remain undoable after placing a large photo"
        );
    }
    assert!(!history.can_undo());
    assert_eq!(history.annotations().list().count(), 0);

    // Redo all 32 steps and confirm the shared image buffer survives intact.
    for _ in 0..32 {
        assert!(history.redo());
    }
    let restored = history.annotations().get("large-photo").unwrap();
    assert_eq!(restored.fields["rect"]["left"], json!(0.25));
    assert!(Arc::ptr_eq(
        &initial_arc,
        restored.image_data.as_ref().unwrap()
    ));
    assert_eq!(
        restored.image_data_base64().unwrap().len(),
        26 * 1024 * 1024
    );
}

#[test]
fn border_preserves_authored_numbers_on_reread_and_unknown_page_falls_back_to_different() {
    use super::annotations::AnnotationStore;
    use crate::layout::PageBox;
    let crop = PageBox {
        view_box: [10_000.0, 0.0, 10_100.0, 792.0],
        rotation: 0,
        user_unit: 1.0,
    };
    let mut store = AnnotationStore::default();
    let authored_left = (10_012.000_45 - 10_000.0) / 100.0;
    let file_left = (10_012.0 - 10_000.0) / 100.0;
    let mut original = note(
        &json!({"id": "n1", "pdfRef": "10 0 R", "contents": "Pin"}),
        true,
    );
    original.fields["position"] =
        json!({"left": authored_left, "top": 0.2, "width": 0.02, "height": 0.02});
    store
        .replace_from_document(
            vec![original.clone()],
            false,
            Some("1".into()),
            &[crop],
            None,
        )
        .unwrap();
    assert!(!store.has_changes_since_saved_baseline());

    // Border 1: a re-read whose coordinate only suffered page f32 rounding keeps the authored
    // number in memory and baselines, so the document stays clean.
    let mut reread = original.clone();
    reread.fields["position"] =
        json!({"left": file_left, "top": 0.2, "width": 0.02, "height": 0.02});
    store
        .replace_from_document(vec![reread.clone()], true, Some("1".into()), &[crop], None)
        .unwrap();
    assert!(!store.has_changes_since_saved_baseline());
    assert!(store.pending_changes().is_empty());
    assert_eq!(
        store.get("n1").unwrap().fields["position"]["left"],
        json!(authored_left)
    );

    // Without a PageBox, the safe direction is "different": a rounding drift is not assumed equal.
    let mut no_page = AnnotationStore::default();
    no_page
        .replace_from_document(vec![original.clone()], false, Some("1".into()), &[], None)
        .unwrap();
    no_page
        .replace_from_document(vec![reread.clone()], true, Some("1".into()), &[], None)
        .unwrap();
    assert!(no_page.has_changes_since_saved_baseline());

    // In-memory edits are compared EXACTLY: even a 3.8e-6 move on a 14,400 pt page is dirty.
    let edit = store
        .update(
            "n1",
            Map::from_iter([(
                "position".into(),
                json!({"left": authored_left + 3.8e-6, "top": 0.2, "width": 0.02, "height": 0.02}),
            )]),
            2,
        )
        .unwrap();
    assert!(store.has_changes_since_saved_baseline());
    let pending = store.pending_changes();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1, vec!["position"]);

    // Undo back to authored baseline clears the unsaved mark exactly.
    store.replay(&edit, true);
    assert!(!store.has_changes_since_saved_baseline());
}

#[test]
fn reconcile_buckets_match_within_page_rounding_without_guessing_ambiguity() {
    use super::annotations::AnnotationStore;
    use crate::layout::PageBox;
    let crop = PageBox {
        view_box: [10_000.0, 0.0, 10_612.0, 792.0],
        rotation: 0,
        user_unit: 1.0,
    };
    let mut store = AnnotationStore::default();
    let mut first = note(
        &json!({"id": "a", "pdfRef": "10 0 R", "contents": "same"}),
        true,
    );
    first.fields["position"] =
        json!({"left": 0.100_049_9, "top": 0.2, "width": 0.02, "height": 0.02});
    let mut second = note(
        &json!({"id": "b", "pdfRef": "11 0 R", "contents": "same"}),
        true,
    );
    second.fields["position"] = json!({"left": 0.5, "top": 0.2, "width": 0.02, "height": 0.02});
    store
        .replace_from_document(vec![first, second.clone()], false, None, &[crop], None)
        .unwrap();

    // Parsed entity lost both id and pdfRef, and its float drifted by 2e-7 (within crop's ~8e-7
    // f32 half-step): float-free ReconcileKey + page-aware border comparison binds it to "a".
    let mut renamed = note(
        &json!({"id": "new-name", "pdfRef": "99 0 R", "contents": "same"}),
        true,
    );
    renamed.fields["position"] =
        json!({"left": 0.100_050_1, "top": 0.2, "width": 0.02, "height": 0.02});
    store
        .replace_from_document(vec![renamed, second], false, None, &[crop], None)
        .unwrap();
    assert_eq!(
        store.get("a").unwrap().identity.pdf_ref.as_deref(),
        Some("99 0 R")
    );
    assert!(store.get("new-name").is_none());

    // Two live entities at the same place stay ambiguous and are not guessed.
    let mut dup_store = AnnotationStore::default();
    let x1 = note(
        &json!({"id": "x1", "pdfRef": "1 0 R", "contents": "dup"}),
        true,
    );
    let x2 = note(
        &json!({"id": "x2", "pdfRef": "2 0 R", "contents": "dup"}),
        true,
    );
    dup_store
        .replace_from_document(vec![x1, x2], false, None, &[crop], None)
        .unwrap();
    let unmatched = note(
        &json!({"id": "other", "pdfRef": "9 0 R", "contents": "dup"}),
        true,
    );
    dup_store
        .replace_from_document(vec![unmatched], false, None, &[crop], None)
        .unwrap();
    assert!(dup_store.get("other").is_some());
    assert!(dup_store.get("x1").is_none() && dup_store.get("x2").is_none());
}

/// Large documents keep fewer states: the oldest file entries go while the files take too much.
#[test]
fn file_entries_are_bounded_by_what_their_files_take() {
    use super::document::{DocumentHistory, MAX_FILE_BYTES};
    use std::collections::BTreeMap;
    let quarter = MAX_FILE_BYTES / 4;
    let sizes = |size: u64| (1..=20).map(|id| (id, size)).collect::<BTreeMap<_, _>>();
    let mut history = DocumentHistory::default();
    for after in 2..=9 {
        history.record_file(after);
        history.limit_file_bytes(&sizes(quarter));
    }
    assert_eq!(history.file_revisions(), BTreeSet::from([5, 6, 7, 8]));
    assert!((0..4).all(|_| history.undo()) && !history.can_undo());
    assert_eq!(history.revision(), 5);
    assert!((0..4).all(|_| history.redo()));
    // The newest change can always be undone.
    history.record_file(10);
    history.limit_file_bytes(&sizes(MAX_FILE_BYTES * 2));
    assert_eq!(history.file_revisions(), BTreeSet::from([9]));
    assert!(history.undo());
}

/// The annotations of the other sides are full states: their estimate is bounded together too.
#[test]
fn file_entries_are_bounded_by_what_their_annotations_take() {
    use super::document::{DocumentHistory, MAX_SIDE_MEMORY};
    let image: std::sync::Arc<str> = "A".repeat(MAX_SIDE_MEMORY as usize / 4).into();
    let mut history = DocumentHistory::default();
    let mut entity = note(&json!({"id": "n", "contents": "new"}), false);
    entity.image_data = Some(image);
    history.create(entity).unwrap();
    for after in 2..=9 {
        history.record_file(after);
    }
    assert_eq!(history.file_revisions(), BTreeSet::from([6, 7, 8]));
    assert!((0..3).all(|_| history.undo()));
    assert_eq!(history.revision(), 6);
}

/// After Undo across a Save the live state equals the saved file while its own bytes lack the edit.
#[test]
fn pending_edits_are_measured_against_the_working_bytes() {
    let mut history = super::document::DocumentHistory::default();
    history
        .create(note(&json!({"id": "n", "contents": "new"}), false))
        .unwrap();
    history
        .record_pages(
            2,
            super::pages::PageMap::touch(1, &[0]).unwrap(),
            vec![on_page("n", 0)],
            Default::default(),
            None,
            &[],
        )
        .unwrap();
    let save = history.begin_save(None);
    history.settle(save, Settled::Published(&[])).unwrap();
    assert!(!history.dirty() && !history.pending());
    assert!(history.undo());
    assert!(history.pending());
}

#[test]
fn recovery_withdraws_only_the_locked_deletion_once() {
    let parent = note(
        &json!({"id":"A","contents":"parent","pdfRef":"5 0 R"}),
        true,
    );
    let other = note(&json!({"id":"B","contents":"other","pdfRef":"6 0 R"}), true);
    for unpublished in [false, true] {
        for edited in [false, true] {
            let mut history = DocumentHistory::default();
            let mut draft = vec![parent.clone(), other.clone()];
            for e in &mut draft {
                e.deleted = true;
                e.revision += 1;
            }
            if edited {
                draft[0].fields["contents"] = "edited".into();
            }
            let mut changes = BTreeSet::from(["deleted".to_owned()]);
            if edited {
                changes.insert("contents".into());
            }
            history.recover(draft, HashMap::from([("A".into(), changes)]));
            history.set_locked_reply_refs(BTreeSet::from(["5R".to_owned()]));
            let read = || vec![parent.clone(), other.clone()];
            assert!(
                history
                    .read(read(), unpublished, None, &[], Some(RecoveryFile::Proven))
                    .unwrap()
                    .locked
            );
            let kept = history.annotations().get("A").unwrap();
            assert!(!kept.deleted);
            assert_eq!(kept.is_dirty(), edited);
            assert_eq!(
                kept.fields["contents"],
                if edited { "edited" } else { "parent" }
            );
            assert!(history.annotations().get("B").unwrap().deleted);
            assert!(
                !history
                    .read(read(), unpublished, None, &[], None)
                    .unwrap()
                    .locked
            );
        }
    }
}

#[test]
fn recovery_never_sends_an_unmatched_note_deletion_to_the_writer() {
    let original = note(
        &json!({"id":"A","contents":"edited","pdfRef":"5 0 R"}),
        true,
    );
    for unpublished in [false, true] {
        for edited in [false, true] {
            let mut history = DocumentHistory::default();
            let mut deletion = original.clone();
            deletion.deleted = true;
            deletion.revision += 1;
            let mut changes = BTreeSet::from(["deleted".to_owned()]);
            if edited {
                changes.insert("contents".into());
            }
            history.recover(vec![deletion], HashMap::from([("A".into(), changes)]));
            let mut other = original.clone();
            other.page_index += 1;
            other.identity.id = "B".into();
            other.fields["contents"] = "survivor".into();
            let notice = history
                .read(
                    vec![other],
                    unpublished,
                    None,
                    &[],
                    Some(RecoveryFile::Proven),
                )
                .unwrap();
            assert!(notice.unmatched && !notice.locked);
            assert_eq!(
                history.annotations().get("B").unwrap().fields["contents"],
                "survivor"
            );
            let save = history.begin_save(None);
            assert_eq!(save.plan.expected.len(), usize::from(edited));
            if edited {
                let note = &save.plan.expected[0];
                assert!(!note.deleted && note.identity.pdf_ref.is_none());
                assert_eq!(note.fields["contents"], "edited");
            }
        }
    }
}

#[test]
fn only_a_pdf_name_can_confirm_a_reused_object_after_an_outside_change() {
    for source in [RecoveryFile::Proven, RecoveryFile::Changed] {
        let changed_file = source == RecoveryFile::Changed;
        for generated in [false, true] {
            let mut history = DocumentHistory::default();
            let mut deletion = saved_note("original");
            deletion.deleted = true;
            deletion.revision += 1;
            history.recover(
                vec![deletion],
                HashMap::from([("n".into(), BTreeSet::from(["deleted".into()]))]),
            );
            let mut file = saved_note("original");
            if generated {
                file.fields.insert("generatedName".into(), true.into());
            }
            let notice = history
                .read(vec![file], false, None, &[], Some(source))
                .unwrap();
            assert_eq!(notice.unmatched, changed_file && generated);
            let save = history.begin_save(None);
            assert_eq!(save.plan.expected.is_empty(), changed_file && generated);
        }
    }
}

#[test]
fn comment_thread_undo_draft_cannot_adopt_a_namesake_with_different_replies() {
    for page in [0, 1] {
        let mut history = DocumentHistory::default();
        let mut draft = saved_note("same");
        draft.kind = Kind::TextMarkup;
        draft.identity.pdf_ref = None;
        draft.revision += 1;
        draft.fields.insert("recoveryData".into(), json!("aabb"));
        draft
            .fields
            .insert("replies".into(), json!([{"contents":"A"}]));
        let mut survivor = draft.clone();
        survivor.identity.pdf_ref = Some("7 0 R".into());
        survivor.page_index = page;
        survivor
            .fields
            .insert("replies".into(), json!([{"contents":"B"}]));
        history.recover(vec![draft], HashMap::new());
        history
            .read(vec![survivor], false, None, &[], Some(RecoveryFile::Proven))
            .unwrap();
        let save = history.begin_save(None);
        assert_eq!(save.plan.expected.len(), 1);
        let restored = &save.plan.expected[0];
        assert!(restored.identity.pdf_ref.is_none());
        assert_eq!(restored.fields["replies"][0]["contents"], "A");
    }
}
