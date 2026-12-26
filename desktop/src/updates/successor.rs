//! EVB Viewer as an update of EVB Viewer Next. It installs beside Next while
//! Next still runs, so until its first start nothing about Next has changed.
//! Next quits only once that EVB Viewer has claimed its own profile. It cannot
//! wait for a page: EVB Viewer first takes over Next's work, which needs Next's
//! profile to itself. On macOS the update helper watches from then on.
use super::*;
use evb_updater::successor::{Open, Place};
use std::fs;
use std::time::{Duration, Instant};

/// How long EVB Viewer has to start. The first start of a new app can wait for
/// the system to check it.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(super) const PATIENCE: Duration = Duration::from_secs(60);

/// EVB Viewer keeps a receipt of every profile of Next that it has taken over.
pub(super) fn has_receipt(target: &Path) -> bool {
    fs::read_dir(target.join("native-migration")).is_ok_and(|mut entries| {
        entries.any(|entry| {
            entry.is_ok_and(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                name.starts_with("next-") && name.ends_with(".json")
            })
        })
    })
}

pub(super) struct Successor {
    pub(super) place: Arc<dyn Place>,
    pub(super) profile: PathBuf,
    /// EVB Viewer's profile.
    pub(super) target: PathBuf,
    pub(super) patience: Duration,
}

impl Successor {
    /// EVB Viewer writes a new id here with every start, after it has taken the
    /// lock on its profile (`application::Instance::claim`).
    fn claimant(&self) -> Option<String> {
        fs::read_to_string(self.target.join("native-instance")).ok()
    }

    fn holds_its_profile(&self) -> bool {
        lock_held(&self.target.join("native-instance.lock"))
    }

    /// Whether another claim than `before` is there and stays for a moment. The
    /// lock is only tried once the new id is there: a try before that could turn
    /// away the very app this waits for.
    fn comes_alive(&self, before: Option<&str>) -> bool {
        let alive =
            || self.claimant().is_some_and(|id| Some(&*id) != before) && self.holds_its_profile();
        let start = Instant::now();
        while start.elapsed() < self.patience {
            if alive() {
                std::thread::sleep(self.patience / 60);
                if alive() {
                    return true;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// Runs while Next accepts no changes, away from its windows.
    fn hand_over(&self, open: Open) -> Result<Release, Blocked> {
        let handover = self.profile.join(HANDOVER_FILE);
        let before = self.claimant();
        fs::write(&handover, "{}").map_err(|error| error.to_string())?;
        let started = open().and_then(|()| {
            if self.comes_alive(before.as_deref()) {
                Ok(())
            } else {
                Err(Blocked::new(
                    Problem::DidNotStart,
                    format!(
                        "EVB Viewer did not start within {} seconds",
                        self.patience.as_secs()
                    ),
                ))
            }
        });
        if let Err(blocked) = started {
            let _ = fs::remove_file(&handover);
            return Err(blocked);
        }
        Ok(Box::new(|| Ok(())))
    }
}

/// Opens the verified release after the quit, for a person to install. Its end
/// is seen only when the new version starts.
pub(super) struct ByHand(pub(super) Arc<dyn Place>);

impl Installer for ByHand {
    fn dir(&self) -> &Path {
        self.0.staging()
    }

    fn verifier(&self) -> &dyn PublisherVerifier {
        &*self.0
    }

    fn running(&self) -> bool {
        false
    }

    fn recover(&self, _: &ReleaseTag) -> Result<Option<Receipt>, String> {
        Ok(None)
    }

    fn occupied(&self) -> Result<bool, String> {
        self.0.occupied()
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        policy: &PublisherPolicy,
        attempt: &Attempt,
    ) -> Result<Release, Blocked> {
        self.0.install(
            stage,
            request.cohort,
            policy,
            &|| attempt.proceed(),
            &|| attempt.cancelled(),
        )
    }
}

impl Installer for Successor {
    fn dir(&self) -> &Path {
        self.place.staging()
    }

    fn verifier(&self) -> &dyn PublisherVerifier {
        &*self.place
    }

    fn obstacle(&self, tag: &ReleaseTag) -> Option<Blocked> {
        if self.ready_made(tag).is_some() {
            return None;
        }
        self.place.obstacle()
    }

    fn for_this_user(&self) -> Option<Arc<dyn Installer>> {
        Some(Arc::new(Self {
            place: self.place.for_this_user()?,
            profile: self.profile.clone(),
            target: self.target.clone(),
            patience: self.patience,
        }))
    }

    fn folder(&self) -> Option<PathBuf> {
        self.place.folder().map(Path::to_owned)
    }

    fn with_administrator(&self) -> Option<Arc<dyn Installer>> {
        Some(Arc::new(ByHand(self.place.with_administrator()?)))
    }

    fn running(&self) -> bool {
        false
    }

    fn kept(&self) -> Result<Option<PathBuf>, String> {
        self.place.kept()
    }

    fn recover(&self, _: &ReleaseTag) -> Result<Option<Receipt>, String> {
        Ok((!self.place.recover()?).then_some((PreviousHandoff::Finalizing, None)))
    }

    fn prepare(
        &self,
        stage: VerifiedStage,
        request: CheckRequest<'_>,
        policy: &PublisherPolicy,
        attempt: &Attempt,
    ) -> Result<Release, Blocked> {
        // It can have been updated since the check.
        if let Some(native) = self.ready_made(stage.tag())
            && native.version.as_ref() != Some(stage.tag())
        {
            return Err(Blocked::new(
                Problem::Changed,
                "a newer EVB Viewer is installed already",
            ));
        }
        let open = self.place.install(
            stage,
            request.cohort,
            policy,
            &|| attempt.proceed(),
            &|| attempt.cancelled(),
        )?;
        self.hand_over(open)
    }

    fn ready_made(&self, tag: &ReleaseTag) -> Option<Native> {
        self.place.native().filter(|native| {
            native
                .version
                .as_ref()
                .is_some_and(|version| version >= tag)
        })
    }

    fn start(&self, app: &Path, attempt: &Attempt) -> Result<Release, Blocked> {
        if !attempt.proceed() {
            return Err("the move was cancelled".into());
        }
        let (place, app) = (self.place.clone(), app.to_owned());
        self.hand_over(Box::new(move || {
            place
                .launch(&app)
                .map_err(|reason| Blocked::new(Problem::DidNotStart, reason))
        }))
    }

    /// An EVB Viewer that holds its profile would only bring its own window up.
    fn occupied(&self) -> Result<bool, String> {
        Ok(self.place.occupied()? || (self.claimant().is_some() && self.holds_its_profile()))
    }

    #[cfg(windows)]
    fn has_several_windows(&self) -> bool {
        evb_updater::successor::has_several_windows().unwrap_or(false)
    }

    #[cfg(windows)]
    fn ask_to_close(&self) -> Result<(), String> {
        evb_updater::successor::ask_to_close()
    }

    #[cfg(target_os = "macos")]
    fn ask_to_close(&self) -> Result<(), String> {
        use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication};
        use objc2_foundation::NSString;

        let id = NSString::from_str(Identity::Stable.bundle_id());
        for app in NSRunningApplication::runningApplicationsWithBundleIdentifier(&id) {
            // In front, where its questions are seen. Then the same request as its Quit
            // command, which the app may refuse.
            app.activateWithOptions(NSApplicationActivationOptions::empty());
            if !app.terminate() {
                return Err("macOS did not pass the request to quit on".into());
            }
        }
        Ok(())
    }

    fn took_over(&self) -> bool {
        has_receipt(&self.target)
    }
}
