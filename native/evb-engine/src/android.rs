//! EngineService serializes starts in the dedicated Android process. Cancel
//! and a thermal limit are the only operations allowed from the binder thread.
use crate::{run, Control, Event};
#[cfg(target_os = "android")]
use jni::{
    objects::{JObject, JString, JValue},
    sys::{jint, jlong, jstring},
    JNIEnv,
};
use std::sync::{Arc, Mutex};
#[cfg(target_os = "android")]
use std::{cell::RefCell, ptr, sync::LazyLock};

#[derive(Default)]
struct AttemptState {
    cancelled_through: u64,
    active: Option<(u64, Arc<Control>)>,
    concurrency: usize,
}

#[derive(Default)]
struct AttemptControl {
    state: Mutex<AttemptState>,
}

struct ActiveAttempt<'a> {
    owner: &'a AttemptControl,
    attempt: u64,
    control: Arc<Control>,
}

impl Drop for ActiveAttempt<'_> {
    fn drop(&mut self) {
        let mut state = self.owner.state.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(state.active, Some((id, _)) if id == self.attempt) {
            state.active = None;
        }
    }
}

impl AttemptControl {
    fn enter(&self, attempt: u64) -> Option<ActiveAttempt<'_>> {
        if attempt == 0 {
            return None;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if attempt <= state.cancelled_through {
            return None;
        }
        let control = Arc::new(Control::default());
        control.set_concurrency(state.concurrency);
        state.active = Some((attempt, Arc::clone(&control)));
        Some(ActiveAttempt {
            owner: self,
            attempt,
            control,
        })
    }

    fn cancel(&self, attempt: u64) {
        if attempt == 0 {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if attempt > state.cancelled_through {
            state.cancelled_through = attempt;
        }
        if let Some((active, control)) = &state.active {
            if *active <= attempt {
                control.cancel();
            }
        }
    }

    fn set_concurrency(&self, limit: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.concurrency = limit;
        if let Some((_, control)) = &state.active {
            control.set_concurrency(limit);
        }
    }

    fn run_attempt(&self, attempt: u64, json: &[u8], notify: impl Fn(&Control, u32, u32)) -> Event {
        let Some(active) = self.enter(attempt) else {
            return Event::Error {
                code: "cancelled".into(),
                message: "Document processing cancelled".into(),
            };
        };
        let control = &active.control;
        run(json, control, &|completed, total| {
            notify(control, completed, total);
        })
    }
}

#[cfg(target_os = "android")]
static CONTROL: LazyLock<AttemptControl> = LazyLock::new(AttemptControl::default);

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_evbviewer_app_engine_NativeEngine_start(
    mut env: JNIEnv,
    instance: JObject,
    attempt: jlong,
    request: JString,
) -> jstring {
    let Ok(json) = env.get_string(&request).map(String::from) else {
        return ptr::null_mut();
    };
    let attempt = u64::try_from(attempt).unwrap_or(0);
    let env = RefCell::new(env);
    let event = CONTROL.run_attempt(attempt, json.as_bytes(), |control, completed, total| {
        if env
            .borrow_mut()
            .call_method(
                &instance,
                "progress",
                "(II)V",
                &[JValue::Int(completed as jint), JValue::Int(total as jint)],
            )
            .is_err()
        {
            control.cancel();
        }
    });
    let mut env = env.into_inner();
    if env.exception_check().unwrap_or(true) {
        return ptr::null_mut();
    }
    match serde_json::to_string(&event) {
        Ok(json) => env
            .new_string(json)
            .map_or(ptr::null_mut(), JString::into_raw),
        Err(error) => {
            let _ = env.throw_new("java/lang/IllegalStateException", error.to_string());
            ptr::null_mut()
        }
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_evbviewer_app_engine_NativeEngine_cancel(
    _: JNIEnv,
    _: JObject,
    attempt: jlong,
) {
    if let Ok(attempt) = u64::try_from(attempt) {
        CONTROL.cancel(attempt);
    }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "system" fn Java_com_evbviewer_app_engine_NativeEngine_setConcurrency(
    _: JNIEnv,
    _: JObject,
    limit: jint,
) {
    CONTROL.set_concurrency(limit.max(0) as usize);
}

#[cfg(test)]
mod tests {
    use super::AttemptControl;
    use crate::Event;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn cancel_before_jni_entry_survives_start_without_blocking_resumed_attempt() {
        let dir = std::env::temp_dir().join(format!(
            "evb-android-attempt-control-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let input = dir.join("sample.bin");
        let scratch = dir.join("scratch");
        std::fs::write(&input, b"%PDF-1.7\n").unwrap();
        let request = serde_json::json!({
            "inputs": [input],
            "scratch": scratch,
            "job": { "kind": "fingerprint" }
        })
        .to_string();

        let control = AttemptControl::default();
        control.set_concurrency(1);

        // Pause/cancel arrives before JNI start enters Rust for attempt 1.
        control.cancel(1);
        let progress_calls = AtomicUsize::new(0);
        let first = control.run_attempt(1, request.as_bytes(), |_, _, _| {
            progress_calls.fetch_add(1, Ordering::Relaxed);
        });
        assert!(
            matches!(first, Event::Error { ref code, .. } if code == "cancelled"),
            "expected cancelled error, got {}",
            serde_json::to_string(&first).unwrap_or_default()
        );
        assert_eq!(progress_calls.load(Ordering::Relaxed), 0);
        assert!(
            !scratch.exists(),
            "cancelled attempt must not touch scratch"
        );

        // Resumed attempt 2 starts fresh and ignores stale cancel(1).
        let active = control.enter(2).expect("attempt 2 must be admitted");
        assert_eq!(active.control.limit.load(Ordering::Relaxed), 1);
        control.cancel(1);
        assert!(!active.control.cancelled.load(Ordering::Relaxed));
        drop(active);

        let second = control.run_attempt(2, request.as_bytes(), |_, _, _| {});
        assert!(
            matches!(second, Event::Result { .. }),
            "expected resumed attempt to succeed, got {}",
            serde_json::to_string(&second).unwrap_or_default()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
