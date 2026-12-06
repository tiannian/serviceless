use libloading::Library;
use runtime_example_api::{
    Callback, Destroy, Load, Probe, Stop, Submit, INVALID_ARGUMENT, OK, OVERFLOW,
};
use std::{
    collections::BTreeMap, error::Error, ffi::c_void, path::PathBuf, sync::mpsc, time::Duration,
};

type Reply = (u64, i32, u32, bool);
struct HostContext {
    replies: mpsc::Sender<Reply>,
}

// This function lives in the host. user_data is borrowed, never reclaimed here.
unsafe extern "C" fn on_reply(data: *mut c_void, id: u64, status: i32, value: u32) {
    let context = unsafe { &*data.cast::<HostContext>() };
    let entered = tokio::runtime::Handle::try_current().is_ok();
    // Send only owned primitive values. Do not block, panic, or run user logic here.
    let _ = context.replies.send((id, status, value, entered));
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let shared = args.next().as_deref() == Some("shared");
    let paths: Vec<PathBuf> = args.map(PathBuf::from).collect();
    assert_eq!(paths.len(), 2, "provide two plugin paths");
    // Libraries outlive worker shutdown, including task cleanup and worker TLS.
    let libraries: Vec<Library> = paths
        .iter()
        .map(|path| unsafe { Library::new(path) })
        .collect::<Result<_, _>>()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    for (path, library) in paths.iter().zip(&libraries) {
        // SAFETY: our own plugins, built together using the shared C ABI crate.
        unsafe {
            let probe = library.get::<Probe>(b"has_runtime\0")?;
            let load = library.get::<Load>(b"load\0")?;
            let submit = *library.get::<Submit>(b"submit\0")?;
            let stop = library.get::<Stop>(b"stop\0")?;
            let destroy = library.get::<Destroy>(b"destroy\0")?;
            assert!(!probe(), "outside runtime");
            let instance = {
                let _entered = runtime.enter();
                let visible = probe();
                println!(
                    "{}: runtime visible inside host enter = {visible}",
                    path.display()
                );
                assert_eq!(visible, shared);
                load()
            };
            if shared {
                assert!(!instance.is_null());
                let (tx, rx) = mpsc::channel();
                // Reclaim explicitly only after stop. On a failed assertion this leaks
                // rather than freeing memory that a worker might still callback into.
                let context = Box::into_raw(Box::new(HostContext { replies: tx }));
                let address = instance as usize;
                let context_address = context as usize;
                std::thread::spawn(move || {
                    assert!(tokio::runtime::Handle::try_current().is_err());
                    let callback = Callback {
                        user_data: context_address as *mut c_void,
                        reply: on_reply,
                    };
                    assert_eq!(
                        submit(std::ptr::null_mut(), 99, 0, callback),
                        INVALID_ARGUMENT
                    );
                    for (id, value) in [(1, 41), (2, 9), (3, u32::MAX)] {
                        assert_eq!(submit(address as *mut c_void, id, value, callback), OK);
                    }
                })
                .join()
                .expect("submitter failed");
                // stop drains all accepted work and callbacks while the context is live.
                assert_eq!(stop(instance), OK);
                let mut replies = BTreeMap::new();
                for _ in 0..3 {
                    let (id, status, value, entered) = rx.recv_timeout(Duration::from_secs(5))?;
                    assert!(entered, "host callback should see the shared runtime");
                    assert!(replies.insert(id, (status, value)).is_none());
                }
                assert_eq!(
                    replies,
                    BTreeMap::from([(1, (OK, 42)), (2, (OK, 10)), (3, (OVERFLOW, 0))])
                );
                assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
                let callback = Callback {
                    user_data: context.cast(),
                    reply: on_reply,
                };
                assert_eq!(submit(instance, 100, 0, callback), INVALID_ARGUMENT);
                destroy(instance);
                drop(Box::from_raw(context));
                assert!(matches!(
                    rx.try_recv(),
                    Err(mpsc::TryRecvError::Disconnected)
                ));
                println!("PASS callbacks: request IDs, success, overflow, rejection, stop/drain");
            } else {
                assert!(
                    instance.is_null(),
                    "static control should have isolated Tokio TLS"
                );
            }
        }
    }
    drop(runtime);
    drop(libraries);
    println!("PASS: {}", if shared { "shared" } else { "static" });
    Ok(())
}
