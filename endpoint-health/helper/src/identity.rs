//! The helper's data directory and identity: `helper.json` (the installation ID) and
//! the path of the kit's operation table.
//!
//! The installation ID names this helper's op table. If the table cannot be loaded
//! and is set aside, a new ID is minted, so grants issued under the old table are
//! unknown (a retry under one is `expired`, never silently re-run).

use nodeterm_plugin_wire::server::{FileOpStore, OpStore};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct HelperFile {
    schema: u32,
    installation: Uuid,
}

/// `%LOCALAPPDATA%`, or the temp dir if it is unset.
pub fn local_app_data() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from)
}

/// `%LOCALAPPDATA%\MeshDesk\plugin-data\endpoint-health`.
pub fn data_dir() -> PathBuf {
    local_app_data()
        .join("MeshDesk")
        .join("plugin-data")
        .join("endpoint-health")
}

fn helper_path(data: &Path) -> PathBuf {
    data.join("helper.json")
}

/// Tmp-then-rename, so a kill never leaves a half-written file.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let r = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

fn write_new(data: &Path) -> io::Result<Uuid> {
    std::fs::create_dir_all(data)?;
    let id = Uuid::new_v4();
    let file = HelperFile {
        schema: 1,
        installation: id,
    };
    write_atomic(
        &helper_path(data),
        &serde_json::to_vec(&file).map_err(io::Error::other)?,
    )?;
    Ok(id)
}

/// The installation ID from `helper.json`, created if the file is missing. An
/// unreadable or unrecognised file is replaced: a new ID only expires old grants.
pub fn installation(data: &Path) -> io::Result<Uuid> {
    match std::fs::read(helper_path(data)) {
        Ok(bytes) => match serde_json::from_slice::<HelperFile>(&bytes) {
            Ok(f) if f.schema == 1 => Ok(f.installation),
            _ => write_new(data),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => write_new(data),
        Err(e) => Err(e),
    }
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// Writes a new installation ID, then sets `ops` aside at `aside`. The ID goes
/// first: a crash or failure between the two leaves a new ID with the bad file still
/// in place (it rotates again next start), never the old ID with an empty store.
fn rotate(data: &Path, ops: &Path, aside: &Path) -> io::Result<Uuid> {
    let id = write_new(data)?;
    std::fs::rename(ops, aside)?;
    Ok(id)
}

/// The op store at `data\ops.json` and the installation ID to start the kit with.
///
/// If the file fails to load (corrupt, a future schema, or oversize) it is renamed to
/// `ops.json.corrupt-<unix ms>` and a **new** installation ID is written. Other I/O
/// errors (such as access denied) are returned: they do not prove the file is bad.
pub fn open_op_store(data: &Path) -> io::Result<(FileOpStore, Uuid)> {
    std::fs::create_dir_all(data)?;
    let path = data.join("ops.json");
    let id = installation(data)?;
    let mut store = FileOpStore::new(path.clone());
    match store.load() {
        Ok(_) => Ok((store, id)),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            eprintln!(
                "endpoint-health: {} is unusable ({e}); setting it aside",
                path.display()
            );
            let mut aside = path.as_os_str().to_owned();
            aside.push(format!(".corrupt-{}", unix_ms()));
            let id = rotate(data, &path, Path::new(&aside))?;
            Ok((FileOpStore::new(path), id))
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Temp {
            let d = std::env::temp_dir().join(format!("eh-identity-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&d).unwrap();
            Temp(d)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn corrupt_files(d: &Path) -> usize {
        std::fs::read_dir(d)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("ops.json.corrupt-")
            })
            .count()
    }

    #[test]
    fn installation_is_stable() {
        let t = Temp::new();
        let a = installation(&t.0).unwrap();
        let b = installation(&t.0).unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn healthy_op_store_keeps_installation() {
        let t = Temp::new();
        let a = installation(&t.0).unwrap();
        let (_s, b) = open_op_store(&t.0).unwrap();
        assert_eq!(a, b);
        assert_eq!(corrupt_files(&t.0), 0);
    }

    fn rotates(content: &[u8]) {
        let t = Temp::new();
        let old = installation(&t.0).unwrap();
        std::fs::write(t.0.join("ops.json"), content).unwrap();
        let (mut s, new) = open_op_store(&t.0).unwrap();
        assert_ne!(old, new);
        assert_eq!(installation(&t.0).unwrap(), new, "persisted");
        assert_eq!(corrupt_files(&t.0), 1);
        assert!(!t.0.join("ops.json").exists());
        assert!(s.load().is_ok(), "the new store loads (empty)");
    }

    #[test]
    fn rotation_writes_new_id_before_setting_the_file_aside() {
        let t = Temp::new();
        let old = installation(&t.0).unwrap();
        let ops = t.0.join("ops.json");
        std::fs::write(&ops, b"garbage").unwrap();
        // A directory at the target makes the rename fail.
        let aside = t.0.join("aside");
        std::fs::create_dir(&aside).unwrap();
        assert!(rotate(&t.0, &ops, &aside).is_err());
        assert_ne!(installation(&t.0).unwrap(), old, "new ID already written");
        assert!(ops.exists(), "bad file still in place; rotates again");
    }

    #[test]
    fn corrupt_op_store_rotates_installation() {
        rotates(b"this is not json");
    }

    #[test]
    fn future_schema_op_store_rotates_installation() {
        rotates(br#"{"schema":2,"grants":[],"rows":[]}"#);
    }

    #[test]
    fn oversize_op_store_rotates_installation() {
        rotates(&vec![b' '; 1024 * 1024 + 1]);
    }

    #[test]
    fn unreadable_helper_json_is_replaced() {
        let t = Temp::new();
        std::fs::write(helper_path(&t.0), b"{").unwrap();
        let a = installation(&t.0).unwrap();
        assert_eq!(installation(&t.0).unwrap(), a);
    }
}
