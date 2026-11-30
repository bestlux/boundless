//! Opt-in native target fixture with no file, text, or image drag formats.

use super::*;

const MARKER_BYTES: &[u8; 16] = b"BoundlessTarget!";

#[implement(IDataObject)]
struct MarkerData {
    format: u16,
}

impl MarkerData {
    fn format(&self) -> FORMATETC {
        FORMATETC {
            cfFormat: self.format,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        }
    }

    fn compatible(&self, format: *const FORMATETC) -> bool {
        if format.is_null() {
            return false;
        }
        let format = unsafe { &*format };
        format.cfFormat == self.format
            && format.dwAspect == DVASPECT_CONTENT.0
            && format.lindex == -1
            && format.tymed & TYMED_HGLOBAL.0 as u32 != 0
            && format.ptd.is_null()
    }
}

#[allow(non_snake_case)]
impl IDataObject_Impl for MarkerData_Impl {
    fn GetData(&self, format: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if !self.compatible(format) {
            return Err(DV_E_FORMATETC.into());
        }
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, MARKER_BYTES.len())? };
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            let error = windows::core::Error::from_thread();
            unsafe {
                let _ = GlobalFree(Some(handle));
            }
            return Err(error);
        }
        unsafe {
            std::ptr::copy_nonoverlapping(
                MARKER_BYTES.as_ptr(),
                pointer.cast(),
                MARKER_BYTES.len(),
            );
            let _ = GlobalUnlock(handle);
        }
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: handle },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn GetDataHere(
        &self,
        format: *const FORMATETC,
        _: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        if !self.compatible(format) {
            return Err(DV_E_FORMATETC.into());
        }
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        if self.compatible(format) {
            S_OK
        } else {
            DV_E_FORMATETC
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, output: *mut FORMATETC) -> HRESULT {
        if !output.is_null() {
            unsafe {
                (*output).ptd = std::ptr::null_mut();
            }
        }
        E_NOTIMPL
    }

    fn SetData(
        &self,
        _: *const FORMATETC,
        _: *const STGMEDIUM,
        _: BOOL,
    ) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> windows::core::Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        unsafe { SHCreateStdEnumFmtEtc(&[self.format()]) }
    }

    fn DAdvise(
        &self,
        _: *const FORMATETC,
        _: u32,
        _: Ref<IAdviseSink>,
    ) -> windows::core::Result<u32> {
        Err(E_NOTIMPL.into())
    }

    fn DUnadvise(&self, _: u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        Err(E_NOTIMPL.into())
    }
}

#[test]
#[ignore = "requires an explicit marker-only native target fixture and private helper protocol"]
fn receiver_for_native_target_fixture() -> Result<()> {
    // Reject an ordinary `--ignored` run before entering the helper, reading its
    // protocol, registering a format, or creating any OLE/native state.
    ensure!(
        std::env::var("BOUNDLESS_NATIVE_TARGET_FIXTURE").as_deref() == Ok("1"),
        "native target fixture requires explicit opt-in"
    );
    let format_id = uuid::Uuid::parse_str(
        &std::env::var("BOUNDLESS_NATIVE_TARGET_FIXTURE_FORMAT")
            .context("native target fixture format UUID is required")?,
    )
    .context("invalid native target fixture format UUID")?;

    receiver_helper_with_data(move |_path| {
        // Registering a private format name neither opens nor changes the system
        // clipboard. The fixture target matches this per-run UUID; no standard
        // content formats are offered.
        let name: Vec<u16> = format!("BoundlessNativeTargetFixture-{format_id}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let registered = unsafe {
            windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(name.as_ptr())
        };
        ensure!(
            (0xC000..=0xFFFF).contains(&registered),
            "could not register native target fixture marker format"
        );
        Ok(MarkerData {
            format: registered as u16,
        }
        .into())
    })
}
