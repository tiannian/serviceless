//! C ABI shared by the example host and plugins; no Tokio or Rust-owned buffers.
use std::ffi::c_void;

pub const OK: i32 = 0;
pub const INVALID_ARGUMENT: i32 = 1;
pub const OVERFLOW: i32 = 2;
pub const TASK_FAILED: i32 = 3;

/// A borrowed host context. The plugin never frees it.
///
/// The host must keep `user_data` alive until `stop` returns OK. The callback may
/// run concurrently on runtime workers, even before `submit` returns. It must
/// neither unwind nor block the runtime worker. Never call stop/destroy in it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Callback {
    pub user_data: *mut c_void,
    pub reply: unsafe extern "C" fn(*mut c_void, u64, i32, u32),
}

// SAFETY: constructing/passing Callback requires the host to uphold the documented
// lifetime and thread-safety contract; the opaque pointer is only used by reply.
unsafe impl Send for Callback {}
unsafe impl Sync for Callback {}

impl Callback {
    /// # Safety
    /// The host context must still be live and support calls from this thread.
    pub unsafe fn complete(&self, request_id: u64, status: i32, result: u32) {
        unsafe { (self.reply)(self.user_data, request_id, status, result) }
    }
}

pub type Probe = unsafe extern "C" fn() -> bool;
pub type Load = unsafe extern "C" fn() -> *mut c_void;
/// OK means accepted, with one eventual callback during normal execution.
/// Rejection means no callback. A task failure is reported by stop.
pub type Submit = unsafe extern "C" fn(*mut c_void, u64, u32, Callback) -> i32;
/// Called outside runtime context, after submissions finish. Waits for all tasks
/// and callbacks. No concurrent submit/stop/destroy is allowed in this example.
pub type Stop = unsafe extern "C" fn(*mut c_void) -> i32;
/// Only after stop returns OK; no outstanding calls may retain the instance.
pub type Destroy = unsafe extern "C" fn(*mut c_void);
