//! One instance per job. File indices refer to snapshots supplied by the worker
//! or scratch handles opened below. Only request and result JSON cross the ABI.
use crate::{run, Control};
use evb_native_support::wasm_request_allocation::{WasmRequestAllocation, WASM_MAX_BUFFER_BYTES};
use std::{
    cell::{Cell, RefCell},
    io::{self, Write},
};

// The serial build links this export from evb-pdf-tile. Its standalone
// WASM bindings are disabled for the threaded WASI target.
#[cfg(target_os = "wasi")]
#[no_mangle]
pub extern "C" fn evb_wasm_request_allocation_abi_version() -> u32 {
    evb_native_support::wasm_request_allocation::WASM_REQUEST_ALLOCATION_ABI_VERSION
}

#[link(wasm_import_module = "evb_host")]
extern "C" {
    fn evb_host_source_len(index: usize) -> f64;
    fn evb_host_source_read(index: usize, offset: f64, ptr: *mut u8, len: usize) -> i32;
    fn evb_host_open(name: *const u8, len: usize, create: i32) -> i32;
    fn evb_host_write(index: usize, ptr: *const u8, len: usize) -> i32;
    fn evb_host_move(from: *const u8, len: usize, to: *const u8, to_len: usize) -> i32;
    fn evb_host_progress(completed: u32, total: u32);
}

fn check(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::other("File operation failed"))
    }
}

struct Writer(usize);

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // SAFETY: the synchronous import copies before returning.
        check(unsafe { evb_host_write(self.0, bytes.as_ptr(), bytes.len()) })?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct Files<'a> {
    inputs: &'a [String],
    prefix: String,
    written: Cell<bool>,
}

impl<'a> Files<'a> {
    pub fn with_disk_full(
        inputs: &'a [String],
        scratch: &str,
        _disk_full: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self::new(inputs, scratch)
    }

    pub fn new(inputs: &'a [String], _scratch: &str) -> Self {
        Self {
            inputs,
            prefix: String::new(),
            written: Cell::new(false),
        }
    }

    pub fn prepare(&mut self, id: &str) -> io::Result<()> {
        self.prefix = format!("{id}/");
        self.remove("output")
    }

    fn name(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    pub fn output(&self) -> Option<String> {
        self.written.get().then(|| self.name("output"))
    }

    pub fn input_len(&self, index: usize) -> io::Result<u64> {
        if index >= self.inputs.len() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Self::len(index)
    }

    fn len(index: usize) -> io::Result<u64> {
        let size = unsafe { evb_host_source_len(index) };
        if size >= 0.0 {
            Ok(size as u64)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }

    pub fn read_at(&self, index: usize, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        // SAFETY: the worker fills only this slice, synchronously.
        check(unsafe {
            evb_host_source_read(index, offset as f64, bytes.as_mut_ptr(), bytes.len())
        })
    }

    pub fn create(&self, name: &str) -> io::Result<Box<dyn Write + '_>> {
        self.open_writer(name, 1)
    }

    pub fn append_input(&self) -> io::Result<Box<dyn Write + '_>> {
        self.open_writer("output", 2)
    }

    pub fn read_output(&self, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let path = self.name("output");
        let handle = unsafe { evb_host_open(path.as_ptr(), path.len(), 0) };
        let index = usize::try_from(handle).map_err(io::Error::other)?;
        self.read_at(index, offset, buffer)
    }

    fn open_writer(&self, name: &str, mode: i32) -> io::Result<Box<dyn Write + '_>> {
        let path = self.name(name);
        let handle = unsafe { evb_host_open(path.as_ptr(), path.len(), mode) };
        if name == "output" {
            self.written.set(true);
        }
        let index = usize::try_from(handle).map_err(io::Error::other)?;
        Ok(Box::new(io::BufWriter::with_capacity(
            64 * 1024,
            Writer(index),
        )))
    }

    pub fn scratch(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let path = self.name(name);
        let handle = unsafe { evb_host_open(path.as_ptr(), path.len(), 0) };
        if handle < 0 {
            return Ok(None);
        }
        let index = handle as usize;
        let len = usize::try_from(Self::len(index)?).map_err(io::Error::other)?;
        let mut data = vec![0; len];
        self.read_at(index, 0, &mut data)?;
        Ok(Some(data))
    }

    pub fn scratch_len(&self, name: &str) -> io::Result<Option<u64>> {
        let path = self.name(name);
        let handle = unsafe { evb_host_open(path.as_ptr(), path.len(), 0) };
        if handle < 0 {
            return Ok(None);
        }
        Ok(Some(Self::len(handle as usize)?))
    }

    pub fn read_scratch_at(&self, name: &str, offset: u64, buffer: &mut [u8]) -> io::Result<()> {
        let path = self.name(name);
        let handle = unsafe { evb_host_open(path.as_ptr(), path.len(), 0) };
        let index = usize::try_from(handle).map_err(io::Error::other)?;
        self.read_at(index, offset, buffer)
    }

    pub fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let old = self.name(from);
        let new = self.name(to);
        check(unsafe { evb_host_move(old.as_ptr(), old.len(), new.as_ptr(), new.len()) })?;
        if to == "output" {
            self.written.set(true);
        }
        Ok(())
    }

    pub fn remove(&self, name: &str) -> io::Result<()> {
        let path = self.name(name);
        if name == "output" {
            self.written.set(false);
        }
        check(unsafe { evb_host_move(path.as_ptr(), path.len(), std::ptr::null(), 0) })
    }
}

thread_local! {
    static REQUEST: WasmRequestAllocation = const { WasmRequestAllocation::new(WASM_MAX_BUFFER_BYTES) };
    static RESPONSE: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[no_mangle]
pub extern "C" fn evb_engine_alloc(len: usize) -> *mut u8 {
    REQUEST.with(|slot| slot.allocate(len))
}

#[no_mangle]
pub unsafe extern "C" fn evb_engine_free(ptr: *mut u8, len: usize) {
    REQUEST.with(|slot| slot.free(ptr, len));
}

#[no_mangle]
pub unsafe extern "C" fn evb_engine_run(ptr: *const u8, len: usize) -> i32 {
    if !REQUEST.with(|slot| slot.matches(ptr, len)) {
        return -1;
    }
    // SAFETY: this is the live request filled by the worker and not reused until return.
    let json = std::slice::from_raw_parts(ptr, len);
    let event = run(json, &Control::default(), &|completed, total| {
        evb_host_progress(completed, total)
    });
    RESPONSE.with(|slot| {
        let mut bytes = slot.borrow_mut();
        bytes.clear();
        if serde_json::to_writer(&mut *bytes, &event).is_ok() {
            0
        } else {
            -1
        }
    })
}

#[no_mangle]
pub extern "C" fn evb_engine_output_ptr() -> *const u8 {
    RESPONSE.with(|slot| slot.borrow().as_ptr())
}

#[no_mangle]
pub extern "C" fn evb_engine_output_len() -> usize {
    RESPONSE.with(|slot| slot.borrow().len())
}

#[no_mangle]
pub extern "C" fn evb_engine_error_ptr() -> *const u8 {
    std::ptr::null()
}

#[no_mangle]
pub extern "C" fn evb_engine_error_len() -> usize {
    0
}

// File access stays on the calling worker. Only CPU work enters this pool.
#[cfg(target_os = "wasi")]
mod threads {
    use std::sync::atomic::AtomicU32;

    static FAULT: AtomicU32 = AtomicU32::new(0);

    #[no_mangle]
    pub extern "C" fn evb_engine_thread_fault_ptr() -> *const u32 {
        FAULT.as_ptr()
    }

    #[no_mangle]
    pub extern "C" fn evb_engine_start_threads(count: usize) -> i32 {
        if !(1..=evb_native_support::MAX_WORKER_THREADS).contains(&count) {
            return -1;
        }
        rayon::ThreadPoolBuilder::new()
            .num_threads(count)
            .stack_size(2 * 1024 * 1024)
            .build_global()
            .map_or(-1, |()| count as i32)
    }
}
