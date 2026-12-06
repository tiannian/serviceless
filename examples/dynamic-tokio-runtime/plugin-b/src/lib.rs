//! Asynchronous requests use a host callback; Rust-owned state stays in this crate.
use runtime_example_api::{Callback, INVALID_ARGUMENT, OK, OVERFLOW, TASK_FAILED};
use std::{ffi::c_void, time::Duration};
use tokio::{runtime::Handle, task::JoinHandle};

struct Instance {
    handle: Handle,
    tasks: Vec<JoinHandle<()>>,
    stopped: bool,
}

#[no_mangle]
pub extern "C" fn has_runtime() -> bool {
    Handle::try_current().is_ok()
}

#[no_mangle]
pub extern "C" fn load() -> *mut c_void {
    match Handle::try_current() {
        Ok(handle) => Box::into_raw(Box::new(Instance {
            handle,
            tasks: Vec::new(),
            stopped: false,
        }))
        .cast(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// Caller guarantees a live instance, exclusive access and the callback contract.
#[no_mangle]
pub unsafe extern "C" fn submit(
    instance: *mut c_void,
    request_id: u64,
    value: u32,
    callback: Callback,
) -> i32 {
    if instance.is_null() {
        return INVALID_ARGUMENT;
    }
    let instance = unsafe { &mut *instance.cast::<Instance>() };
    if instance.stopped {
        return INVALID_ARGUMENT;
    }
    let task = instance.handle.spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let (status, result) = match value.checked_add(1) {
            Some(result) => (OK, result),
            None => (OVERFLOW, 0),
        };
        // The callback runs on a host runtime worker, with plugin code still loaded.
        unsafe { callback.complete(request_id, status, result) };
    });
    instance.tasks.push(task);
    OK
}

/// Called from an ordinary thread. Runtime must remain alive until this returns.
#[no_mangle]
pub unsafe extern "C" fn stop(instance: *mut c_void) -> i32 {
    if instance.is_null() {
        return INVALID_ARGUMENT;
    }
    let instance = unsafe { &mut *instance.cast::<Instance>() };
    instance.stopped = true;
    instance.handle.block_on(async {
        let mut status = OK;
        for task in instance.tasks.drain(..) {
            // Always drain all tasks, even if one failed.
            if task.await.is_err() {
                status = TASK_FAILED;
            }
        }
        status
    })
}

/// Caller has successfully stopped the instance and ended all API calls.
#[no_mangle]
pub unsafe extern "C" fn destroy(instance: *mut c_void) {
    drop(unsafe { Box::from_raw(instance.cast::<Instance>()) });
}
