//! Explicit native OLE fixture host. Its helper always attaches to a new private
//! desktop, never switches the input desktop, and never injects input.

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use windows::{
        Win32::System::StationsAndDesktops::{
            CreateDesktopW, DESKTOP_CONTROL_FLAGS, DESKTOP_CREATEWINDOW, DESKTOP_READOBJECTS,
            DESKTOP_WRITEOBJECTS, SetThreadDesktop,
        },
        core::PCWSTR,
    };

    let name: Vec<u16> = format!("BoundlessOleFixture{}", uuid::Uuid::new_v4())
        .encode_utf16()
        .chain([0])
        .collect();
    let desktop = unsafe {
        CreateDesktopW(
            PCWSTR(name.as_ptr()),
            None,
            None,
            DESKTOP_CONTROL_FLAGS(0),
            DESKTOP_CREATEWINDOW.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0,
            None,
        )?
    };
    // No SwitchDesktop access is requested. OS process teardown closes this
    // desktop even if an intentionally blocked OLE fixture is forcibly retired.
    unsafe {
        SetThreadDesktop(desktop)?;
    }
    anyhow::ensure!(
        platform_windows::shell_drag::run_helper_if_requested()?,
        "this fixture requires the private shell-drag helper protocol"
    );
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
