//! `endpoint-health.exe`: the Endpoint health helper.
//!
//! No arguments serve MeshDesk's local-helper pipe. The install modes are run by
//! MeshDesk's installer step or by hand. No window: errors go to stderr, which a
//! console parent still sees.
#![windows_subsystem = "windows"]

use endpoint_health_helper::health::EndpointHealth;
use endpoint_health_helper::identity::{data_dir, open_op_store};
use endpoint_health_helper::install::{
    RegRoot, install_into, install_standalone, standalone_base, uninstall,
};
use endpoint_health_helper::probe::{Resolve, SystemResolve};
use nodeterm_plugin_wire::pipe::{SingletonGuard, current_user_sid, singleton_name};
use nodeterm_plugin_wire::server::pipe::run_local;
use nodeterm_plugin_wire::server::{Server, ServerOpts};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

const HELPER_ID: &str = "endpoint-health";
const USAGE: &str =
    "usage: endpoint-health [--meshdesk-install-dir <folder> | --install | --uninstall]";
const POLL: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq)]
enum Mode {
    Serve,
    InstallInto(PathBuf),
    Install,
    Uninstall,
    Usage,
}

fn parse(args: &[OsString]) -> Mode {
    match args {
        [] => Mode::Serve,
        [a] if a == "--install" => Mode::Install,
        [a] if a == "--uninstall" => Mode::Uninstall,
        [a, dir] if a == "--meshdesk-install-dir" => Mode::InstallInto(PathBuf::from(dir)),
        _ => Mode::Usage,
    }
}

/// With the `broken` feature (the failed-activation proof), serve mode exits 3 at
/// once without binding the pipe.
fn serve_exit_early() -> Option<u8> {
    cfg!(feature = "broken").then_some(3)
}

/// A `windows`-subsystem exe has no standard handles of its own. Started from a
/// console without redirection, borrow the parent's so `eprintln!` shows.
fn attach_parent_console() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };
    // SAFETY: plain Win32 calls; the opened file is leaked on purpose, so the
    // handle stays valid for the life of the process.
    unsafe {
        let have = |kind| {
            let h = GetStdHandle(kind);
            !h.is_null() && h as isize != -1
        };
        if have(STD_ERROR_HANDLE) && have(STD_OUTPUT_HANDLE) {
            return;
        }
        if AttachConsole(ATTACH_PARENT_PROCESS) == 0 {
            return;
        }
        if let Ok(out) = std::fs::OpenOptions::new().write(true).open("CONOUT$") {
            let h = out.as_raw_handle();
            if !have(STD_ERROR_HANDLE) {
                SetStdHandle(STD_ERROR_HANDLE, h);
            }
            if !have(STD_OUTPUT_HANDLE) {
                SetStdHandle(STD_OUTPUT_HANDLE, h);
            }
            std::mem::forget(out);
        }
    }
}

fn serve() -> Result<u8, String> {
    if let Some(code) = serve_exit_early() {
        return Ok(code);
    }
    // A second instance must not touch the op store (it may rotate it), so take the
    // singleton first and hold it across `open_op_store`, so two near-simultaneous
    // starts cannot both rotate. It is dropped just before `run_local`, which takes
    // the real singleton (the same mutex name, so it must be free by then).
    let sid = current_user_sid().map_err(|e| format!("cannot read the user SID: {e}"))?;
    let Some(guard) = SingletonGuard::acquire(&singleton_name(HELPER_ID, &sid))
        .map_err(|e| format!("single-instance check failed: {e}"))?
    else {
        return Ok(0);
    };

    let data = data_dir();
    let (store, installation) = open_op_store(&data)
        .map_err(|e| format!("cannot open the op store in {}: {e}", data.display()))?;
    let resolver: Arc<dyn Resolve + Send + Sync> = Arc::new(SystemResolve);
    let server = Server::start(
        |emitter| EndpointHealth::new(emitter, data, resolver, POLL),
        Box::new(store),
        installation,
        ServerOpts::default(),
    )
    .map_err(|e| format!("cannot start the server: {e}"))?;
    drop(guard);
    // Stopped by the process ending: every data write is tmp-then-rename.
    let stop = Arc::new(AtomicBool::new(false));
    match run_local(HELPER_ID, Arc::new(server), stop).map_err(|e| format!("cannot serve: {e}"))? {
        None => Ok(0),
        Some(thread) => {
            let _ = thread.join();
            Ok(0)
        }
    }
}

fn fail(what: &str, e: impl std::fmt::Display) -> u8 {
    eprintln!("endpoint-health: {what}: {e}");
    1
}

fn run(mode: Mode) -> u8 {
    match mode {
        Mode::Usage => {
            attach_parent_console();
            eprintln!("{USAGE}");
            2
        }
        Mode::Serve => serve().unwrap_or_else(|e| fail("serve", e)),
        Mode::InstallInto(dir) => {
            attach_parent_console();
            install_into(&dir).map_or_else(|e| fail("install", e), |()| 0)
        }
        Mode::Install => {
            attach_parent_console();
            match install_standalone(&RegRoot::production(), &standalone_base()) {
                Ok(path) => {
                    println!("{}", path.display());
                    0
                }
                Err(e) => fail("install", e),
            }
        }
        Mode::Uninstall => {
            attach_parent_console();
            uninstall(&RegRoot::production()).map_or_else(|e| fail("uninstall", e), |()| 0)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    ExitCode::from(run(parse(&args)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Mode {
        parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn parses_exact_forms_only() {
        assert_eq!(p(&[]), Mode::Serve);
        assert_eq!(p(&["--install"]), Mode::Install);
        assert_eq!(p(&["--uninstall"]), Mode::Uninstall);
        assert_eq!(
            p(&["--meshdesk-install-dir", "C:\\x"]),
            Mode::InstallInto(PathBuf::from("C:\\x"))
        );
        for bad in [
            &["--nope"][..],
            &["--meshdesk-install-dir"],
            &["--install", "x"],
            &["--meshdesk-install-dir", "a", "b"],
        ] {
            assert_eq!(p(bad), Mode::Usage, "{bad:?}");
        }
    }

    #[test]
    fn broken_feature_decides_exit_3() {
        assert_eq!(serve_exit_early(), cfg!(feature = "broken").then_some(3));
    }
}
