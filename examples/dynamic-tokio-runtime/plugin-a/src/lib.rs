//! The C boundary carries only an opaque instance and integer results.
use std::{ffi::c_void, time::Duration};
use tokio::runtime::Handle;

#[no_mangle]
pub extern "C" fn has_runtime() -> bool {
    Handle::try_current().is_ok()
}

#[no_mangle]
pub extern "C" fn load() -> *mut c_void {
    match Handle::try_current() {
        Ok(handle) => Box::into_raw(Box::new(handle)).cast(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Called on an ordinary thread with no entered runtime. The host guarantees a
/// live instance, no concurrent destroy, and keeps this library loaded.
#[no_mangle]
pub unsafe extern "C" fn call(instance: *mut c_void, value: u32) -> u32 {
    let handle = unsafe { &*instance.cast::<Handle>() };
    handle.block_on(async {
        handle
            .spawn(async move {
                // Constructing and polling this timer requires Tokio context.
                tokio::time::sleep(Duration::from_millis(10)).await;
                assert!(Handle::try_current().is_ok());
                value + 1
            })
            .await
            .expect("plugin task failed")
    })
}

/// The host calls this once, after all calls have finished.
#[no_mangle]
pub unsafe extern "C" fn destroy(instance: *mut c_void) {
    drop(unsafe { Box::from_raw(instance.cast::<Handle>()) });
}
