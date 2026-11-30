//! Native format smoke check in a private window station. This process never
//! opens or reads the user's interactive clipboard or contacts any peer.
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    if std::env::args().any(|argument| argument == "--gdi-only") {
        return gdi_smoke();
    }
    use anyhow::{Context, ensure};
    use core_clipboard::{ClipboardPayload, images};
    use platform_windows::clipboard_backend::WindowsClipboardBackend;
    use windows_sys::Win32::{
        System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::{
            WINSTA_ACCESSCLIPBOARD, WINSTA_ACCESSGLOBALATOMS, WINSTA_CREATEDESKTOP,
            WINSTA_READATTRIBUTES,
        },
    };

    struct PrivateClipboard {
        original_station: HWINSTA,
        station: HWINSTA,
        original_desktop: HDESK,
        desktop: HDESK,
    }
    impl Drop for PrivateClipboard {
        fn drop(&mut self) {
            unsafe {
                SetThreadDesktop(self.original_desktop);
                SetProcessWindowStation(self.original_station);
                if !self.desktop.is_null() {
                    CloseDesktop(self.desktop);
                }
                CloseWindowStation(self.station);
            }
        }
    }
    let original_station = unsafe { GetProcessWindowStation() };
    let original_desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    // Microsoft restricts caller-chosen station names to administrators. An
    // unnamed CREATE_ONLY station permits a normal-user test and fails closed
    // if the logon-session-derived station already exists. Never open/reuse one.
    // https://learn.microsoft.com/windows/win32/api/winuser/nf-winuser-createwindowstationw
    let station_access = (WINSTA_ACCESSCLIPBOARD
        | WINSTA_ACCESSGLOBALATOMS
        | WINSTA_CREATEDESKTOP
        | WINSTA_READATTRIBUTES) as u32;
    let station =
        unsafe { CreateWindowStationW(std::ptr::null(), 1, station_access, std::ptr::null()) };
    ensure!(
        !station.is_null(),
        "private window station creation failed: {}",
        std::io::Error::last_os_error()
    );
    let mut isolation = PrivateClipboard {
        original_station,
        station,
        original_desktop,
        desktop: std::ptr::null_mut(),
    };
    ensure!(
        unsafe { SetProcessWindowStation(station) } != 0,
        "private window station activation failed"
    );
    isolation.desktop = unsafe {
        CreateDesktopW(
            windows_sys::core::w!("ClipboardSmoke"),
            std::ptr::null(),
            std::ptr::null(),
            0,
            0x01ff,
            std::ptr::null(),
        )
    };
    ensure!(
        !isolation.desktop.is_null(),
        "private desktop creation failed"
    );
    ensure!(
        unsafe { SetThreadDesktop(isolation.desktop) } != 0,
        "private desktop activation failed"
    );

    // An opaque 4K screenshot whose DIB is far above the old 8 MiB gate.
    let (width, height) = (3840u32, 2160u32);
    let mut dib = vec![0u8; 40 + (width * height * 4) as usize];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&width.to_le_bytes());
    dib[8..12].copy_from_slice(&height.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    for pixel in dib[40..].as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[37, 71, 141, 0]);
    }
    let png = images::png_from_native_dib(&dib)?;
    let mut backend = WindowsClipboardBackend;
    let payload = ClipboardPayload::Image(png.clone());
    backend.write_payload(&payload)?;
    let png_format = clipboard_win::register_format("PNG")
        .context("register PNG")?
        .get();
    for format in [png_format, 17, 8] {
        ensure!(
            clipboard_win::is_format_avail(format),
            "missing native image format {format}"
        );
    }
    let round_trip = backend.read_payload()?.context("image clipboard empty")?;
    ensure!(
        round_trip == payload,
        "PNG recapture must preserve exact encoded bytes"
    );
    {
        let _open = clipboard_win::Clipboard::new()
            .map_err(|e| anyhow::anyhow!("open private clipboard: {e}"))?;
        let mut native_dib = Vec::new();
        clipboard_win::raw::get_vec(8, &mut native_dib)
            .map_err(|e| anyhow::anyhow!("read private DIB: {e}"))?;
        let fallback = images::png_from_native_dib(&native_dib)?;
        ensure!(
            images::decode_image(&fallback)?.dimensions() == (width, height),
            "native DIB dimensions changed"
        );
    }
    {
        let _open = clipboard_win::Clipboard::new()
            .map_err(|e| anyhow::anyhow!("open private clipboard: {e}"))?;
        clipboard_win::raw::set(8, &dib)
            .map_err(|e| anyhow::anyhow!("publish private DIB: {e}"))?;
    }
    let ClipboardPayload::Image(fallback_png) =
        backend.read_payload()?.context("DIB clipboard empty")?
    else {
        anyhow::bail!("DIB was not captured as an image")
    };
    ensure!(
        images::decode_image(&fallback_png)?.dimensions() == (width, height),
        "DIB-only capture dimensions changed"
    );
    println!(
        "PASS: isolated native clipboard; 4K PNG publication and exact recapture; CF_DIBV5 and CF_DIB available; CF_DIB fallback capture; no interactive clipboard access"
    );
    Ok(())
}

#[cfg(windows)]
fn gdi_smoke() -> anyhow::Result<()> {
    use anyhow::ensure;
    use core_clipboard::images;
    use windows_sys::Win32::Graphics::Gdi::{
        BITMAP, BITMAPINFO, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, GetObjectW,
    };
    let mut bmp = vec![0u8; 58];
    bmp[0..2].copy_from_slice(b"BM");
    bmp[2..6].copy_from_slice(&58u32.to_le_bytes());
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&1u32.to_le_bytes());
    bmp[22..26].copy_from_slice(&1u32.to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    bmp[34..38].copy_from_slice(&4u32.to_le_bytes());
    bmp[54..57].copy_from_slice(&[37, 71, 141]);
    let png = images::png_from_native_bmp(&bmp)?;
    let decoded = images::decode_image(&png)?;
    let dib = images::dib_v5_from_rgba(&decoded)?;
    let mut bits = std::ptr::null_mut();
    let handle = unsafe {
        CreateDIBSection(
            std::ptr::null_mut(),
            dib.as_ptr().cast::<BITMAPINFO>(),
            DIB_RGB_COLORS,
            &mut bits,
            std::ptr::null_mut(),
            0,
        )
    };
    ensure!(
        !handle.is_null() && !bits.is_null(),
        "GDI rejected generated DIBV5: {}",
        std::io::Error::last_os_error()
    );
    struct BitmapGuard(windows_sys::Win32::Graphics::Gdi::HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            unsafe {
                DeleteObject(self.0);
            }
        }
    }
    let _guard = BitmapGuard(handle);
    let mut metadata: BITMAP = unsafe { std::mem::zeroed() };
    ensure!(
        unsafe {
            GetObjectW(
                handle,
                std::mem::size_of::<BITMAP>() as i32,
                (&mut metadata as *mut BITMAP).cast(),
            )
        } != 0,
        "GDI bitmap metadata unavailable"
    );
    ensure!(
        metadata.bmWidth == 1 && metadata.bmHeight == 1 && metadata.bmBitsPixel == 32,
        "GDI bitmap dimensions or depth changed"
    );
    unsafe {
        std::ptr::copy_nonoverlapping(dib[124..].as_ptr(), bits.cast::<u8>(), 4);
    }
    let native_pixel = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), 4) };
    ensure!(
        native_pixel == [37, 71, 141, 255],
        "GDI pixel order or alpha changed"
    );
    println!(
        "PASS: native GDI accepts generated DIBV5; dimensions, BGRA channel order and alpha preserved; PNG/BMP conversions validated; no clipboard access"
    );
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This native clipboard check requires Windows.");
}
