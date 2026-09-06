//! Read-only detection of other input-sharing applications in this session.

use anyhow::{Context, Result};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;

/// Process presence is a conflict warning, not proof that the other app is sharing input.
/// Helpers and Session 0 services alone do not mean the interactive application is running.
pub fn mouse_without_borders_running() -> Result<bool> {
    let session_id = crate::input::current_process_session_id()?;
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error()).context("snapshot input-sharing applications");
    }
    let snapshot = ProcessSnapshot(snapshot);
    let mut entry = unsafe { std::mem::zeroed::<PROCESSENTRY32W>() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut available = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    loop {
        if !available {
            let error = std::io::Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                Ok(false)
            } else {
                Err(error).context("enumerate input-sharing applications")
            };
        }
        let name_end = entry
            .szExeFile
            .iter()
            .position(|value| *value == 0)
            .unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..name_end]);
        if is_mouse_without_borders(&name) {
            let mut process_session = 0;
            if unsafe { ProcessIdToSessionId(entry.th32ProcessID, &mut process_session) } != 0
                && process_session == session_id
            {
                return Ok(true);
            }
        }
        available = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
}

fn is_mouse_without_borders(name: &str) -> bool {
    name.eq_ignore_ascii_case("MouseWithoutBorders.exe")
        || name.eq_ignore_ascii_case("PowerToys.MouseWithoutBorders.exe")
}

struct ProcessSnapshot(HANDLE);

impl Drop for ProcessSnapshot {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}
