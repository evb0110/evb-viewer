//! Keychain generic passwords through Security.framework. Never exercised by
//! the Mac checks: a Keychain write can raise a system prompt.
use super::{Credentials, Failure};
use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString, CFType, kCFBooleanTrue};
use objc2_security::{
    SecItemAdd, SecItemCopyMatching, SecItemDelete, errSecAuthFailed, errSecInteractionNotAllowed,
    errSecItemNotFound, errSecNotAvailable, errSecUserCanceled, kSecAttrAccount, kSecAttrLabel,
    kSecAttrService, kSecClass, kSecClassGenericPassword, kSecMatchLimit, kSecMatchLimitOne,
    kSecReturnData, kSecValueData,
};
use std::ptr::NonNull;

pub struct Keychain;

fn failure(status: i32) -> Failure {
    #[allow(non_upper_case_globals)]
    match status {
        errSecUserCanceled => Failure::Cancelled,
        errSecAuthFailed | errSecInteractionNotAllowed => {
            Failure::Unavailable("the keychain is locked".into())
        }
        errSecNotAvailable => Failure::Unavailable("no keychain is available".into()),
        -34018 => Failure::Denied,
        other => Failure::Failed(format!("Keychain status {other}")),
    }
}

fn query(
    service: &str,
    account: &str,
    extra: &[(&CFString, &CFType)],
) -> CFRetained<CFDictionary<CFString, CFType>> {
    let service = CFString::from_str(service);
    let account = CFString::from_str(account);
    let mut keys: Vec<&CFString> = unsafe { vec![kSecClass, kSecAttrService, kSecAttrAccount] };
    let mut values: Vec<&CFType> = vec![
        unsafe { kSecClassGenericPassword }.as_ref(),
        service.as_ref(),
        account.as_ref(),
    ];
    for (key, value) in extra {
        keys.push(key);
        values.push(value);
    }
    CFDictionary::from_slices(&keys, &values)
}

impl Credentials for Keychain {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, Failure> {
        let yes: &CFType = unsafe { kCFBooleanTrue }
            .ok_or(Failure::Failed("CoreFoundation".into()))?
            .as_ref();
        let one: &CFType = unsafe { kSecMatchLimitOne }.as_ref();
        let query = query(
            service,
            account,
            &[
                (unsafe { kSecReturnData }, yes),
                (unsafe { kSecMatchLimit }, one),
            ],
        );
        let mut result: *const CFType = std::ptr::null();
        let status = unsafe { SecItemCopyMatching(query.as_opaque(), &mut result) };
        if status == errSecItemNotFound {
            return Ok(None);
        }
        if status != 0 {
            return Err(failure(status));
        }
        let data = NonNull::new(result as *mut CFData)
            .ok_or(Failure::Failed("empty Keychain item".into()))?;
        // SAFETY: a +1 CFData because kSecReturnData was the only return key.
        let data = unsafe { CFRetained::from_raw(data) };
        String::from_utf8(data.to_vec())
            .map(Some)
            .map_err(|_| Failure::Failed("Keychain item is not text".into()))
    }

    fn set(&self, service: &str, account: &str, label: &str, secret: &str) -> Result<(), Failure> {
        self.delete(service, account)?;
        let data = CFData::from_bytes(secret.as_bytes());
        let label = CFString::from_str(label);
        let attributes = query(
            service,
            account,
            &[
                (unsafe { kSecValueData }, data.as_ref()),
                (unsafe { kSecAttrLabel }, label.as_ref()),
            ],
        );
        let status = unsafe { SecItemAdd(attributes.as_opaque(), std::ptr::null_mut()) };
        if status == 0 {
            Ok(())
        } else {
            Err(failure(status))
        }
    }

    fn delete(&self, service: &str, account: &str) -> Result<(), Failure> {
        let status = unsafe { SecItemDelete(query(service, account, &[]).as_opaque()) };
        if status == 0 || status == errSecItemNotFound {
            Ok(())
        } else {
            Err(failure(status))
        }
    }
}
