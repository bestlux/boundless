use super::ClipboardOwner;
use anyhow::{Context, Result};
use std::{
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::DataExchange::{AddClipboardFormatListener, RemoveClipboardFormatListener},
    UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PostMessageW, WM_CLIPBOARDUPDATE, WM_NULL,
    },
};

/// Signals native clipboard changes without opening the clipboard. The callback
/// runs on the window's message thread and should only wake its consumer.
pub struct ClipboardChangeListener {
    hwnd: isize,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ClipboardChangeListener {
    pub fn start(notify: impl Fn() + Send + 'static) -> Result<Self> {
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_stopping = stopping.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("boundless-clipboard-listener".into())
            .spawn(move || {
                let window = match ListenerWindow::register() {
                    Ok(window) => window,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                        return;
                    }
                };
                let hwnd = window.owner.0;
                if ready_tx.send(Ok(hwnd as isize)).is_err() {
                    return;
                }
                let mut message = MSG::default();
                while !thread_stopping.load(Ordering::Acquire) {
                    if unsafe { GetMessageW(&mut message, ptr::null_mut(), 0, 0) } <= 0 {
                        break;
                    }
                    if message.hwnd == hwnd && message.message == WM_CLIPBOARDUPDATE {
                        notify();
                    } else {
                        unsafe { DispatchMessageW(&message) };
                    }
                }
            })
            .context("start clipboard notification thread")?;
        let hwnd = ready_rx.recv().context("clipboard listener startup")??;
        Ok(Self {
            hwnd,
            stopping,
            thread: Some(thread),
        })
    }
}

impl Drop for ClipboardChangeListener {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Wake an idle GetMessageW. A full queue already has work to wake it.
        unsafe { PostMessageW(self.hwnd as HWND, WM_NULL, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct ListenerWindow {
    owner: ClipboardOwner,
}

impl ListenerWindow {
    fn register() -> Result<Self> {
        let owner = ClipboardOwner::new()?;
        if unsafe { AddClipboardFormatListener(owner.0) } == 0 {
            return Err(std::io::Error::last_os_error()).context("register clipboard listener");
        }
        Ok(Self { owner })
    }
}

impl Drop for ListenerWindow {
    fn drop(&mut self) {
        unsafe { RemoveClipboardFormatListener(self.owner.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use windows_sys::Win32::UI::WindowsAndMessaging::IsWindow;

    #[test]
    fn native_listener_delivers_posted_change_and_stops_without_clipboard_access() {
        let (tx, rx) = mpsc::channel();
        let listener = ClipboardChangeListener::start(move || {
            let _ = tx.send(());
        })
        .expect("start clipboard listener");
        let hwnd = listener.hwnd as HWND;
        assert_ne!(unsafe { PostMessageW(hwnd, WM_CLIPBOARDUPDATE, 0, 0) }, 0);
        rx.recv_timeout(Duration::from_secs(2))
            .expect("deliver change notification");
        drop(listener);
        assert_eq!(unsafe { IsWindow(hwnd) }, 0);
    }
}
