use super::*;
use std::sync::{Mutex, MutexGuard, PoisonError};

use evb_updater::macos::{
    self, HandoffChannel, HandoffManifest, HelperHandle, Journal, MacVerifier, Recovery,
};

pub(super) struct Mac {
    pub(super) dir: PathBuf,
    pub(super) verifier: MacVerifier,
    /// Whether the earlier handoff is settled. A late `confirm` must not
    /// discard what was downloaded since.
    pub(super) settled: Mutex<bool>,
}

impl Mac {
    fn settled(&self) -> MutexGuard<'_, bool> {
        self.settled.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn previous(recovery: Recovery) -> Option<PreviousHandoff> {
    match recovery {
        Recovery::Idle => None,
        Recovery::Resolved(outcome) => Some(PreviousHandoff::Mac(outcome)),
        // Never discard the backup or restage over an unresolved transaction.
        Recovery::HelperRunning | Recovery::Pending { .. } => Some(PreviousHandoff::Finalizing),
    }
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
        settled: Mutex::default(),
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

    fn obstacle(&self, _: &ReleaseTag) -> Option<Blocked> {
        macos::obstacle(self.verifier.installed(), &self.dir)
    }

    fn running(&self) -> bool {
        super::lock_held(&self.dir.join(macos::LOCK_FILE))
    }

    fn recover(&self, running: &ReleaseTag) -> Result<Option<Receipt>, String> {
        let mut settled = self.settled();
        // A bundle or a file that cannot be read now may be readable later.
        let previous = macos::recover(&self.dir).map_or_else(
            |e| Some(PreviousHandoff::Unsettled(e.to_string())),
            previous,
        );
        *settled = !previous.as_ref().is_some_and(PreviousHandoff::is_open);
        let attempted = Journal::load(&self.dir)
            .ok()
            .flatten()
            .and_then(|journal| ReleaseTag::parse_version(&journal.new_version));
        // Told once, as on the other systems.
        if matches!(previous, Some(PreviousHandoff::Mac(_)))
            && let Err(error) = macos::forget(&self.dir)
        {
            log::warn!("the last update will be reported again: {error}");
        }
        // It is in place whatever became of that update, or a newer one came
        // another way since.
        let previous = previous.filter(|previous| {
            previous.problem().is_none()
                || previous.is_open()
                || attempted.as_ref().is_none_or(|version| version > running)
        });
        Ok(previous.map(|previous| (previous, attempted)))
    }

    fn report(&self, running: &ReleaseTag) -> Result<(), String> {
        macos::report_launch(&self.dir, self.verifier.installed(), running.version())
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn confirm(&self, running: &ReleaseTag) -> Result<Option<PreviousHandoff>, String> {
        let mut settled = self.settled();
        if *settled {
            return Ok(None);
        }
        let previous =
            macos::acknowledge_launch(&self.dir, self.verifier.installed(), running.version())
                .map(previous)
                .map_err(|e| e.to_string())?;
        if matches!(previous, Some(PreviousHandoff::Mac(_))) {
            let _ = Updater::discard(&self.dir);
        }
        *settled = !previous.as_ref().is_some_and(PreviousHandoff::is_open);
        Ok(previous)
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        policy: &PublisherPolicy,
        attempt: &Attempt,
    ) -> Result<Release, Blocked> {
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
        macos::prepare_helper(&self.dir, &manifest, &self.verifier, policy)?;
        // The helper takes the selector lock and independently rechecks.
        drop(stage);
        let mut helper = macos::spawn_helper(&self.dir)?;
        let ready = helper.wait_ready(&|| !attempt.cancelled())?;
        let mut waiting = Waiting(Some(helper));
        if ready != manifest.version {
            return Err("helper prepared a different release".into());
        }
        Ok(Box::new(move || {
            let mut helper = waiting.0.take().expect("one handoff decision");
            Ok(helper.commit()?)
        }))
    }
}
