use libloading::Library;
use std::{error::Error, ffi::c_void, path::PathBuf};

type Probe = unsafe extern "C" fn() -> bool;
type Load = unsafe extern "C" fn() -> *mut c_void;
type Call = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type Destroy = unsafe extern "C" fn(*mut c_void);

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let shared = args.next().as_deref() == Some("shared");
    let paths: Vec<PathBuf> = args.map(PathBuf::from).collect();
    assert_eq!(paths.len(), 2, "provide two plugin paths");
    // Libraries outlive the runtime, including completed task cleanup and worker TLS.
    let libraries: Vec<Library> = paths
        .iter()
        .map(|path| unsafe { Library::new(path) })
        .collect::<Result<_, _>>()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    for (path, library) in paths.iter().zip(&libraries) {
        // SAFETY: these are our own plugins, built together with identical C signatures.
        unsafe {
            let probe = library.get::<Probe>(b"has_runtime\0")?;
            let load = library.get::<Load>(b"load\0")?;
            let call = *library.get::<Call>(b"call\0")?;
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
                // Pass the opaque pointer as an address; ownership stays on this thread.
                let address = instance as usize;
                let result = std::thread::spawn(move || call(address as *mut c_void, 41))
                    .join()
                    .expect("caller failed");
                assert_eq!(result, 42);
                println!("saved Handle -> spawn -> timer -> result = {result}");
                destroy(instance);
            } else {
                assert!(
                    instance.is_null(),
                    "static control should have isolated Tokio TLS"
                );
            }
        }
    }
    // Joining a task alone does not guarantee all scheduler cleanup is finished.
    // Shut down all workers before permitting dlclose of any plugin code.
    drop(runtime);
    drop(libraries);
    println!(
        "PASS: {mode}",
        mode = if shared { "shared" } else { "static" }
    );
    Ok(())
}
