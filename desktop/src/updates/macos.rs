use super::*;
use std::sync::{Mutex, MutexGuard, PoisonError};

use evb_updater::macos::{
    self, HandoffManifest, HelperHandle, Image, Journal, MacVerifier, Placed, Recovery,
};

pub(super) struct Mac {
    pub(super) dir: PathBuf,
    /// The user's own copy, which takes the update instead of the running app.
    pub(super) own_copy: Option<PathBuf>,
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
        Recovery::HelperRunning => Some(PreviousHandoff::Finalizing),
        Recovery::Obstructed(detail) => Some(PreviousHandoff::Unsettled(detail)),
        Recovery::Pending { .. } => Some(PreviousHandoff::Unsettled(
            "the installed app could not be confirmed; the previous copy was kept".into(),
        )),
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
        own_copy: None,
        verifier: MacVerifier::new(bundle.to_owned()),
        settled: Mutex::default(),
    }))
}

// An abandoned ready message (cancel, marker failure, closed UI) must also
// release the helper's staging lock and reap the waiting child. The copy that
// was made for the update is dropped after that.
struct Waiting {
    helper: Option<HelperHandle>,
    placed: Option<Placed>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if let Some(helper) = self.helper.take() {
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
        let target = self.own_copy.as_deref();
        macos::obstacle(target.unwrap_or(self.verifier.installed()), &self.dir)
    }

    fn for_this_user(&self) -> Option<Arc<dyn Installer>> {
        if self.own_copy.is_some() {
            return None;
        }
        let copy = macos::own_copy(self.verifier.installed())?;
        Some(Arc::new(Self {
            dir: macos::staging_dir(&copy).ok()?,
            own_copy: Some(copy),
            verifier: self.verifier.clone(),
            settled: Mutex::default(),
        }))
    }

    fn folder(&self) -> Option<PathBuf> {
        Some(self.verifier.installed().parent()?.to_owned())
    }

    fn with_administrator(&self) -> Option<Arc<dyn Installer>> {
        Some(Arc::new(ByHand(Image::of(self.verifier.installed())?)))
    }

    fn has_own_copy(&self) -> bool {
        macos::own_copy(self.verifier.installed()).is_some_and(|copy| copy.exists())
    }

    fn newer_copy(&self) -> Option<Native> {
        macos::newer_copy(self.verifier.installed()).unwrap_or_else(|error| {
            log::warn!("the newer copy of this user is not used: {error}");
            None
        })
    }

    fn did_not_start(&self, copy: &Path) -> bool {
        macos::staging_dir(copy)
            .is_ok_and(|staging| macos::start_is_awaited(copy, &staging) == Ok(true))
    }

    /// Both copies share the profile, so the other one starts after the quit.
    fn start(&self, app: &Path, tag: &ReleaseTag) -> Release {
        let (app, running) = (app.to_owned(), self.verifier.installed().to_owned());
        let tag = tag.clone();
        Box::new(move || {
            macos::open_copy(&app, &running, &tag)
                .map_err(|error| Blocked::new(Problem::DidNotStart, error.to_string()))
        })
    }

    fn running(&self) -> bool {
        super::lock_held(&self.dir.join(macos::LOCK_FILE))
    }

    fn read(&self, running: &ReleaseTag) -> Result<Settled, String> {
        let bundle = self.verifier.installed();
        let image = macos::recover_image(bundle, running).map(|why| (Problem::NotOpened, why));
        let copy = macos::copy_not_opened(bundle).map(|why| (Problem::DidNotStart, why));
        let mut settled = self.settled();
        // A bundle or a file that cannot be read now may be readable later.
        let previous = macos::recover(&self.dir).map_or_else(
            |e| Some(PreviousHandoff::Unsettled(e.to_string())),
            previous,
        );
        *settled = !previous.as_ref().is_some_and(PreviousHandoff::is_open);
        // The app that opened this copy waits for its first page.
        let awaited = || {
            macos::start_is_awaited(bundle, &self.dir).unwrap_or_else(|error| {
                log::warn!("asked again later: {error}");
                true
            })
        };
        if *settled && awaited() {
            *settled = false;
            return Ok(Settled::kept(PreviousHandoff::Finalizing, None));
        }
        // The person asked for either after whatever else is settled here.
        if *settled && let Some((problem, why)) = copy.or(image) {
            return Ok(Settled::kept(
                PreviousHandoff::NotOpened(problem, why),
                None,
            ));
        }
        let attempted = Journal::load(&self.dir)
            .ok()
            .flatten()
            .and_then(|journal| ReleaseTag::parse_version(&journal.new_version));
        let told = matches!(previous, Some(PreviousHandoff::Mac(_)));
        // It is in place whatever became of that update, or a newer one came
        // another way since.
        let previous = previous.filter(|previous| {
            previous.problem().is_none()
                || previous.is_open()
                || attempted.as_ref().is_none_or(|version| version > running)
        });
        Ok(Settled {
            previous,
            attempted,
            told,
        })
    }

    fn acknowledge(&self) -> Result<(), String> {
        macos::forget(&self.dir).map_err(|error| error.to_string())
    }

    fn report(&self, running: &ReleaseTag) -> Result<(), String> {
        let bundle = self.verifier.installed();
        macos::report_copy_started(bundle, &self.dir)
            .and_then(|()| macos::report_launch(&self.dir, bundle, running.version()))
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn confirm(&self, running: &ReleaseTag) -> Result<Option<PreviousHandoff>, String> {
        let mut settled = self.settled();
        if *settled {
            return Ok(None);
        }
        let bundle = self.verifier.installed();
        let previous = macos::report_copy_started(bundle, &self.dir)
            .and_then(|()| macos::acknowledge_launch(&self.dir, bundle, running.version()))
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
        let running = self.verifier.installed();
        let placed = self
            .own_copy
            .as_deref()
            .map(|copy| macos::place_copy(running, copy, &self.dir))
            .transpose()?
            .flatten();
        let target = self.own_copy.as_deref().unwrap_or(running);
        let manifest = HandoffManifest::new(
            target.to_owned(),
            stage.tag().version().to_owned(),
            request,
            self.own_copy.as_ref().map(|_| std::process::id()),
        );
        macos::prepare_helper(&self.dir, &manifest, &self.verifier, policy)?;
        // The helper takes the selector lock and independently rechecks.
        drop(stage);
        let mut waiting = Waiting {
            helper: None,
            placed,
        };
        let helper = waiting.helper.insert(macos::spawn_helper(&self.dir)?);
        let ready = helper.wait_ready(&|| !attempt.cancelled())?;
        if ready != manifest.version {
            return Err("helper prepared a different release".into());
        }
        let background = attempt.ticket.automatic.unwrap_or(false);
        Ok(Box::new(move || {
            let mut helper = waiting.helper.take().expect("one handoff decision");
            helper.commit(background)?;
            if let Some(placed) = waiting.placed.take() {
                placed.keep();
            }
            Ok(())
        }))
    }
}

/// Opens the verified release after the quit, for a person to install. Its end
/// is seen only when the new version starts.
struct ByHand(Image);

impl Installer for ByHand {
    fn dir(&self) -> &Path {
        self.0.staging()
    }

    fn verifier(&self) -> &dyn PublisherVerifier {
        &self.0
    }

    fn running(&self) -> bool {
        false
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        _: CheckRequest<'_>,
        _: &PublisherPolicy,
        _: &Attempt,
    ) -> Result<Release, Blocked> {
        self.0.open(stage)
    }
}
