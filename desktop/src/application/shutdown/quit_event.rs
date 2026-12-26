//! macOS asks an app to quit with the same Apple event for the Dock menu's Quit
//! and for a log-off, a restart or a shutdown. Only the reason in the event
//! tells them apart.
use objc2::{class, msg_send, rc::Retained, runtime::AnyObject};

/// `kAEQuitReason`.
const REASON: u32 = u32::from_be_bytes(*b"why?");
/// `kAEQuitAll`: the reader ends all apps, but not the session.
const QUIT_ALL: u32 = u32::from_be_bytes(*b"quia");

/// Whether the quit that AppKit asks for now ends the session. Only the main
/// thread handles such an event.
pub(super) fn is_log_off() -> bool {
    // SAFETY: plain getters of the shared manager; the event is retained while it is read.
    unsafe {
        let manager: *mut AnyObject =
            msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let event: Option<Retained<AnyObject>> = msg_send![manager, currentAppleEvent];
        event.is_some_and(|event| ends_session(&event))
    }
}

/// The headers call the reason both a parameter and a property, so both places count.
unsafe fn ends_session(event: &AnyObject) -> bool {
    // SAFETY: the caller passes an `NSAppleEventDescriptor`; both getters may answer nil.
    unsafe {
        let attribute: Option<Retained<AnyObject>> =
            msg_send![event, attributeDescriptorForKeyword: REASON];
        let parameter: Option<Retained<AnyObject>> =
            msg_send![event, paramDescriptorForKeyword: REASON];
        attribute.or(parameter).is_some_and(|reason| {
            let code: u32 = msg_send![&*reason, enumCodeValue];
            let kind: u32 = msg_send![&*reason, typeCodeValue];
            code != QUIT_ALL && kind != QUIT_ALL
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quit_event(reason: Option<&[u8; 4]>, attribute: bool) -> Retained<AnyObject> {
        let code = u32::from_be_bytes;
        // SAFETY: builds an event with the documented constructors and does not send it.
        unsafe {
            let descriptor = class!(NSAppleEventDescriptor);
            let target: Retained<AnyObject> = msg_send![descriptor, currentProcessDescriptor];
            let event: Retained<AnyObject> = msg_send![
                descriptor,
                appleEventWithEventClass: code(*b"aevt"),
                eventID: code(*b"quit"),
                targetDescriptor: &*target,
                returnID: -1i16,
                transactionID: 0i32,
            ];
            if let Some(reason) = reason {
                let reason: Retained<AnyObject> =
                    msg_send![descriptor, descriptorWithEnumCode: code(*reason)];
                if attribute {
                    let _: () =
                        msg_send![&*event, setAttributeDescriptor: &*reason, forKeyword: REASON];
                } else {
                    let _: () =
                        msg_send![&*event, setParamDescriptor: &*reason, forKeyword: REASON];
                }
            }
            event
        }
    }

    #[test]
    fn only_a_quit_with_the_reason_of_a_session_end_is_a_log_off() {
        // SAFETY: `quit_event` answers an `NSAppleEventDescriptor`.
        let log_off = |event: Retained<AnyObject>| unsafe { ends_session(&event) };
        assert!(!log_off(quit_event(None, true)));
        for attribute in [true, false] {
            assert!(!log_off(quit_event(Some(b"quia"), attribute)));
            for reason in [b"logo", b"rlgo", b"rrst", b"rsdn", b"rest", b"shut"] {
                assert!(log_off(quit_event(Some(reason), attribute)));
            }
        }
        assert!(!is_log_off(), "no event is being handled");
    }
}
