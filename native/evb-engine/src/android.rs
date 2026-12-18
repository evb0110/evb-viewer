//! EngineService serializes starts in the dedicated Android process. Cancel
//! and a thermal limit are the only operations allowed from the binder thread.
use crate::{run, Control};
use jni::{
    objects::{JObject, JString, JValue},
    sys::{jint, jstring},
    JNIEnv,
};
use std::{
    cell::RefCell,
    ptr,
    sync::{atomic::Ordering, LazyLock},
};

static CONTROL: LazyLock<Control> = LazyLock::new(Control::default);

#[no_mangle]
pub extern "system" fn Java_com_evbviewer_app_engine_NativeEngine_start(
    mut env: JNIEnv,
    instance: JObject,
    request: JString,
) -> jstring {
    let Ok(json) = env.get_string(&request).map(String::from) else {
        return ptr::null_mut();
    };
    CONTROL.cancelled.store(false, Ordering::Relaxed);
    let env = RefCell::new(env);
    let event = run(json.as_bytes(), &CONTROL, &|completed, total| {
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
            CONTROL.cancel();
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

#[no_mangle]
pub extern "system" fn Java_com_evbviewer_app_engine_NativeEngine_cancel(_: JNIEnv, _: JObject) {
    CONTROL.cancel();
}

#[no_mangle]
pub extern "system" fn Java_com_evbviewer_app_engine_NativeEngine_setConcurrency(
    _: JNIEnv,
    _: JObject,
    limit: jint,
) {
    CONTROL.set_concurrency(limit.max(0) as usize);
}
