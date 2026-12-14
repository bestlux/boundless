use anyhow::{Context, Result};
use core_clipboard::{ClipboardPayload, images};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::Gdi::{BITMAP, GetObjectW},
    System::{DataExchange::GetClipboardData, Memory::GlobalSize},
    UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE},
};

mod change_listener;
pub use change_listener::ClipboardChangeListener;

/// The native clipboard changed after the broker observed its sequence.
#[derive(Debug)]
pub struct ClipboardSequenceChanged;

impl std::fmt::Display for ClipboardSequenceChanged {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("newer_clipboard_preserved")
    }
}

impl std::error::Error for ClipboardSequenceChanged {}

pub struct WindowsClipboardBackend;

impl WindowsClipboardBackend {
    pub fn sequence_number(&mut self) -> Option<u64> {
        clipboard_win::seq_num().map(|num| num.get() as u64)
    }

    pub fn read_payload(&mut self) -> Result<Option<ClipboardPayload>> {
        self.read_payload_inner(None)
    }

    /// Read only the value for which the broker obtained capture authority.
    pub fn read_payload_at_sequence(&mut self, expected: u64) -> Result<Option<ClipboardPayload>> {
        self.read_payload_inner(Some(expected))
    }

    fn read_payload_inner(&mut self, expected: Option<u64>) -> Result<Option<ClipboardPayload>> {
        use clipboard_win::{Format, formats};
        enum Captured {
            Png(Vec<u8>),
            Dib(Vec<u8>),
            Bmp(Vec<u8>),
            Text(String),
            None,
        }
        // Copy one consistent native value while open; release the clipboard
        // before any potentially expensive compression or decoding.
        let captured = {
            let _clipboard = clipboard_win::Clipboard::new_attempts(3)
                .map_err(|error| anyhow::anyhow!("clipboard is busy: {error}"))?;
            if expected.is_some() {
                checked_clipboard_sequence(expected)?;
            }
            let png_format = png_format()?;
            if clipboard_win::is_format_avail(15) {
                // Explorer selections belong exclusively to the file broker.
                Captured::None
            } else if clipboard_win::is_format_avail(png_format) {
                Captured::Png(read_bounded_raw(
                    png_format,
                    images::MAX_ENCODED_IMAGE_BYTES,
                    false,
                )?)
            } else if clipboard_win::is_format_avail(17) {
                Captured::Dib(read_bounded_raw(17, images::MAX_NATIVE_BITMAP_BYTES, true)?)
            } else if clipboard_win::is_format_avail(8) {
                Captured::Dib(read_bounded_raw(8, images::MAX_NATIVE_BITMAP_BYTES, true)?)
            } else if formats::Bitmap.is_format_avail() {
                // CF_BITMAP is a GDI handle, never a GlobalSize allocation.
                let handle = unsafe { GetClipboardData(2) };
                let mut bitmap: BITMAP = unsafe { std::mem::zeroed() };
                if handle.is_null()
                    || unsafe {
                        GetObjectW(
                            handle,
                            std::mem::size_of::<BITMAP>() as i32,
                            (&mut bitmap as *mut BITMAP).cast(),
                        )
                    } == 0
                {
                    anyhow::bail!("clipboard bitmap metadata unavailable");
                }
                if bitmap.bmWidth <= 0
                    || bitmap.bmHeight <= 0
                    || bitmap.bmPlanes != 1
                    || !matches!(bitmap.bmBitsPixel, 1 | 4 | 8 | 16 | 24 | 32)
                {
                    return Err(images::ImageValidationError::InvalidImage.into());
                }
                images::validate_dimensions(bitmap.bmWidth as u32, bitmap.bmHeight.unsigned_abs())?;
                Captured::Bmp(
                    clipboard_win::get(formats::Bitmap).map_err(|error| {
                        anyhow::anyhow!("clipboard bitmap read failed: {error}")
                    })?,
                )
            } else if formats::Unicode.is_format_avail() {
                let max_text = core_clipboard::ClipboardPolicy::default().max_text_bytes;
                let handle = unsafe { GetClipboardData(13) };
                let size = if handle.is_null() {
                    0
                } else {
                    unsafe { GlobalSize(handle) }
                };
                if size > (max_text + 1) * 2 {
                    return Err(core_clipboard::ClipboardPolicyError::TextTooLarge {
                        size,
                        limit: max_text,
                    }
                    .into());
                }
                Captured::Text(
                    clipboard_win::get(formats::Unicode)
                        .map_err(|error| anyhow::anyhow!("clipboard text read failed: {error}"))?,
                )
            } else {
                Captured::None
            }
        };
        Ok(match captured {
            Captured::Png(bytes) => {
                // Validate compressed pixels too, retaining the exact PNG to
                // preserve alpha, avoid expansion and keep echo hashes stable.
                images::decode_image(&bytes)?;
                Some(ClipboardPayload::Image(bytes))
            }
            Captured::Dib(bytes) => Some(ClipboardPayload::Image(images::png_from_native_dib(
                &bytes,
            )?)),
            Captured::Bmp(bytes) => Some(ClipboardPayload::Image(images::png_from_native_bmp(
                &bytes,
            )?)),
            Captured::Text(text) => Some(ClipboardPayload::Text(text)),
            Captured::None => None,
        })
    }

    pub fn write_payload(&mut self, payload: &ClipboardPayload) -> Result<()> {
        self.write_payload_guarded(payload, None, || Ok(()))
            .map(|_| ())
    }

    /// Check current broker/clipboard authority after decoding, while holding
    /// OpenClipboard, immediately before the first clipboard mutation.
    pub fn write_payload_guarded(
        &mut self,
        payload: &ClipboardPayload,
        expected_sequence: Option<u64>,
        authorize: impl Fn() -> Result<()>,
    ) -> Result<(u64, u64)> {
        core_clipboard::validate_payload(core_clipboard::ClipboardPolicy::default(), payload)?;
        match payload {
            ClipboardPayload::Text(text) => {
                let owner = ClipboardOwner::new()?;
                let _clipboard = clipboard_win::Clipboard::new_attempts_for(owner.0, 3)
                    .map_err(|error| anyhow::anyhow!("clipboard is busy: {error}"))?;
                let before = checked_clipboard_sequence(expected_sequence)?;
                clear_clipboard_guarded(&authorize, || {
                    clipboard_win::raw::empty()
                        .map_err(|error| anyhow::anyhow!("clipboard clear failed: {error}"))
                })?;
                clipboard_win::raw::set_string_with(text, clipboard_win::options::NoClear)
                    .map_err(|error| anyhow::anyhow!("clipboard text write failed: {error}"))?;
                Ok((before, checked_clipboard_sequence(None)?))
            }
            ClipboardPayload::Image(bytes) => {
                let decoded = images::decode_image(bytes)?;
                let png = if bytes.starts_with(images::PNG_SIGNATURE) {
                    bytes.clone()
                } else {
                    images::encode_png(&decoded)?
                };
                let mut dib = images::dib_v5_from_rgba(&decoded)?;
                drop(decoded);
                let png_format = png_format()?;
                let owner = ClipboardOwner::new()?;
                let _clipboard = clipboard_win::Clipboard::new_attempts_for(owner.0, 3)
                    .map_err(|error| anyhow::anyhow!("clipboard is busy: {error}"))?;
                let before = checked_clipboard_sequence(expected_sequence)?;
                clear_clipboard_guarded(&authorize, || {
                    clipboard_win::raw::empty()
                        .map_err(|error| anyhow::anyhow!("clipboard clear failed: {error}"))
                })?;
                clipboard_win::raw::set_without_clear(png_format, &png)
                    .map_err(|error| anyhow::anyhow!("clipboard PNG write failed: {error}"))?;
                clipboard_win::raw::set_without_clear(17, &dib)
                    .map_err(|error| anyhow::anyhow!("clipboard DIBV5 write failed: {error}"))?;
                // Explicit CF_DIB fallback for applications that ask for the
                // traditional bitmap format. PNG/DIBV5 retain alpha; this RGB
                // fallback composites transparency on white.
                dib.drain(40..124);
                dib[0..4].copy_from_slice(&40u32.to_le_bytes());
                dib[16..20].fill(0);
                for pixel in dib[40..].as_chunks_mut::<4>().0 {
                    let alpha = u32::from(pixel[3]);
                    for channel in &mut pixel[..3] {
                        *channel =
                            ((u32::from(*channel) * alpha + 255 * (255 - alpha) + 127) / 255) as u8;
                    }
                    pixel[3] = 0;
                }
                clipboard_win::raw::set_without_clear(8, &dib)
                    .map_err(|error| anyhow::anyhow!("clipboard DIB write failed: {error}"))?;
                Ok((before, checked_clipboard_sequence(None)?))
            }
        }
    }
}

fn checked_clipboard_sequence(expected: Option<u64>) -> Result<u64> {
    let current =
        crate::shell_clipboard::sequence_number().context("clipboard observation unavailable")?;
    validate_observed_sequence(expected, current)
}

pub(crate) fn validate_observed_sequence(expected: Option<u64>, current: u64) -> Result<u64> {
    if expected.is_some_and(|expected| current != expected) {
        return Err(ClipboardSequenceChanged.into());
    }
    Ok(current)
}

pub(crate) fn clear_clipboard_guarded(
    authorize: &impl Fn() -> Result<()>,
    clear: impl FnOnce() -> Result<()>,
) -> Result<()> {
    authorize()?;
    clear()?;
    // EmptyClipboard synchronously notifies the previous owner. A blocked
    // callback may outlive this job's lease; recheck before publishing data.
    authorize()
}

pub(crate) struct ClipboardOwner(pub(crate) HWND);

impl ClipboardOwner {
    pub(crate) fn new() -> Result<Self> {
        let window = unsafe {
            CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                windows_sys::core::w!("Boundless clipboard"),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if window.is_null() {
            anyhow::bail!(
                "clipboard owner creation failed: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(Self(window))
    }
}

impl Drop for ClipboardOwner {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

fn png_format() -> Result<u32> {
    clipboard_win::register_format("PNG")
        .map(|value| value.get())
        .context("clipboard PNG registration failed")
}

fn read_bounded_raw(format: u32, limit: usize, bitmap: bool) -> Result<Vec<u8>> {
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        anyhow::bail!("clipboard data unavailable");
    }
    // Only HGLOBAL-backed registered PNG/DIB formats reach this function.
    let size = unsafe { GlobalSize(handle) };
    if size > limit {
        return Err(if bitmap {
            images::ImageValidationError::DimensionsTooLarge
        } else {
            images::ImageValidationError::EncodedTooLarge
        }
        .into());
    }
    let mut bytes = vec![0; size];
    let read = clipboard_win::raw::get(format, &mut bytes)
        .map_err(|error| anyhow::anyhow!("clipboard format read failed: {error}"))?;
    bytes.truncate(read);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_observation_accepts_only_the_authorized_value_including_at_wraparound() {
        let stale = validate_observed_sequence(Some(u32::MAX.into()), 1).unwrap_err();
        assert!(stale.is::<ClipboardSequenceChanged>());
        assert_eq!(validate_observed_sequence(Some(1), 1).unwrap(), 1);
        assert_eq!(validate_observed_sequence(None, 1).unwrap(), 1);
    }

    #[test]
    fn old_owner_callback_cannot_authorize_publication_after_revocation() {
        let live = std::cell::Cell::new(true);
        let cleared = std::cell::Cell::new(false);
        let published = std::cell::Cell::new(false);
        let replacement = || -> Result<()> {
            clear_clipboard_guarded(
                &|| {
                    anyhow::ensure!(live.get(), "revoked");
                    Ok(())
                },
                || {
                    // Model the old owner's synchronous WM_DESTROYCLIPBOARD
                    // callback returning after the broker revoked its lease.
                    cleared.set(true);
                    live.set(false);
                    Ok(())
                },
            )?;
            published.set(true);
            Ok(())
        };
        assert!(replacement().is_err());
        assert!(cleared.get());
        assert!(!published.get());
    }

    #[test]
    fn clipboard_owner_window_can_be_created_without_opening_the_clipboard() {
        let owner = ClipboardOwner::new().expect("create hidden clipboard owner");
        assert!(!owner.0.is_null());
        assert_ne!(
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(owner.0) },
            0
        );
        let handle = owner.0;
        drop(owner);
        assert_eq!(
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindow(handle) },
            0
        );
    }
}
