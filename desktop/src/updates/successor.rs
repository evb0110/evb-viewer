//! EVB Viewer as an update of EVB Viewer Next. It installs beside Next while
//! Next still runs, so until its first start nothing about Next has changed.
use super::*;
use evb_updater::successor::Place;
use std::fs;

pub(super) struct Successor {
    pub(super) place: Arc<dyn Place>,
    pub(super) profile: PathBuf,
}

impl Successor {
    fn release(&self, app: PathBuf) -> Release {
        let (place, handover) = (self.place.clone(), self.profile.join(HANDOVER_FILE));
        Box::new(move || {
            fs::write(&handover, "{}").map_err(|error| error.to_string())?;
            place.launch(&app).inspect_err(|_| {
                let _ = fs::remove_file(&handover);
            })
        })
    }
}

impl Installer for Successor {
    fn dir(&self) -> &Path {
        self.place.staging()
    }

    fn verifier(&self) -> &dyn PublisherVerifier {
        &*self.place
    }

    fn running(&self) -> bool {
        false
    }

    fn recover(&self, _: &ReleaseTag) -> Result<Option<PreviousHandoff>, String> {
        Ok(None)
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        _: CheckRequest<'_>,
        policy: &PublisherPolicy,
    ) -> Result<Release, String> {
        let app = self.place.install(&stage, policy)?;
        Ok(self.release(app))
    }

    fn ready_made(&self) -> Option<Release> {
        self.place.native().map(|app| self.release(app))
    }

    fn occupied(&self) -> Result<bool, String> {
        self.place.occupied()
    }
}
