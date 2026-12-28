//! Match original FreeText paint to the opened values, including placement.
//! Only labels without inline paint need the retained file.
use super::{Entity, Error, Kind, PageBox, PilotEdit, Scratch, Slot, store};
use crate::history::semantic::{PageRounding, Snapshot};
use serde_json::{Value, json};
use std::{collections::HashMap, fs::File, path::PathBuf};

pub(super) struct Originals {
    labels: HashMap<String, (Option<String>, Snapshot)>,
    working: Option<store::lease::ReadLease>,
}

impl PilotEdit {
    pub(super) fn remember_labels(&self, entities: &[Entity]) {
        let labels = entities
            .iter()
            .filter(|e| {
                e.kind == Kind::TextBox && e.fields.get("readOnly") != Some(&Value::Bool(true))
            })
            .filter_map(|e| {
                let object = e.identity.pdf_ref.clone()?;
                let object = (!e.fields.contains_key("recoveryData")).then_some(object);
                Some((e.identity.id.clone(), (object, Snapshot::from_entity(e))))
            })
            .collect::<HashMap<_, _>>();
        if !labels.is_empty() {
            self.document.originals.get_or_init(|| Originals {
                working: if labels.values().any(|(id, _)| id.is_some()) {
                    self.working()
                } else {
                    None
                },
                labels,
            });
        }
    }
}

impl Slot {
    /// Only Undo to different paint needs the original file. A live translation
    /// uses the annotation already in the working bytes.
    pub(super) fn restore_labels<'a>(
        &self,
        history: &super::DocumentHistory,
        boxes: impl IntoIterator<Item = (&'a mut Value, &'a Entity)>,
        page: impl Fn(u32) -> Option<PageBox>,
        scratch: &Scratch,
    ) -> Result<Option<PathBuf>, Error> {
        let originals = self.originals.get();
        let mut restore = false;
        for (request, entity) in boxes {
            let rounding = page(entity.page_index).map(PageRounding::for_page);
            let original = originals.and_then(|o| o.labels.get(&entity.identity.id));
            if history.annotations().holds_label_paint(entity, rounding)
                || original
                    .is_some_and(|(_, opened)| !opened.matches_entity_within(entity, rounding))
            {
                request
                    .as_object_mut()
                    .unwrap()
                    .remove("originalAppearance");
            } else if let Some((Some(object), _)) = original {
                request["originalAppearance"] = json!({"sourceAnnotationId": object});
                restore = true;
            }
        }
        if !restore {
            return Ok(None);
        }
        if let Some(lease) = originals.and_then(|o| o.working.as_ref()) {
            return Ok(Some(lease.path.clone()));
        }
        // Save may have replaced the original path. The handle still refers
        // to the file we opened. Only materialize it for this restoration.
        let mut file = self.opened_bytes()?;
        let path = scratch.path().join("original-labels.pdf");
        std::io::copy(&mut *file, &mut File::create_new(&path)?)?;
        Ok(Some(path))
    }
}
