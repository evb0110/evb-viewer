use std::{
    alloc::{alloc, dealloc, Layout},
    cell::RefCell,
    ptr::NonNull,
    sync::Arc,
};

pub const WASM_REQUEST_ALLOCATION_ABI_VERSION: u32 = 1;

/// The largest single wasm32 Rust allocation (`isize::MAX` there): one engine
/// request or one framed response. The 4 GiB address space must also hold the
/// engine's working memory, so a buffer near this ceiling fails as an
/// allocation failure rather than at a policy.
pub const WASM_MAX_BUFFER_BYTES: usize = 0x7fff_ffff;

enum LiveAllocation {
    Writable {
        pointer: NonNull<u8>,
        layout: Layout,
    },
    // The host still owes the matching free, while a reader may keep
    // immutable access after that call (e.g. the active PDF tile session).
    Shared(Arc<Vec<u8>>),
}

impl LiveAllocation {
    fn matches(&self, ptr: *const u8, len: usize) -> bool {
        match self {
            Self::Writable { pointer, layout } => {
                pointer.as_ptr().cast_const() == ptr && layout.size() == len
            }
            Self::Shared(bytes) => bytes.as_ptr() == ptr && bytes.len() == len,
        }
    }

    fn release(self) {
        if let Self::Writable { pointer, layout } = self {
            // SAFETY: Still the unique allocation returned by alloc below.
            unsafe { dealloc(pointer.as_ptr(), layout) };
        }
    }
}

/// Owns at most one request allocation for one single-threaded WASM module instance.
///
/// `NonNull` keeps this type neither `Send` nor `Sync`. The `RefCell` borrow checks
/// make same-thread reentrant access fail closed; they do not provide thread synchronization.
pub struct WasmRequestAllocation {
    live: RefCell<Option<LiveAllocation>>,
    max_bytes: usize,
}

impl WasmRequestAllocation {
    pub const fn new(max_bytes: usize) -> Self {
        Self {
            live: RefCell::new(None),
            max_bytes,
        }
    }

    pub fn allocate(&self, byte_length: usize) -> *mut u8 {
        let Some(layout) = self.layout(byte_length) else {
            return std::ptr::null_mut();
        };
        let Ok(mut live) = self.live.try_borrow_mut() else {
            return std::ptr::null_mut();
        };
        if live.is_some() {
            return std::ptr::null_mut();
        }

        let Some(pointer) = NonNull::new(unsafe { alloc(layout) }) else {
            return std::ptr::null_mut();
        };
        *live = Some(LiveAllocation::Writable { pointer, layout });
        pointer.as_ptr()
    }

    pub fn matches(&self, pointer: *const u8, byte_length: usize) -> bool {
        let Ok(live) = self.live.try_borrow() else {
            return false;
        };
        live.as_ref().is_some_and(|allocation| {
            matches!(allocation, LiveAllocation::Writable { .. })
                && allocation.matches(pointer, byte_length)
        })
    }

    /// Seal a request for immutable access across later calls, without
    /// copying it. The owner must still call `free` with the original pair.
    /// The slot cannot accept a second dispatch until that call.
    ///
    /// # Safety
    /// All bytes of the matching request must be initialized. The caller
    /// must relinquish write access, including any host-side scrubbing.
    pub unsafe fn share_initialized(&self, ptr: *const u8, len: usize) -> Option<Arc<Vec<u8>>> {
        let mut live = self.live.try_borrow_mut().ok()?;
        let allocation = live.as_mut()?;
        let LiveAllocation::Writable { pointer, layout } = allocation else {
            return None;
        };
        if pointer.as_ptr().cast_const() != ptr || layout.size() != len {
            return None;
        }
        // SAFETY: allocate uses the global allocator with Layout::array::<u8>(len).
        // The caller initialized exactly that allocation and gave up write access.
        // Replacing the writable slot transfers sole ownership to the vector.
        let bytes = Arc::new(unsafe { Vec::from_raw_parts(pointer.as_ptr(), len, len) });
        *allocation = LiveAllocation::Shared(Arc::clone(&bytes));
        Some(bytes)
    }

    pub fn free(&self, pointer: *mut u8, byte_length: usize) -> bool {
        let Ok(mut live) = self.live.try_borrow_mut() else {
            return false;
        };
        let Some(allocation) = live.as_ref() else {
            return false;
        };
        if !allocation.matches(pointer, byte_length) {
            return false;
        }

        let allocation = live.take().expect("checked live WASM request allocation");
        allocation.release();
        true
    }

    fn layout(&self, byte_length: usize) -> Option<Layout> {
        if byte_length == 0 || byte_length > self.max_bytes {
            return None;
        }
        Layout::array::<u8>(byte_length).ok()
    }
}

impl Drop for WasmRequestAllocation {
    fn drop(&mut self) {
        let Some(allocation) = self.live.get_mut().take() else {
            return;
        };
        allocation.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_the_exact_layout_until_the_matching_free() {
        let allocation = WasmRequestAllocation::new(4096);

        for byte_length in [1, 3, 17, 257, 1021, 4093] {
            let pointer = allocation.allocate(byte_length);
            assert!(!pointer.is_null());
            assert!(allocation.matches(pointer, byte_length));
            assert!(!allocation.matches(pointer, byte_length - 1));
            assert!(allocation.allocate(1).is_null());
            assert!(!allocation.free(pointer.wrapping_add(1), byte_length));
            assert!(!allocation.free(pointer, byte_length - 1));
            assert!(allocation.matches(pointer, byte_length));

            unsafe {
                std::ptr::write_bytes(pointer, 0xa5, byte_length);
                assert_eq!(*pointer.add(byte_length - 1), 0xa5);
            }
            assert!(allocation.free(pointer, byte_length));
            assert!(!allocation.matches(pointer, byte_length));
            assert!(!allocation.free(pointer, byte_length));
        }
    }

    #[test]
    fn shared_requests_retain_the_matching_free_obligation_and_outlive_the_slot() {
        let slot = WasmRequestAllocation::new(32);
        let ptr = slot.allocate(17);
        assert!(!ptr.is_null());
        let bytes = unsafe {
            std::ptr::write_bytes(ptr, 0xa5, 17);
            assert!(slot.share_initialized(ptr, 16).is_none());
            assert!(slot.share_initialized(ptr.wrapping_add(1), 17).is_none());
            let shared = slot.share_initialized(ptr, 17).unwrap();
            assert!(slot.share_initialized(ptr, 17).is_none());
            shared
        };
        assert_eq!(bytes.as_ptr(), ptr.cast_const());
        assert!(!slot.matches(ptr, 17));
        assert!(!slot.free(ptr, 16));
        assert!(!slot.free(ptr.wrapping_add(1), 17));
        assert!(slot.allocate(1).is_null());
        assert!(slot.free(ptr, 17));
        assert!(!slot.free(ptr, 17));
        assert!(!slot.allocate(17).is_null());
        drop(slot);
        assert_eq!(bytes.as_slice(), &[0xa5; 17]);
        assert_eq!(Arc::strong_count(&bytes), 1);
    }

    #[test]
    fn rejects_zero_oversized_and_layout_overflow_lengths() {
        let allocation = WasmRequestAllocation::new(usize::MAX);

        assert!(allocation.allocate(0).is_null());
        assert!(allocation.allocate(usize::MAX).is_null());
        assert!(!allocation.matches(std::ptr::NonNull::<u8>::dangling().as_ptr(), 1));
    }

    #[test]
    fn drop_releases_a_live_allocation_without_explicit_free() {
        assert!(std::mem::needs_drop::<WasmRequestAllocation>());
        let allocation = WasmRequestAllocation::new(4096);
        let pointer = allocation.allocate(257);
        assert!(!pointer.is_null());
        assert!(allocation.matches(pointer, 257));

        drop(allocation);
    }
}
