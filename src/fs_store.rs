//! Layer 0: Cross-process file locking, atomic JSON persistence, SHA-256 checksums,
//! and zombie-free detached background process spawning.
//!
//! Depends only on std and crates (`L0` leaf).

use fd_lock::RwLock;
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::Builder;

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Non-blocking single-instance advisory file lock (`flock` on Unix, `LockFileEx` on Windows).
/// Explicitly unlocks on `Drop` (and kernel-releases if the holding process crashes).
pub struct ProcessFileLock {
    file: File,
}

impl ProcessFileLock {
    pub fn try_acquire(lock_path: &Path) -> Option<Self> {
        let file = open_lock_file(lock_path).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                return None;
            }
            Some(Self { file })
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
            };
            use windows_sys::Win32::System::IO::OVERLAPPED;

            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            let ok = unsafe {
                LockFileEx(
                    file.as_raw_handle() as _,
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut overlapped,
                )
            };
            if ok == 0 {
                return None;
            }
            Some(Self { file })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Some(Self { file })
        }
    }
}

impl Drop for ProcessFileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            unsafe {
                let _ = libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
            use windows_sys::Win32::System::IO::OVERLAPPED;

            let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
            unsafe {
                let _ = UnlockFileEx(self.file.as_raw_handle() as _, 0, 1, 0, &mut overlapped);
            }
        }
    }
}

fn open_lock_file(lock_path: &Path) -> Result<File, String> {
    if let Some(parent) = lock_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(lock_path)
        .map_err(|e| format!("failed to open lock '{}': {}", lock_path.display(), e))
}

fn lock_path_for_target(target_path: &Path) -> PathBuf {
    let mut os = target_path.as_os_str().to_os_string();
    os.push(".lock");
    PathBuf::from(os)
}

/// Execute `f` while holding a blocking cross-process exclusive file lock for `target_path`.
pub fn with_exclusive_lock<R>(
    target_path: &Path,
    f: impl FnOnce() -> Result<R, String>,
) -> Result<R, String> {
    let lock_path = lock_path_for_target(target_path);
    let file = open_lock_file(&lock_path)?;
    let mut rw = RwLock::new(file);
    let _guard = rw
        .write()
        .map_err(|e| format!("failed acquiring lock '{}': {}", lock_path.display(), e))?;
    f()
}

pub fn read_json_strict<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {}", path.display(), e))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in '{}': {}", path.display(), e))
}

pub fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> T {
    if !path.exists() {
        return T::default();
    }
    read_json_strict(path).unwrap_or_default()
}

/// Atomically serialize `value` as pretty JSON into a unique sibling temp file and persist over `path`.
pub fn write_json_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    owner_only: bool,
) -> Result<(), String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create '{}': {}", parent.display(), e))?;
    #[cfg(unix)]
    if owner_only {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    let mut serialized = serde_json::to_string_pretty(value)
        .map_err(|e| format!("failed to serialize '{}': {}", path.display(), e))?;
    serialized.push('\n');

    let prefix = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state.json");
    let mut tmp = Builder::new()
        .prefix(&format!(".{}.tmp.", prefix))
        .tempfile_in(parent)
        .map_err(|e| format!("failed creating temp file in '{}': {}", parent.display(), e))?;

    #[cfg(unix)]
    if owner_only {
        use std::os::unix::fs::PermissionsExt;
        let _ = tmp
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = owner_only;

    tmp.write_all(serialized.as_bytes())
        .and_then(|_| tmp.flush())
        .map_err(|e| format!("failed writing temp file for '{}': {}", path.display(), e))?;

    tmp.persist(path)
        .map(|_| ())
        .map_err(|e| format!("failed persisting '{}': {}", path.display(), e.error))
}

/// Perform a race-free cross-process read-modify-write cycle on a JSON state file.
pub fn update_json_locked<T, R>(
    path: &Path,
    owner_only: bool,
    mutate: impl FnOnce(&mut T) -> Result<R, String>,
) -> Result<R, String>
where
    T: Serialize + DeserializeOwned + Default,
{
    with_exclusive_lock(path, || {
        let mut state: T = if path.exists() {
            read_json_strict(path).unwrap_or_default()
        } else {
            T::default()
        };
        let out = mutate(&mut state)?;
        write_json_atomic(path, &state, owner_only)?;
        Ok(out)
    })
}

/// Spawn a quiet background process without flashing a console window on Windows,
/// reaping its exit status on a lightweight thread so long-lived daemons never leave zombies.
pub fn spawn_detached(exe: &Path, args: &[&str]) -> bool {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    match cmd.spawn() {
        Ok(mut child) => {
            thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

pub fn sha256_bytes_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    hex_lower(&digest)
}

pub fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|e| format!("failed to open '{}' for SHA-256: {}", path.display(), e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("failed reading '{}': {}", path.display(), e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

pub fn parse_expected_sha256(sums_text: &str, asset_name: &str) -> Result<String, String> {
    for raw_line in sums_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(hash_tok), Some(file_tok)) = (parts.next(), parts.next()) else {
            continue;
        };
        let clean_name = file_tok
            .trim_start_matches('*')
            .trim_start_matches("./")
            .trim();
        if clean_name == asset_name {
            if hash_tok.len() != 64 || !hash_tok.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(format!(
                    "malformed SHA-256 digest '{}' for '{}' in SHA256SUMS.txt",
                    hash_tok, asset_name
                ));
            }
            return Ok(hash_tok.to_ascii_lowercase());
        }
    }
    Err(format!(
        "asset '{}' was not found in SHA256SUMS.txt",
        asset_name
    ))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct CounterDoc {
        count: u32,
        flag: bool,
    }

    #[test]
    fn sha256_matches_nist_vectors_and_sums_parser_works() {
        assert_eq!(
            sha256_bytes_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let sample = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *./gemini-unbox-x86_64-pc-windows-msvc.exe\n";
        assert_eq!(
            parse_expected_sha256(sample, "gemini-unbox-x86_64-pc-windows-msvc.exe").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn locked_atomic_json_prevents_concurrent_lost_updates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");

        let mut handles = Vec::new();
        for i in 0..8 {
            let p = path.clone();
            handles.push(thread::spawn(move || {
                update_json_locked(&p, true, |doc: &mut CounterDoc| {
                    doc.count += 1;
                    if i == 3 {
                        doc.flag = true;
                    }
                    Ok(())
                })
                .unwrap();
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        let final_doc: CounterDoc = read_json_strict(&path).unwrap();
        assert_eq!(final_doc.count, 8);
        assert!(final_doc.flag);
    }

    #[test]
    fn process_file_lock_blocks_second_concurrent_holder() {
        let dir = tempfile::tempdir().unwrap();
        let lock_file = dir.path().join("singleton.lock");
        let first = ProcessFileLock::try_acquire(&lock_file);
        assert!(first.is_some());
        assert!(ProcessFileLock::try_acquire(&lock_file).is_none());
        drop(first);
        assert!(ProcessFileLock::try_acquire(&lock_file).is_some());
    }
}
