//! Installing the exe: into MeshDesk's folder (`--meshdesk-install-dir`), or
//! standalone under `%LOCALAPPDATA%` with the registration MeshDesk reads.

use std::io;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};

/// The helper ID: the exe, registry and folder name.
pub const HELPER_ID: &str = "endpoint-health";
const EXE_NAME: &str = "endpoint-health.exe";

/// A registry root under `HKCU`, holding one key per helper ID.
#[derive(Clone, Debug)]
pub struct RegRoot {
    subkey: String,
}

impl RegRoot {
    /// `HKCU\Software\MeshDesk\PluginHelpers`, where MeshDesk reads registrations.
    pub fn production() -> RegRoot {
        RegRoot::under(r"Software\MeshDesk\PluginHelpers")
    }

    /// Any root under `HKCU`, for tests.
    pub fn under(subkey: &str) -> RegRoot {
        RegRoot {
            subkey: subkey.to_owned(),
        }
    }

    fn helper_key(&self) -> String {
        format!(r"{}\{HELPER_ID}", self.subkey)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn check(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

/// Copies `current_exe()` to `dir\endpoint-health.exe` (tmp, then rename). A copy
/// onto the running exe itself is a no-op.
pub fn install_into(dir: &Path) -> io::Result<()> {
    let me = std::env::current_exe()?;
    std::fs::create_dir_all(dir)?;
    let dest = dir.join(EXE_NAME);
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(&me), std::fs::canonicalize(&dest))
        && a == b
    {
        return Ok(());
    }
    let tmp = dir.join(format!("{EXE_NAME}.tmp-{}", std::process::id()));
    let r = std::fs::copy(&me, &tmp).and_then(|_| std::fs::rename(&tmp, &dest));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// The production standalone base:
/// `%LOCALAPPDATA%\MeshDesk\plugin-helpers-standalone\endpoint-health`.
pub fn standalone_base() -> PathBuf {
    crate::identity::local_app_data()
        .join("MeshDesk")
        .join("plugin-helpers-standalone")
        .join(HELPER_ID)
}

/// Copies the exe to `base\<version>\endpoint-health.exe`, then writes
/// `<root>\endpoint-health` value `Path` (REG_SZ). Returns the exe path.
pub fn install_standalone(root: &RegRoot, base: &Path) -> io::Result<PathBuf> {
    if !base.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "install base must be an absolute path",
        ));
    }
    let dir = base.join(env!("CARGO_PKG_VERSION"));
    install_into(&dir)?;
    let exe = dir.join(EXE_NAME);
    write_path(root, &exe)?;
    Ok(exe)
}

fn write_path(root: &RegRoot, exe: &Path) -> io::Result<()> {
    let key = wide(&root.helper_key());
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: NUL-terminated name; `h` receives an owned key handle.
    check(unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut h,
            std::ptr::null_mut(),
        )
    })?;
    let value = wide(&exe.to_string_lossy());
    let name = wide("Path");
    // SAFETY: `h` is open; `value` is a NUL-terminated UTF-16 buffer of the stated size.
    let set = check(unsafe {
        RegSetValueExW(
            h,
            name.as_ptr(),
            0,
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        )
    });
    // SAFETY: closing the handle opened above.
    unsafe { RegCloseKey(h) };
    set
}

/// Deletes `<root>\endpoint-health`. Files and data stay. Absent is success.
pub fn uninstall(root: &RegRoot) -> io::Result<()> {
    let key = wide(&root.helper_key());
    // SAFETY: NUL-terminated name.
    let code = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, key.as_ptr()) };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    use windows_sys::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};

    /// A throwaway root under `HKCU\Software\MeshDesk-test`, deleted on drop.
    struct TestRoot {
        root: RegRoot,
        top: String,
    }

    impl TestRoot {
        fn new() -> TestRoot {
            let top = format!(r"Software\MeshDesk-test\{}", Uuid::new_v4());
            TestRoot {
                root: RegRoot::under(&top),
                top,
            }
        }
        fn read_path(&self) -> Option<String> {
            let key = wide(&self.root.helper_key());
            let name = wide("Path");
            let mut buf = [0u16; 1024];
            let mut len = std::mem::size_of_val(&buf) as u32;
            // SAFETY: NUL-terminated names; `buf` and `len` agree.
            let code = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            if code != 0 {
                return None;
            }
            let n = (len as usize / 2).saturating_sub(1);
            Some(String::from_utf16_lossy(&buf[..n]))
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let top = wide(&self.top);
            // SAFETY: NUL-terminated name under HKCU, only ever our test key.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, top.as_ptr()) };
        }
    }

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Temp {
            let d = std::env::temp_dir().join(format!("eh-install-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&d).unwrap();
            Temp(d)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn install_into_copies_exe() {
        let t = Temp::new();
        let dir = t.0.join("a").join("b");
        install_into(&dir).unwrap();
        let copied = std::fs::read(dir.join("endpoint-health.exe")).unwrap();
        assert_eq!(
            copied.len() as u64,
            std::fs::metadata(std::env::current_exe().unwrap())
                .unwrap()
                .len()
        );
        // Again over the existing copy.
        install_into(&dir).unwrap();
    }

    #[test]
    fn standalone_install_writes_test_root_only() {
        let t = Temp::new();
        let r = TestRoot::new();
        let exe = install_standalone(&r.root, &t.0).unwrap();
        assert_eq!(
            exe,
            t.0.join(env!("CARGO_PKG_VERSION"))
                .join("endpoint-health.exe")
        );
        assert!(exe.is_file());
        assert_eq!(r.read_path().as_deref(), exe.to_str());
    }

    #[test]
    fn standalone_install_rejects_relative_base() {
        let r = TestRoot::new();
        let e = install_standalone(&r.root, Path::new("relative")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(r.read_path(), None);
    }

    #[test]
    fn uninstall_removes_key() {
        let t = Temp::new();
        let r = TestRoot::new();
        let exe = install_standalone(&r.root, &t.0).unwrap();
        assert!(r.read_path().is_some());
        uninstall(&r.root).unwrap();
        assert_eq!(r.read_path(), None);
        assert!(exe.is_file(), "files are left");
        uninstall(&r.root).unwrap();
    }

    #[test]
    fn production_root_is_the_documented_key() {
        assert_eq!(
            RegRoot::production().helper_key(),
            r"Software\MeshDesk\PluginHelpers\endpoint-health"
        );
    }
}
