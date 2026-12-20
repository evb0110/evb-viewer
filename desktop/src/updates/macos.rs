use super::*;
use evb_updater::macos::{
    self, HandoffChannel, HandoffManifest, HelperHandle, MacVerifier, Recovery,
};

pub(super) struct Mac {
    pub(super) dir: PathBuf,
    pub(super) verifier: MacVerifier,
}

pub(super) fn for_this_process() -> Result<Arc<dyn Installer>, String> {
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|e| e.to_string())?;
    let bundle = exe
        .parent()
        .filter(|p| p.ends_with("Contents/MacOS"))
        .and_then(|p| p.ancestors().nth(2))
        .filter(|p| p.extension().is_some_and(|ext| ext == "app"))
        .ok_or("not running in an application bundle")?;
    Ok(Arc::new(Mac {
        dir: macos::staging_dir(bundle).map_err(|e| e.to_string())?,
        verifier: MacVerifier::new(bundle.to_owned()),
    }))
}

// An abandoned ready message (cancel, marker failure, closed UI) must also
// release the helper's staging lock and reap the waiting child.
struct Waiting(Option<HelperHandle>);

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(helper) = self.0.take() {
            let _ = helper.cancel();
        }
    }
}

impl Installer for Mac {
    fn dir(&self) -> &Path {
        &self.dir
    }

    fn verifier(&self) -> &dyn PublisherVerifier {
        &self.verifier
    }

    fn running(&self) -> bool {
        super::lock_held(&self.dir.join(macos::LOCK_FILE))
            || macos::shipit_install_running("com.evb.viewer").unwrap_or(true)
    }

    fn recover(&self, running: &ReleaseTag) -> Result<Option<PreviousHandoff>, String> {
        let recovery =
            macos::acknowledge_launch(&self.dir, self.verifier.installed(), running.version())
                .map_err(|e| e.to_string())?;
        match recovery {
            Recovery::Idle => Ok(None),
            Recovery::Resolved(outcome) => Ok(Some(PreviousHandoff::Mac(outcome))),
            // The helper can still be finalizing the acknowledged swap. Never
            // discard the backup or restage over an unresolved transaction.
            Recovery::HelperRunning | Recovery::Pending { .. } => {
                Ok(Some(PreviousHandoff::Finalizing))
            }
        }
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        policy: &PublisherPolicy,
    ) -> Result<Release, String> {
        let manifest = HandoffManifest {
            schema: macos::HANDOFF_SCHEMA,
            target: self.verifier.installed().to_owned(),
            version: stage.tag().version().to_owned(),
            channel: match request.channel {
                Channel::Stable => HandoffChannel::Stable,
                Channel::Nightly => HandoffChannel::Nightly,
            },
            cohort: request.cohort.map(str::to_owned),
        };
        macos::prepare_helper(&self.dir, &manifest, &self.verifier, policy)
            .map_err(|e| e.to_string())?;
        // The helper takes the selector lock and independently rechecks.
        drop(stage);
        let mut helper = macos::spawn_helper(&self.dir).map_err(|e| e.to_string())?;
        let ready = helper.wait_ready().map_err(|e| e.to_string())?;
        let mut waiting = Waiting(Some(helper));
        if ready != manifest.version {
            return Err("helper prepared a different release".into());
        }
        Ok(Box::new(move || {
            let mut helper = waiting.0.take().expect("one handoff decision");
            helper.commit().map_err(|e| e.to_string())
        }))
    }
}
