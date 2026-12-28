//! Freeze the edit plan and the exact reader grant together. No dialog, print consumer or
//! long-running conversion reads a mutable user pathname after the private copy is made.
use crate::{
    application::grant::Grant,
    engine::{self, ComponentGrant, Error},
    jobs::{self, Stop, scratch::OwnedScratch},
    pilot_edit::OutputEdits,
    store::{Store, fsio, lease::ReadLease, witness},
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct Source {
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
    _copy: OwnedScratch,
    pub(super) edited: Option<engine::Scratch>,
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

/// The dialog owns one frozen revision. Only background readers take this lock.
#[derive(Clone, Default)]
pub struct PreviewSource(Arc<std::sync::Mutex<Option<Arc<Snapshot>>>>);

impl PreviewSource {
    pub fn read(&self, source: &Source, stop: &Stop) -> Result<Arc<Snapshot>, Error> {
        let mut held = self.0.lock().unwrap();
        check(stop)?;
        if let Some(snapshot) = &*held {
            source.grant.recheck()?;
            return Ok(snapshot.clone());
        }
        let snapshot = Arc::new(source.snapshot(stop)?);
        *held = Some(snapshot.clone());
        Ok(snapshot)
    }
}

impl Snapshot {
    /// Probe the same frozen PDF, before any unsaved edits rewrite its signature fields.
    pub(super) fn signature_warning(&self, stop: &Stop) -> Result<bool, Error> {
        let signed =
            crate::pilot_edit::signed_or_inconclusive(&self._copy.path().join(PDF_INPUT), &|| {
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
        fsio::copy_new_working(&self.grant.path, &main)?;
        self.grant.recheck()?;
        check(stop)?;
        let (edited, input) = match &self.edits {
            Some(edits) => edits.apply(&main, stop)?,
            None => (None, main),
        };
        let mut snapshot = Snapshot {
            _copy: scratch,
            edited,
            inputs: vec![input],
            components: Vec::new(),
        };
        if let Some(components) = &self.components {
            for (i, (component, expected)) in components.iter().enumerate() {
                check(stop)?;
                let path = &component.path;
                fsio::assert_no_symlink(path)?;
                if witness::path_fact(path)?.as_ref() != Some(expected) {
                    return Err(Error::new("revision", "A DjVu component changed"));
                }
                let copy = snapshot._copy.path().join(format!("component-{i}"));
                fsio::copy_new_working(path, &copy)?;
                if witness::path_fact(path)?.as_ref() != Some(expected) {
                    return Err(Error::new("revision", "A DjVu component changed"));
                }
                snapshot.inputs.push(copy);
                snapshot.components.push(component.name.clone());
            }
        }
        check(stop)?;
        Ok(snapshot)
    }
}
