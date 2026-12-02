//! Single-file Explorer clipboard integration in the unelevated user session.
use anyhow::{Result, bail};
use std::{fs::File, os::windows::io::AsRawHandle, path::PathBuf};

const CF_HDROP: u32 = 15;
const MAX_HDROP_BYTES: usize = 128 * 1024;
const RECEIPT_FORMAT: &str = "Boundless.ReceivedFile.v1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileSelection {
    None,
    Single(PathBuf),
    Unsupported(&'static str),
}

pub fn sequence_number() -> Option<u64> {
    clipboard_win::seq_num().map(|value| u64::from(value.get()))
}

pub fn read_selection() -> Result<(u64, FileSelection)> {
    read_selection_inner(None)
}

pub fn read_selection_at_sequence(expected: u64) -> Result<(u64, FileSelection)> {
    read_selection_inner(Some(expected))
}

fn read_selection_inner(expected: Option<u64>) -> Result<(u64, FileSelection)> {
    let _guard =
        clipboard_win::Clipboard::new_attempts(1).map_err(|_| anyhow::anyhow!("clipboard_busy"))?;
    let sequence = sequence_number().ok_or_else(|| anyhow::anyhow!("clipboard_unavailable"))?;
    crate::clipboard_backend::validate_observed_sequence(expected, sequence)?;
    let marker = clipboard_win::register_format(RECEIPT_FORMAT)
        .ok_or_else(|| anyhow::anyhow!("clipboard_format_unavailable"))?
        .get();
    if clipboard_win::is_format_avail(marker) || !clipboard_win::is_format_avail(CF_HDROP) {
        return Ok((sequence, FileSelection::None));
    }
    if let Some(effect) = clipboard_win::register_format("Preferred DropEffect")
        && clipboard_win::is_format_avail(effect.get())
    {
        let mut bytes = [0; 4];
        if clipboard_win::raw::get(effect.get(), &mut bytes).ok() == Some(4)
            && u32::from_le_bytes(bytes) & 2 != 0
        {
            return Ok((sequence, FileSelection::Unsupported("copy_only")));
        }
    }
    let size = clipboard_win::size(CF_HDROP)
        .map(|value| value.get())
        .unwrap_or(0);
    if !(22..=MAX_HDROP_BYTES).contains(&size) {
        return Ok((sequence, FileSelection::Unsupported("file_list_too_large")));
    }
    let mut bytes = vec![0; size];
    clipboard_win::raw::get(CF_HDROP, &mut bytes)
        .map_err(|_| anyhow::anyhow!("file_list_unavailable"))?;
    Ok((sequence, parse_hdrop(&bytes)))
}

fn parse_hdrop(bytes: &[u8]) -> FileSelection {
    if bytes.len() < 22 || bytes.len() > MAX_HDROP_BYTES {
        return FileSelection::Unsupported("invalid_file_list");
    }
    let offset = u32::from_le_bytes(bytes[0..4].try_into().expect("four bytes")) as usize;
    let wide = u32::from_le_bytes(bytes[16..20].try_into().expect("four bytes"));
    if wide == 0
        || offset < 20
        || offset > bytes.len().saturating_sub(4)
        || !offset.is_multiple_of(2)
    {
        return FileSelection::Unsupported("unsupported_file_list");
    }
    let (pairs, _) = bytes[offset..].as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().copied().map(u16::from_le_bytes).collect();
    let Some(end) = units.iter().position(|unit| *unit == 0) else {
        return FileSelection::Unsupported("invalid_file_list");
    };
    if end == 0 || end > 32767 || units.get(end + 1) != Some(&0) {
        return FileSelection::Unsupported("single_file_only");
    }
    let Ok(path) = String::from_utf16(&units[..end]) else {
        return FileSelection::Unsupported("unsupported_file_name");
    };
    if !is_local_dos_path(&path) {
        return FileSelection::Unsupported("network_files_unsupported");
    }
    FileSelection::Single(PathBuf::from(path))
}

fn is_local_dos_path(path: &str) -> bool {
    let value = path.strip_prefix(r"\\?\").unwrap_or(path).as_bytes();
    value.len() > 3
        && value[0].is_ascii_alphabetic()
        && value[1] == b':'
        && matches!(value[2], b'\\' | b'/')
        && !value[3..].contains(&b':')
        && !path.contains('\0')
}

/// Validate the actual opened source, including mapped drives and reparse targets.
/// The caller opens the handle under its selected-user authority before calling.
pub fn validate_local_file_handle(file: &File) -> Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetFinalPathNameByHandleW};
    let mut buffer = vec![0u16; 32768];
    // SAFETY: the borrowed File handle remains open and buffer covers the stated capacity.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    };
    if length == 0 || length as usize >= buffer.len() {
        bail!("source_location_unavailable");
    }
    let path = String::from_utf16(&buffer[..length as usize])
        .map_err(|_| anyhow::anyhow!("unsupported_file_name"))?;
    if !is_local_dos_path(&path) {
        bail!("network_files_unsupported");
    }
    let dos = path.strip_prefix(r"\\?\").unwrap_or(&path);
    let root: Vec<u16> = dos[..3].encode_utf16().chain(Some(0)).collect();
    // DRIVE_FIXED=3, DRIVE_REMOVABLE=2 and DRIVE_CDROM=5 are local sources.
    if !matches!(unsafe { GetDriveTypeW(root.as_ptr()) }, 2 | 3 | 5) {
        bail!("network_files_unsupported");
    }
    Ok(())
}

/// Compare under the clipboard lock, then publish COPY-only HDROP with echo marker.
/// A newer local copy always wins. No path is opened here and files are never launched.
pub fn publish_received_file(
    path: &str,
    expected_sequence: u64,
    authorize: impl Fn() -> Result<()>,
) -> Result<u64> {
    if !is_local_dos_path(path) {
        bail!("invalid_received_file");
    }
    let owner = crate::clipboard_backend::ClipboardOwner::new()?;
    let _guard = clipboard_win::Clipboard::new_attempts_for(owner.0, 1)
        .map_err(|_| anyhow::anyhow!("clipboard_busy"))?;
    if sequence_number() != Some(expected_sequence) {
        bail!("newer_clipboard_preserved");
    }
    let marker = clipboard_win::register_format(RECEIPT_FORMAT)
        .ok_or_else(|| anyhow::anyhow!("clipboard_format_unavailable"))?
        .get();
    let effect = clipboard_win::register_format("Preferred DropEffect")
        .ok_or_else(|| anyhow::anyhow!("clipboard_format_unavailable"))?
        .get();
    crate::clipboard_backend::clear_clipboard_guarded(&authorize, || {
        clipboard_win::raw::empty().map_err(|_| anyhow::anyhow!("clipboard_write_failed"))
    })?;
    clipboard_win::raw::set_without_clear(marker, b"received")
        .map_err(|_| anyhow::anyhow!("clipboard_write_failed"))?;
    clipboard_win::raw::set_file_list_with(&[path], clipboard_win::options::NoClear)
        .map_err(|_| anyhow::anyhow!("clipboard_write_failed"))?;
    clipboard_win::raw::set_without_clear(effect, &1u32.to_le_bytes())
        .map_err(|_| anyhow::anyhow!("clipboard_write_failed"))?;
    sequence_number().ok_or_else(|| anyhow::anyhow!("clipboard_unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(paths: &[&str]) -> Vec<u8> {
        let mut bytes = vec![0; 20];
        bytes[0..4].copy_from_slice(&20u32.to_le_bytes());
        bytes[16..20].copy_from_slice(&1u32.to_le_bytes());
        for path in paths {
            for unit in path.encode_utf16().chain(Some(0)) {
                bytes.extend(unit.to_le_bytes());
            }
        }
        bytes.extend(0u16.to_le_bytes());
        bytes
    }
    #[test]
    fn explorer_single_unicode_file_and_bounded_failures() {
        assert_eq!(
            parse_hdrop(&fixture(&[r"C:\Users\Alice\文.png"])),
            FileSelection::Single(PathBuf::from(r"C:\Users\Alice\文.png"))
        );
        assert_eq!(
            parse_hdrop(&fixture(&[r"C:\one", r"C:\two"])),
            FileSelection::Unsupported("single_file_only")
        );
        assert_eq!(
            parse_hdrop(&fixture(&[r"\\server\share\file"])),
            FileSelection::Unsupported("network_files_unsupported")
        );
        assert_eq!(
            parse_hdrop(&fixture(&[r"C:\file.txt:hidden"])),
            FileSelection::Unsupported("network_files_unsupported")
        );
        let mut bad = fixture(&[r"C:\file"]);
        bad[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            parse_hdrop(&bad),
            FileSelection::Unsupported("unsupported_file_list")
        );
    }
}
