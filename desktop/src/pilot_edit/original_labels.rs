//! The native parser limits inline FreeText recovery graphs across a document.
//! Keep the original object numbers for the rest, so Undo after Save can
//! restore the appearance from the bytes that supplied those objects.
use super::{Entity, Error, Kind, PilotEdit, Scratch, Slot, engine, store};
use serde_json::{Value, json};
use std::{collections::HashMap, fs::File, io::Seek, path::PathBuf};

pub(super) struct Originals {
    labels: HashMap<String, (String, String)>,
    revision: String,
    working: Option<store::lease::ReadLease>,
}

impl PilotEdit {
    pub(super) fn remember_labels(&self, entities: &[Entity], revision: &str) {
        let labels = entities.iter()
            .filter(|e| e.kind == Kind::TextBox
                && !e.fields.contains_key("recoveryData")
                && e.fields.get("readOnly") != Some(&Value::Bool(true)))
            .filter_map(|e| Some((e.identity.id.clone(), (e.identity.pdf_ref.clone()?, e.fingerprint()))))
            .collect::<HashMap<_, _>>();
        if !labels.is_empty() {
            self.document.originals.get_or_init(|| Originals {
                labels,
                revision: revision.to_owned(),
                working: self.working(),
            });
        }
    }
}

impl Slot {
    /// Only a return to the imported values requests the original appearance.
    /// Patching the text or style must keep the newly generated appearance.
    pub(super) fn restore_labels(
        &self,
        payload: &mut Value,
        written: &[Entity],
        scratch: &Scratch,
    ) -> Result<Option<PathBuf>, Error> {
        let (Some(originals), Some(boxes)) = (self.originals.get(), payload.get_mut("textBoxes").and_then(Value::as_array_mut)) else {
            return Ok(None);
        };
        let mut restore = false;
        for (request, entity) in boxes.iter_mut().zip(written.iter().filter(|e| e.kind == Kind::TextBox)) {
            if let Some((object, fingerprint)) = originals.labels.get(&entity.identity.id)
                && *fingerprint == entity.fingerprint()
            {
                request["originalAppearance"] = json!({"sourceAnnotationId": object});
                restore = true;
            }
        }
        if !restore {
            return Ok(None);
        }
        if let Some(lease) = &originals.working {
            return Ok(Some(lease.path.clone()));
        }
        // Save may have replaced the original path. The handle still refers
        // to the file we opened. Only materialize it for this restoration.
        let changed = || Error::new("revision", "The source changed. Your edits are still open.");
        let mut file = self.opened.as_ref().ok_or_else(changed)?.lock().unwrap();
        if engine::handle_revision(&file)? != originals.revision {
            return Err(changed());
        }
        let path = scratch.path().join("original-labels.pdf");
        file.rewind()?;
        std::io::copy(&mut *file, &mut File::create_new(&path)?)?;
        Ok(Some(path))
    }
}
