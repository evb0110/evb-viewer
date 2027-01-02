//! The native parser limits inline FreeText recovery graphs across a document.
//! Keep the original object numbers for the rest, so Undo after Save can
//! restore the appearance from the bytes that supplied those objects.
use super::{Entity, Error, Kind, PageBox, PilotEdit, Scratch, Slot, store};
use crate::history::semantic::{PageRounding, Snapshot};
use serde_json::{Value, json};
use std::{collections::HashMap, fs::File, path::PathBuf};

pub(super) struct Originals {
    labels: HashMap<String, (String, Snapshot)>,
    working: Option<store::lease::ReadLease>,
}

impl PilotEdit {
    pub(super) fn remember_labels(&self, entities: &[Entity]) {
        let labels = entities
            .iter()
            .filter(|e| {
                e.kind == Kind::TextBox
                    && !e.fields.contains_key("recoveryData")
                    && e.fields.get("readOnly") != Some(&Value::Bool(true))
            })
            .filter_map(|e| {
                Some((
                    e.identity.id.clone(),
                    (e.identity.pdf_ref.clone()?, Snapshot::from_entity(e)),
                ))
            })
            .collect::<HashMap<_, _>>();
        if !labels.is_empty() {
            self.document.originals.get_or_init(|| Originals {
                labels,
                working: self.working(),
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
        budget: Option<&mut u64>,
    ) -> Result<Option<PathBuf>, Error> {
        let originals = self.originals.get();
        let mut restore = false;
        for (request, entity) in boxes {
            let rounding = page(entity.page_index).map(PageRounding::for_page);
            if history.annotations().holds_label_paint(entity, rounding) {
                let fields = request.as_object_mut().unwrap();
                fields.remove("originalAppearance");
            } else if let Some((object, original)) =
                originals.and_then(|o| o.labels.get(&entity.identity.id))
                && request.get("originalAppearance").is_none()
                && original.matches_entity_within(entity, rounding)
            {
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
        if let Some(left) = budget {
            use std::io::Read;
            let len = file.metadata()?.len();
            *left = left
                .checked_sub(len)
                .ok_or_else(|| Error::new("deferred", "Private copy exceeds scan budget"))?;
            if std::io::copy(&mut (&mut *file).take(len), &mut File::create_new(&path)?)? != len {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
            }
        } else {
            std::io::copy(&mut *file, &mut File::create_new(&path)?)?;
        }
        Ok(Some(path))
    }
}
