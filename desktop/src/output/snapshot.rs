//! Freeze the edit plan and the exact reader grant together. No dialog, print consumer or
//! long-running conversion reads a mutable user pathname after the private copy is made.
use crate::{
    application::grant::Grant,
    engine::{ComponentGrant, Error},
    jobs::{self, Stop, scratch::OwnedScratch},
    pilot_edit::OutputEdits,
    store::{Store, fsio, lease::ReadLease, witness},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

#[cfg_attr(test, derive(Clone))]
pub struct Source {
    pub(crate) preview: Option<Arc<Snapshot>>,
    /// A protected original may have moved since unlock. A missing version is inconclusive.
    pub originals: Vec<crate::workspace::document::Original>,
    pub grant: Grant,
    pub destination: PathBuf,
    pub lease: Option<Arc<ReadLease>>,
    pub edits: Option<OutputEdits>,
    pub components: Option<Arc<[(ComponentGrant, String)]>>,
    pub total: u32,
    pub owner: u64,
    pub store: Store,
}

const PDF_INPUT: &str = "input.pdf";
pub(crate) struct Snapshot {
    copy: jobs::Output,
    pub(super) edited: bool,
    pub(super) inputs: Vec<PathBuf>,
    pub(super) components: Vec<String>,
}

pub(super) fn check(stop: &Stop) -> io::Result<()> {
    if stop.stopped() {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

/// A worker publishes only a completed snapshot. The dialog never waits for a copy.
#[derive(Clone, Default)]
pub struct PreviewSource(Arc<Freeze>);
#[derive(Default)]
struct Freeze {
    ready: std::sync::OnceLock<Arc<Snapshot>>,
    making: std::sync::Mutex<bool>,
    changed: std::sync::Condvar,
}

impl PreviewSource {
    pub fn hand_over(&mut self, source: &mut Source) {
        source.preview = std::mem::take(&mut self.0).ready.get().cloned();
    }

    pub fn read(&self, mut source: Source, stop: &Stop) -> Result<(Source, Arc<Snapshot>), Error> {
        if let Some(ready) = self.0.ready.get() {
            source.preview = Some(ready.clone());
            return source.layout_input(stop);
        }
        let preview = self.clone();
        let stop = stop.clone();
        source.read_for_print(move |source| preview.freeze(source, &stop))
    }

    fn freeze(&self, source: &Source, stop: &Stop) -> Result<Arc<Snapshot>, Error> {
        let state = &self.0;
        let mut making = state.making.lock().unwrap();
        while *making {
            crate::store::reach::still_wanted()?;
            check(stop)?;
            making = state
                .changed
                .wait_timeout(making, std::time::Duration::from_millis(25))
                .unwrap()
                .0;
        }
        if let Some(snapshot) = state.ready.get() {
            drop(making);
            source.recheck(stop)?;
            return Ok(snapshot.clone());
        }
        *making = true;
        drop(making);
        let result = source.snapshot(stop).and_then(|snapshot| {
            crate::store::reach::still_wanted()?;
            Ok(state.ready.get_or_init(|| Arc::new(snapshot)).clone())
        });
        *state.making.lock().unwrap() = false;
        state.changed.notify_all();
        result
    }
}

impl Snapshot {
    /// Probe the same frozen PDF, before any unsaved edits rewrite its signature fields.
    pub(super) fn signature_warning(&self, stop: &Stop) -> Result<bool, Error> {
        let signed =
            crate::pilot_edit::signed_or_inconclusive(&self.copy.path.join(PDF_INPUT), &|| {
                stop.stopped()
            });
        if stop.stopped() {
            return Err(Error::new("cancelled", "Job stopped"));
        }
        Ok(signed)
    }
}

impl Source {
    pub(super) fn approve(&self, path: &Path) -> io::Result<super::Destination> {
        let target = super::Destination::select(path, &self.protected(), self.store.root())?;
        target.check_originals(self)?;
        Ok(target)
    }

    pub(super) fn protected(&self) -> Vec<&Path> {
        let mut paths = vec![self.destination.as_path(), self.grant.path.as_path()];
        paths.extend(self.originals.iter().map(|own| own.path.as_path()));
        if let Some(components) = &self.components {
            paths.extend(
                components
                    .iter()
                    .map(|(component, _)| component.path.as_path()),
            );
        }
        paths
    }

    #[cfg(test)]
    pub(crate) fn snapshot_bytes_for_test(&self) -> Result<Vec<u8>, Error> {
        let snapshot = self.snapshot(&Stop::default())?;
        std::fs::read(&snapshot.inputs[0]).map_err(Into::into)
    }

    pub(super) fn layout_input(self, stop: &Stop) -> Result<(Self, Arc<Snapshot>), Error> {
        let stop = stop.clone();
        self.read_for_print(move |source| {
            if let Some(held) = &source.preview {
                source.recheck(&stop)?;
                return Ok(held.clone());
            }
            source.snapshot(&stop).map(Arc::new)
        })
    }

    fn check_component((component, expected): &(ComponentGrant, String)) -> Result<(), Error> {
        fsio::assert_no_symlink(&component.path)?;
        if witness::path_fact(&component.path)?.as_ref() != Some(expected) {
            return Err(Error::new("revision", "A DjVu component changed"));
        }
        Ok(())
    }

    fn recheck(&self, stop: &Stop) -> Result<(), Error> {
        check(stop)?;
        self.grant.recheck()?;
        for entry in self.components.as_deref().unwrap_or_default() {
            check(stop)?;
            Self::check_component(entry)?;
        }
        Ok(())
    }

    pub(super) fn snapshot(&self, stop: &Stop) -> Result<Snapshot, Error> {
        check(stop)?;
        self.grant.recheck()?;
        if let Some(lease) = &self.lease
            && lease.path != self.grant.path
        {
            return Err(Error::new("revision", "The working revision changed"));
        }
        let scratch = OwnedScratch::create(&jobs::Config::for_app()?.root)?;
        let main = scratch.path().join(if self.components.is_some() {
            "input.djvu"
        } else {
            PDF_INPUT
        });
        fsio::copy_working_checked(&self.grant.path, &main, &|| check(stop))?;
        self.grant.recheck()?;
        check(stop)?;
        let (edited, input) = match &self.edits {
            Some(edits) => edits.apply(&main, stop, None)?,
            None => (None, main),
        };
        let mut snapshot = Snapshot {
            edited: edited.is_some(),
            copy: jobs::Output::snapshot(scratch, edited),
            inputs: vec![input],
            components: Vec::new(),
        };
        if let Some(components) = &self.components {
            for (i, entry @ (component, _)) in components.iter().enumerate() {
                check(stop)?;
                Self::check_component(entry)?;
                let copy = snapshot.copy.path.join(format!("component-{i}"));
                fsio::copy_working_checked(&component.path, &copy, &|| check(stop))?;
                Self::check_component(entry)?;
                snapshot.inputs.push(copy);
                snapshot.components.push(component.name.clone());
            }
        }
        check(stop)?;
        Ok(snapshot)
    }
}
