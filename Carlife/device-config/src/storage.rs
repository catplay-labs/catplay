//! Descriptor-relative persistence. In M1/M2 every destination must live in /tmp.
use crate::AppResult;
use std::{
    ffi::{CString, OsStr},
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn cstr(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "persistence path contains NUL"))
}
fn checked_file(fd: libc::c_int) -> io::Result<File> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: this successful open returns a new descriptor owned by File.
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}
fn directory_at(parent: &File, name: &CString) -> io::Result<File> {
    checked_file(unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    })
}
fn check_ram(directory: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatfs(directory.as_raw_fd(), &mut stat) } < 0 {
            return Err(io::Error::last_os_error());
        }
        if stat.f_type as u64 != libc::TMPFS_MAGIC as u64 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "RAM-only persistence requires a tmpfs destination under /tmp",
            ));
        }
    }
    // Desktop tests may use the host /tmp filesystem; Linux devices require tmpfs.
    #[cfg(not(target_os = "linux"))]
    let _ = directory;
    Ok(())
}

/// Validate the existing canonical ancestor without creating a directory or file.
pub fn validate_path(path: &Path, ram_only: bool) -> AppResult<()> {
    resolved_parent(path, ram_only)?;
    Ok(())
}

fn resolved_parent(path: &Path, ram_only: bool) -> io::Result<(std::path::PathBuf, Vec<CString>, CString)> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "persistence path must be absolute without '..'",
        ));
    }
    let filename = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "persistence path requires a filename"))?;
    let mut ancestor = path.parent().unwrap().to_path_buf();
    let mut missing = Vec::new();
    let canonical = loop {
        match fs::canonicalize(&ancestor) {
            Ok(value) => break value,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(cstr(ancestor.file_name().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "no existing persistence ancestor")
                })?)?);
                ancestor.pop();
            }
            Err(error) => return Err(error),
        }
    };
    if ram_only && !canonical.starts_with(fs::canonicalize("/tmp")?) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "RAM-only persistence destination escapes canonical /tmp",
        ));
    }
    let existing = open_canonical_directory(&canonical)?;
    if ram_only {
        check_ram(&existing)?;
    }
    missing.reverse();
    Ok((canonical, missing, cstr(filename)?))
}

fn open_canonical_directory(path: &Path) -> io::Result<File> {
    let mut directory = File::open("/")?;
    for component in path.components() {
        if let Component::Normal(name) = component {
            directory = directory_at(&directory, &cstr(name)?)?;
        }
    }
    Ok(directory)
}

fn parent(path: &Path, ram_only: bool) -> io::Result<(File, CString)> {
    let (canonical, missing, filename) = resolved_parent(path, ram_only)?;
    let mut directory = open_canonical_directory(&canonical)?;
    if ram_only {
        check_ram(&directory)?;
    }
    for component in &missing {
        let result = unsafe { libc::mkdirat(directory.as_raw_fd(), component.as_ptr(), 0o700) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        } else {
            directory.sync_all()?;
        }
        directory = directory_at(&directory, component)?;
        if ram_only {
            check_ram(&directory)?;
        }
    }
    // /tmp itself is shared and must keep its sticky bit. Private store directories
    // are 0700, including an existing directory copied into /tmp before startup.
    use std::os::unix::fs::PermissionsExt;
    if (!missing.is_empty() || (canonical != fs::canonicalize("/tmp")? && canonical != Path::new("/")))
        && directory.metadata()?.permissions().mode() & 0o777 != 0o700
    {
        if unsafe { libc::fchmod(directory.as_raw_fd(), 0o700) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok((directory, filename))
}

fn read_at(directory: &File, name: &CString, limit: usize, ram_only: bool) -> io::Result<Option<Vec<u8>>> {
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error);
    }
    let file = checked_file(fd)?;
    if ram_only {
        check_ram(&file)?;
    }
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > limit as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "persistence file is not regular or exceeds size limit",
        ));
    }
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o777 != 0o600 {
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } < 0 {
            return Err(io::Error::last_os_error());
        }
        file.sync_all()?;
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "persistence file grew past size limit"));
    }
    Ok(Some(bytes))
}

pub fn read_if_exists(path: &Path, ram_only: bool, limit: usize) -> AppResult<Option<Vec<u8>>> {
    let (directory, filename) = parent(path, ram_only)?;
    read_at(&directory, &filename, limit, ram_only).map_err(|error| format!("read persistence {}: {error:?}", path.display()).into())
}

pub fn remove_if_exists(path: &Path, ram_only: bool) -> AppResult<bool> {
    let result = (|| -> io::Result<bool> {
        let (directory, filename) = parent(path, ram_only)?;
        if unsafe { libc::unlinkat(directory.as_raw_fd(), filename.as_ptr(), 0) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::NotFound {
                log::debug!("reset pairing file {}: already absent: {error}", path.display());
                return Ok(false);
            }
            return Err(error);
        }
        directory.sync_all()?;
        Ok(true)
    })();
    result.map_err(|error| format!("remove persistence {}: {error:?}", path.display()).into())
}

/// Sync a new 0600 file and atomically rename it, then sync its directory.
/// The caller serializes updates to one destination (HomeKit/LinkKeys do so).
pub fn atomic_write_if_changed(path: &Path, bytes: &[u8], ram_only: bool) -> AppResult<bool> {
    let result = (|| -> io::Result<bool> {
        let (directory, filename) = parent(path, ram_only)?;
        if read_at(&directory, &filename, bytes.len().max(1024 * 1024), ram_only)?.as_deref() == Some(bytes) {
            return Ok(false);
        }
        let temporary = CString::new(format!(
            ".lycarplay-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ))
        .unwrap();
        let mut file = checked_file(unsafe {
            libc::openat(
                directory.as_raw_fd(),
                temporary.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600,
            )
        })?;
        let update = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            if unsafe { libc::renameat(directory.as_raw_fd(), temporary.as_ptr(), directory.as_raw_fd(), filename.as_ptr()) } < 0 {
                return Err(io::Error::last_os_error());
            }
            directory.sync_all()
        })();
        if let Err(error) = update {
            // Rename may already have succeeded if directory fsync failed.
            if unsafe { libc::unlinkat(directory.as_raw_fd(), temporary.as_ptr(), 0) } < 0 {
                let cleanup = io::Error::last_os_error();
                if cleanup.kind() != io::ErrorKind::NotFound {
                    log::error!(
                        "remove failed persistence temporary for {}: {cleanup:?}; original={error:?}; backtrace={}",
                        path.display(),
                        std::backtrace::Backtrace::force_capture()
                    );
                }
            }
            return Err(error);
        }
        Ok(true)
    })();
    result.map_err(|error| format!("atomic persistence {}: {error:?}", path.display()).into())
}

#[cfg(test)]
#[path = "../tests/wireless_storage.rs"]
mod tests;
