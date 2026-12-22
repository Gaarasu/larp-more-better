//! Test-only: an NTFS junction made in this process, with no child process.
//!
//! The tests used `cmd /c mklink /J`, which needs Windows to start `cmd` and
//! fails when it cannot (exit codes 0xC0000142 and 0xC000012D under memory
//! pressure). This writes the mount-point reparse data itself. Included by
//! `#[path]` into the library's and the binary's test builds, which compile
//! it once each.

use anyhow::{Context, Result, ensure};
use std::{
    fs,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, GENERIC_WRITE},
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, MAXIMUM_REPARSE_DATA_BUFFER_SIZE,
            OPEN_EXISTING,
        },
        System::{
            IO::DeviceIoControl, Ioctl::FSCTL_SET_REPARSE_POINT,
            SystemServices::IO_REPARSE_TAG_MOUNT_POINT,
        },
    },
    core::HSTRING,
};

const REPARSE_POINT_ATTRIBUTE: u32 = 0x400;
/// ULONG tag, USHORT data length, USHORT reserved (`REPARSE_DATA_BUFFER`).
const HEADER: usize = 8;
/// The four USHORT offsets and lengths of `MountPointReparseBuffer`.
const MOUNT_POINT_FIELDS: usize = 8;

/// `target` as the NT path a mount point stores: `\??\C:\dir`, backslashes only.
fn nt_path(target: &Path) -> Result<Vec<u16>> {
    ensure!(
        target.is_absolute(),
        "a junction target must be absolute: {target:?}"
    );
    let text = target
        .to_str()
        .context("a junction target must be Unicode")?;
    let text = text.replace('/', "\\");
    let plain = text.strip_prefix(r"\\?\").unwrap_or(&text);
    ensure!(
        !plain.starts_with(r"UNC\") && !plain.starts_with(r"\\"),
        "not a local path: {text}"
    );
    Ok(format!(r"\??\{}", plain.trim_end_matches('\\'))
        .encode_utf16()
        .collect())
}

/// The reparse buffer for a junction to `target`: the substitute name is the
/// NT path and the print name the Win32 path, each followed by a NUL, with
/// the offsets and lengths in bytes (`REPARSE_DATA_BUFFER`, mount point).
fn mount_point_buffer(target: &Path) -> Result<Vec<u8>> {
    let substitute = nt_path(target)?;
    let print = &substitute[4..];
    let (sub_bytes, print_bytes) = (substitute.len() * 2, print.len() * 2);
    let data = MOUNT_POINT_FIELDS + sub_bytes + 2 + print_bytes + 2;
    ensure!(
        HEADER + data <= MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize,
        "target path too long"
    );
    let mut buffer = Vec::with_capacity(HEADER + data);
    buffer.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buffer.extend((data as u16).to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend(0u16.to_le_bytes());
    buffer.extend((sub_bytes as u16).to_le_bytes());
    buffer.extend(((sub_bytes + 2) as u16).to_le_bytes());
    buffer.extend((print_bytes as u16).to_le_bytes());
    for unit in substitute.iter().chain(&[0]).chain(print).chain(&[0]) {
        buffer.extend(unit.to_le_bytes());
    }
    debug_assert_eq!(buffer.len(), HEADER + data);
    Ok(buffer)
}

fn names(dir: &Path) -> Result<Vec<std::ffi::OsString>> {
    let mut names = fs::read_dir(dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    Ok(names)
}

/// Makes `path`, a new directory, a junction to the existing directory
/// `target`, then checks that it is one: a reparse point whose destination
/// is `target` and through which `target`'s entries are seen.
pub fn make(target: &Path, path: &Path) -> Result<()> {
    ensure!(
        target.is_dir(),
        "junction target is not a directory: {target:?}"
    );
    let buffer = mount_point_buffer(target)?;
    fs::create_dir(path)?;
    if let Err(error) = set_reparse_point(path, &buffer) {
        let _ = fs::remove_dir(path);
        return Err(error);
    }
    let attributes = fs::symlink_metadata(path)?.file_attributes();
    ensure!(
        attributes & REPARSE_POINT_ATTRIBUTE != 0,
        "{path:?} is not a reparse point"
    );
    let (seen, wanted): (PathBuf, PathBuf) = (fs::read_link(path)?, target.into());
    let plain = |p: &Path| fs::canonicalize(p).map(|p| p.to_string_lossy().to_lowercase());
    ensure!(
        plain(&seen)? == plain(&wanted)?,
        "{path:?} points to {seen:?}, not {target:?}"
    );
    ensure!(
        names(path)? == names(target)?,
        "{path:?} does not show the entries of {target:?}"
    );
    Ok(())
}

fn set_reparse_point(path: &Path, buffer: &[u8]) -> Result<()> {
    let wide = HSTRING::from_wide(&path.as_os_str().encode_wide().collect::<Vec<u16>>());
    // SAFETY: opens the existing empty directory `path` for writing without
    // following reparse points; the handle is closed below on every path.
    let handle = unsafe {
        CreateFileW(
            &wide,
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }?;
    // SAFETY: `handle` is open; `buffer` is a complete REPARSE_DATA_BUFFER of
    // the length passed, read only by this call; no output buffer is used.
    let set = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            Some(buffer.as_ptr().cast()),
            buffer.len() as u32,
            None,
            0,
            None,
            None,
        )
    };
    // SAFETY: closes the handle opened above, once.
    unsafe { CloseHandle(handle) }?;
    Ok(set?)
}
