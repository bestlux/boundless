//! Native, COPY-only shell drags. All COM objects and HWNDs live on one OLE STA.
//!
//! The coordinator owns peer authentication, received-file scope, transfer receipts,
//! and input authority. It must await `SourceHandoffReady` before capturing input,
//! refresh the receiver lease only while its input broker is healthy, and call
//! `release_remote` only for the authenticated source's **physical** button release.
//! Injected button-up (including broker cleanup) is deliberately never drop authority.
//! No clipboard ownership, source moves, or source deletion are involved.

use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    mem::{ManuallyDrop, size_of},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf, Prefix},
    process::{Child, Stdio},
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use windows::{
    Win32::{
        Foundation::{
            DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC,
            E_NOTIMPL, E_POINTER, GlobalFree, HWND, LPARAM, LRESULT, POINTL, S_OK, WPARAM,
        },
        System::{
            Com::{
                DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject,
                IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, STGMEDIUM, STGMEDIUM_0,
                TYMED_HGLOBAL,
            },
            LibraryLoader::GetModuleHandleW,
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Ole::{
                DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE, DoDragDrop, IDropSource,
                IDropSource_Impl, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize,
                RegisterDragDrop, ReleaseStgMedium, RevokeDragDrop,
            },
            SystemServices::{MK_CONTROL, MK_LBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS},
            Threading::GetCurrentThreadId,
        },
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
                SendInput, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_SHIFT,
            },
            Shell::{DROPFILES, SHCreateStdEnumFmtEtc},
            WindowsAndMessaging::*,
        },
    },
    core::{BOOL, HRESULT, Ref, implement, w},
};

const MAX_ZONES: usize = 32;
const MAX_LIFETIME: Duration = Duration::from_secs(120);
const MAX_LEASE: Duration = Duration::from_secs(2);
const WM_WORK: u32 = WM_APP + 0x193;
const CF_HDROP: u16 = 15;
const MAX_HDROP_BYTES: usize = 128 * 1024;
/// The input capture layer must never forward these injected Escape events.
pub const SOURCE_ESCAPE_TAG: usize = 0x4244_5247;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeDropZone {
    pub id: String,
    pub peer_id: String,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl EdgeDropZone {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.id.is_empty() && self.id.len() <= 128,
            "invalid edge id"
        );
        ensure!(
            !self.peer_id.is_empty() && self.peer_id.len() <= 128,
            "invalid edge peer"
        );
        let width = i64::from(self.right) - i64::from(self.left);
        let height = i64::from(self.bottom) - i64::from(self.top);
        ensure!(
            width > 0 && height > 0 && width <= 32768 && height <= 32768,
            "invalid edge bounds"
        );
        ensure!(
            width <= 32 || height <= 32,
            "drop zone must be a narrow screen edge"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteDragOutcome {
    Dropped,
    Cancelled,
    Failed(String),
}

#[derive(Clone, Debug)]
pub enum ShellDragEvent {
    SourceEntered {
        id: String,
        edge_id: String,
        peer_id: String,
        path: PathBuf,
    },
    SourceLeft {
        id: String,
    },
    SourceReleased {
        id: String,
    },
    SourceCancelled {
        id: String,
        reason: String,
    },
    SourceHandoffReady {
        id: String,
    },
    RemotePrepared {
        id: String,
    },
    RemoteStarted {
        id: String,
    },
    RemoteFinished {
        id: String,
        outcome: RemoteDragOutcome,
        /// Native completion or rejection before startup was observed, and any
        /// receiver helper has been reaped.
        /// Forced termination cannot confirm that an external target finished reading.
        completion_confirmed: bool,
    },
    Fault(String),
}

enum Command {
    Zones(Vec<EdgeDropZone>),
    Handoff(String),
    CompleteHandoff(String),
    Prepare {
        id: String,
        path: PathBuf,
        lifetime: Duration,
    },
    Cancel(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Decision {
    Continue,
    Drop,
    Cancel,
}

struct RemoteAuthority {
    id: String,
    expires: Instant,
    lease: Instant,
    authorized: bool,
    started: bool,
    released: bool,
    cancelled: bool,
}

impl RemoteAuthority {
    fn decision(&self, now: Instant, escape: bool, shutdown: bool) -> Decision {
        if shutdown || escape || self.cancelled || now >= self.expires || now >= self.lease {
            Decision::Cancel
        } else if self.released && self.started && self.authorized {
            Decision::Drop
        } else {
            Decision::Continue
        }
    }
}

#[derive(Default)]
struct Shared {
    shutdown: bool,
    remote: Option<RemoteAuthority>,
    source_probe: Option<Instant>,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

static SOURCE_STA_ACTIVE: AtomicBool = AtomicBool::new(false);
struct StaPermit;
impl Drop for StaPermit {
    fn drop(&mut self) {
        SOURCE_STA_ACTIVE.store(false, Ordering::Release);
    }
}

/// A scoped drag broker. Receiver OLE runs in an exact child process; source STA
/// shutdown waits at most one second for an external IDataObject to return.
pub struct ShellDragService {
    commands: SyncSender<Command>,
    events: Receiver<ShellDragEvent>,
    shared: Arc<Mutex<Shared>>,
    thread_id: u32,
    worker: Option<JoinHandle<()>>,
    source_waiting: Arc<AtomicBool>,
    completed: Receiver<()>,
}

impl ShellDragService {
    pub fn start(zones: Vec<EdgeDropZone>) -> Result<Self> {
        validate_zones(&zones)?;
        ensure!(
            SOURCE_STA_ACTIVE
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            "native source drag STA is already active or still stopping; restart the tray if its source application is unresponsive"
        );
        let permit = StaPermit;
        let (commands, inbox) = mpsc::sync_channel(32);
        let (outbox, events) = mpsc::sync_channel(64);
        let (ready, initialized) = mpsc::sync_channel(1);
        let (finished, completed) = mpsc::sync_channel(1);
        let shared = Arc::new(Mutex::new(Shared::default()));
        let thread_shared = shared.clone();
        let source_waiting = Arc::new(AtomicBool::new(false));
        let thread_waiting = source_waiting.clone();
        let worker = thread::Builder::new()
            .name("boundless-shell-drag-sta".into())
            .spawn(move || {
                let _permit = permit;
                if let Err(error) = run(
                    zones,
                    inbox,
                    outbox.clone(),
                    thread_shared,
                    thread_waiting,
                    ready,
                ) {
                    let _ = outbox.try_send(ShellDragEvent::Fault(format!("{error:#}")));
                }
                let _ = finished.send(());
            })?;
        match initialized.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(thread_id)) => Ok(Self {
                commands,
                events,
                shared,
                thread_id,
                worker: Some(worker),
                source_waiting,
                completed,
            }),
            result => {
                lock(&shared).shutdown = true;
                // Startup owns no modal drag and observes shutdown before its message loop.
                if completed.recv_timeout(Duration::from_secs(1)).is_ok() {
                    let _ = worker.join();
                }
                match result {
                    Ok(Err(error)) => bail!("shell drag STA startup: {error}"),
                    Err(error) => bail!("shell drag STA startup: {error}"),
                    _ => unreachable!(),
                }
            }
        }
    }

    fn wake(&self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_WORK, WPARAM(0), LPARAM(0));
        }
    }

    fn command(&self, command: Command) -> Result<()> {
        ensure!(!lock(&self.shared).shutdown, "shell drag service stopped");
        self.commands
            .try_send(command)
            .context("shell drag command queue unavailable")?;
        self.wake();
        Ok(())
    }

    pub fn set_zones(&self, zones: Vec<EdgeDropZone>) -> Result<()> {
        validate_zones(&zones)?;
        self.command(Command::Zones(zones))
    }

    pub fn try_event(&self) -> Option<ShellDragEvent> {
        let mut shared = lock(&self.shared);
        if !shared.shutdown
            && shared
                .source_probe
                .is_some_and(|started| started.elapsed() >= Duration::from_secs(2))
        {
            shared.shutdown = true;
            if let Some(remote) = shared.remote.as_mut() {
                remote.cancelled = true;
            }
            self.source_waiting.store(false, Ordering::Release);
            drop(shared);
            self.wake();
            return Some(ShellDragEvent::Fault("native source IDataObject did not respond; source drags are disabled until it returns or the tray restarts".into()));
        }
        drop(shared);
        self.events.try_recv().ok()
    }

    /// Gate ordinary edge handoff until the coordinator commits the explicit drag handoff.
    pub fn activity_flag(&self) -> Arc<AtomicBool> {
        self.source_waiting.clone()
    }

    pub fn source_drag_waiting(&self) -> bool {
        self.source_waiting.load(Ordering::Acquire)
    }

    /// Completion is `SourceHandoffReady`, not successful command submission.
    pub fn handoff_source(&self, id: &str) -> Result<()> {
        self.command(Command::Handoff(id.into()))
    }

    /// Call after `SourceHandoffReady` and successful daemon capture authorization.
    pub fn complete_source_handoff(&self, id: &str) -> Result<()> {
        self.command(Command::CompleteHandoff(id.into()))
    }

    /// `path` must be the coordinator's completed, verified, peer-scoped receipt.
    pub fn prepare_remote(&self, id: String, path: PathBuf, lifetime: Duration) -> Result<()> {
        ensure!(uuid::Uuid::parse_str(&id).is_ok(), "invalid drag id");
        ensure!(
            !lifetime.is_zero() && lifetime <= MAX_LIFETIME,
            "invalid drag lifetime"
        );
        self.command(Command::Prepare { id, path, lifetime })
    }

    /// Caller asserts a live input session and that the source still physically holds left.
    pub fn authorize_remote(&self, id: &str) -> Result<()> {
        let mut shared = lock(&self.shared);
        let remote = shared
            .remote
            .as_mut()
            .filter(|remote| remote.id == id)
            .context("unknown drag")?;
        ensure!(
            !remote.cancelled && !remote.released && Instant::now() < remote.expires,
            "drag no longer live"
        );
        if remote.authorized {
            return Ok(());
        }
        remote.authorized = true;
        remote.lease = Instant::now() + MAX_LEASE;
        drop(shared);
        self.wake();
        Ok(())
    }

    /// Refresh only from a fresh peer/session and healthy input-broker observation.
    pub fn refresh_remote(&self, id: &str, lease: Duration) -> Result<()> {
        ensure!(
            !lease.is_zero() && lease <= MAX_LEASE,
            "invalid input authority lease"
        );
        let mut shared = lock(&self.shared);
        let remote = shared
            .remote
            .as_mut()
            .filter(|remote| remote.id == id)
            .context("unknown drag")?;
        let now = Instant::now();
        ensure!(
            remote.authorized && remote.decision(now, false, false) == Decision::Continue,
            "drag authority expired"
        );
        remote.lease = now + lease;
        Ok(())
    }

    /// The caller must authenticate an actual physical source release for this exact id.
    /// Early release cancels: a queued drag may never manufacture a later drop.
    pub fn release_remote(&self, id: &str) -> Result<()> {
        let mut shared = lock(&self.shared);
        let remote = shared
            .remote
            .as_mut()
            .filter(|remote| remote.id == id)
            .context("unknown drag")?;
        if remote.released && !remote.cancelled {
            return Ok(());
        }
        if !remote.started || remote.decision(Instant::now(), false, false) != Decision::Continue {
            remote.cancelled = true;
        } else {
            remote.released = true;
        }
        drop(shared);
        self.wake();
        Ok(())
    }

    pub fn cancel(&self, id: &str) -> Result<()> {
        if let Some(remote) = lock(&self.shared)
            .remote
            .as_mut()
            .filter(|remote| remote.id == id)
        {
            remote.cancelled = true;
        }
        self.command(Command::Cancel(id.into()))
    }

    pub fn shutdown(&mut self) {
        lock(&self.shared).shutdown = true;
        self.source_waiting.store(false, Ordering::Release);
        self.wake();
        if let Some(worker) = self.worker.take() {
            if self.completed.recv_timeout(Duration::from_secs(1)).is_ok() {
                let _ = worker.join();
            } else {
                tracing::warn!(
                    "native source drag STA is unresponsive; new source drags are disabled until the STA exits or the tray restarts"
                );
            }
        }
    }
}

impl Drop for ShellDragService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn validate_zones(zones: &[EdgeDropZone]) -> Result<()> {
    ensure!(zones.len() <= MAX_ZONES, "too many drag edges");
    for (index, zone) in zones.iter().enumerate() {
        zone.validate()?;
        ensure!(
            !zones[..index].iter().any(|prior| prior.id == zone.id),
            "duplicate drag edge id"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourcePhase {
    Preparing,
    CancellingOle,
    HandedOff,
    Forwarding,
}

struct SourceSession {
    id: String,
    zone_id: String,
    // Retained only on the STA. No interface pointer crosses a thread boundary.
    _data: IDataObject,
    foreground: HWND,
    foreground_process: u32,
    bounds: [i32; 4],
    expires: Instant,
    phase: SourcePhase,
    handoff_deadline: Option<Instant>,
    terminated: bool,
}

struct StaState {
    source: Option<SourceSession>,
    events: SyncSender<ShellDragEvent>,
    mouse_hook: Option<HHOOK>,
    keyboard_hook: Option<HHOOK>,
    source_waiting: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
}

struct AdmissionGuard {
    waiting: Arc<AtomicBool>,
    shared: Arc<Mutex<Shared>>,
    committed: bool,
}
impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        lock(&self.shared).source_probe = None;
        if !self.committed {
            self.waiting.store(false, Ordering::Release);
        }
    }
}

impl StaState {
    fn changing_zones(&mut self, zones: &[EdgeDropZone]) {
        // Capture hides the admission windows after Explorer acknowledged the
        // handoff. Keep its retained drag and physical-release hook alive until
        // the coordinator commits or cancels that exact operation.
        let handed_off = self.source.as_ref().is_some_and(|source| {
            !source.terminated
                && matches!(
                    source.phase,
                    SourcePhase::HandedOff | SourcePhase::Forwarding
                )
        });
        if !zones.is_empty() || !handed_off {
            self.cancel_source("drag edges changed");
        }
    }

    fn event(&mut self, event: ShellDragEvent) -> bool {
        if self.events.try_send(event).is_err() {
            if let Some(source) = self.source.as_mut() {
                source.terminated = true;
            }
            self.source_waiting.store(false, Ordering::Release);
            return false;
        }
        true
    }

    fn cancel_source(&mut self, reason: &str) {
        self.source_waiting.store(false, Ordering::Release);
        if let Some(source) = self.source.take()
            && !source.terminated
        {
            self.event(ShellDragEvent::SourceCancelled {
                id: source.id,
                reason: reason.into(),
            });
        }
    }

    fn physical_end(&mut self, release: bool) {
        self.source_waiting.store(false, Ordering::Release);
        let Some(source) = self.source.as_mut().filter(|source| !source.terminated) else {
            return;
        };
        source.terminated = true;
        let event = if release && source.phase == SourcePhase::Forwarding {
            ShellDragEvent::SourceReleased {
                id: source.id.clone(),
            }
        } else {
            ShellDragEvent::SourceCancelled {
                id: source.id.clone(),
                reason: if release {
                    "released before handoff"
                } else {
                    "physical Escape"
                }
                .into(),
            }
        };
        // Retain the COM reference until the ordinary STA loop runs. A low-level
        // input hook must never call into another process's IUnknown::Release.
        self.event(event);
    }

    fn stop_hooks(&mut self) {
        unsafe {
            if let Some(hook) = self.mouse_hook.take() {
                let _ = UnhookWindowsHookEx(hook);
            }
            if let Some(hook) = self.keyboard_hook.take() {
                let _ = UnhookWindowsHookEx(hook);
            }
        }
    }
}

thread_local! { static STA: RefCell<Weak<RefCell<StaState>>> = const { RefCell::new(Weak::new()) }; }

unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 == WM_LBUTTONUP as usize && lparam.0 != 0 {
        let event = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if event.flags & 1 == 0 {
            STA.with(|slot| {
                if let Some(state) = slot.borrow().upgrade() {
                    let Ok(mut state) = state.try_borrow_mut() else {
                        return;
                    };
                    state.physical_end(true);
                }
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 == WM_KEYDOWN as usize && lparam.0 != 0 {
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if event.vkCode == VK_ESCAPE.0 as u32 && event.flags.0 & 0x10 == 0 {
            STA.with(|slot| {
                if let Some(state) = slot.borrow().upgrade()
                    && let Ok(mut state) = state.try_borrow_mut()
                {
                    state.physical_end(false);
                }
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn install_hooks(state: &mut StaState) -> Result<()> {
    state.stop_hooks();
    let instance = unsafe { GetModuleHandleW(None)? };
    state.mouse_hook = Some(unsafe {
        SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(instance.into()), 0)?
    });
    match unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(keyboard_hook),
            Some(instance.into()),
            0,
        )
    } {
        Ok(hook) => state.keyboard_hook = Some(hook),
        Err(error) => {
            state.stop_hooks();
            return Err(error.into());
        }
    }
    Ok(())
}

#[implement(IDropTarget)]
struct EdgeTarget {
    zone: EdgeDropZone,
    state: Rc<RefCell<StaState>>,
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for EdgeTarget_Impl {
    fn DragEnter(
        &self,
        object: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if effect.is_null() {
            return Err(E_POINTER.into());
        }
        let copy_allowed = unsafe { (*effect & DROPEFFECT_COPY) == DROPEFFECT_COPY };
        unsafe {
            *effect = DROPEFFECT_NONE;
        }
        if !copy_allowed || keys & MK_LBUTTON != MK_LBUTTON {
            return Ok(());
        }
        if self
            .state
            .try_borrow()
            .map_or(true, |state| state.source.is_some())
        {
            return Ok(());
        }
        let Some(object) = object.as_ref() else {
            return Ok(());
        };
        let mut admission = {
            let Ok(state) = self.state.try_borrow() else {
                return Ok(());
            };
            let mut shared = lock(&state.shared);
            if shared.shutdown || shared.source_probe.is_some() || shared.remote.is_some() {
                return Ok(());
            }
            shared.source_probe = Some(Instant::now());
            state.source_waiting.store(true, Ordering::Release);
            AdmissionGuard {
                waiting: state.source_waiting.clone(),
                shared: state.shared.clone(),
                committed: false,
            }
        };
        // GetData can pump COM messages. Never hold a RefCell borrow across it.
        let Ok(path) = source_path(object) else {
            return Ok(());
        };
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Ok(());
        };
        if state.source.is_some()
            || lock(&state.shared).shutdown
            || unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0
        {
            return Ok(());
        }
        if install_hooks(&mut state).is_err() {
            return Ok(());
        }
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_invalid() {
            state.stop_hooks();
            return Ok(());
        }
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(foreground, Some(&mut process));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = Instant::now();
        state.source = Some(SourceSession {
            id: id.clone(),
            zone_id: self.zone.id.clone(),
            _data: object.clone(),
            foreground,
            foreground_process: process,
            bounds: [
                self.zone.left,
                self.zone.top,
                self.zone.right,
                self.zone.bottom,
            ],
            expires: now + MAX_LIFETIME,
            phase: SourcePhase::Preparing,
            handoff_deadline: None,
            terminated: false,
        });
        state.source_waiting.store(true, Ordering::Release);
        if state.event(ShellDragEvent::SourceEntered {
            id,
            edge_id: self.zone.id.clone(),
            peer_id: self.zone.peer_id.clone(),
            path,
        }) {
            admission.committed = true;
            unsafe {
                *effect = DROPEFFECT_COPY;
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if effect.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *effect = DROPEFFECT_NONE;
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Ok(());
        };
        if let Some(source) = state
            .source
            .as_mut()
            .filter(|source| source.zone_id == self.zone.id && !source.terminated)
            && keys & MK_LBUTTON == MK_LBUTTON
            && source.phase == SourcePhase::Preparing
        {
            unsafe {
                *effect = DROPEFFECT_COPY;
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Ok(());
        };
        let Some(source) = state
            .source
            .as_mut()
            .filter(|source| source.zone_id == self.zone.id && !source.terminated)
        else {
            return Ok(());
        };
        let id = source.id.clone();
        if source.phase == SourcePhase::CancellingOle {
            source.phase = SourcePhase::HandedOff;
            source.handoff_deadline = None;
            state.event(ShellDragEvent::SourceHandoffReady { id });
        } else if source.phase == SourcePhase::Preparing {
            state.source = None;
            state.source_waiting.store(false, Ordering::Release);
            state.event(ShellDragEvent::SourceLeft { id });
        }
        Ok(())
    }

    fn Drop(
        &self,
        _: Ref<IDataObject>,
        _: MODIFIERKEYS_FLAGS,
        _: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows::core::Result<()> {
        if effect.is_null() {
            return Err(E_POINTER.into());
        }
        // Releasing on the edge never commits a local drop, even while preparing.
        unsafe {
            *effect = DROPEFFECT_NONE;
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return Ok(());
        };
        if state
            .source
            .as_ref()
            .is_some_and(|source| source.zone_id == self.zone.id)
        {
            // OLE Drop can follow an injected cleanup button-up. Only our physical
            // mouse hook emits SourceReleased; a raw OLE callback is not proof.
            state.cancel_source("OLE ended without a proven physical release");
        }
        Ok(())
    }
}

struct EdgeWindow {
    hwnd: HWND,
    _target: IDropTarget,
}

impl Drop for EdgeWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = RevokeDragDrop(self.hwnd);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn create_edges(zones: &[EdgeDropZone], state: &Rc<RefCell<StaState>>) -> Result<Vec<EdgeWindow>> {
    let mut windows = Vec::new();
    for zone in zones {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED,
                w!("STATIC"),
                w!("Boundless file drag edge"),
                WS_POPUP,
                zone.left,
                zone.top,
                zone.right - zone.left,
                zone.bottom - zone.top,
                None,
                None,
                Some(GetModuleHandleW(None)?.into()),
                None,
            )?
        };
        let target: IDropTarget = EdgeTarget {
            zone: zone.clone(),
            state: state.clone(),
        }
        .into();
        if let Err(error) = unsafe { RegisterDragDrop(hwnd, &target) } {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(error.into());
        }
        windows.push(EdgeWindow {
            hwnd,
            _target: target,
        });
        // Alpha 1 retains OLE hit testing while the edge is visually unobtrusive.
        unsafe {
            SetLayeredWindowAttributes(hwnd, Default::default(), 1, LWA_ALPHA)?;
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
    Ok(windows)
}

fn handoff_source(state: &Rc<RefCell<StaState>>, id: &str) -> Result<()> {
    {
        let mut state = state.borrow_mut();
        let source = state
            .source
            .as_mut()
            .filter(|source| source.id == id)
            .context("stale source drag")?;
        ensure!(!source.terminated, "source drag was physically cancelled");
        if source.phase != SourcePhase::Preparing {
            return Ok(());
        }
        let now = Instant::now();
        ensure!(now < source.expires, "source drag expired");
        ensure!(
            unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0,
            "source button already released"
        );
        ensure!(
            unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } >= 0,
            "Escape is physically held"
        );
        let mut cursor = Default::default();
        unsafe {
            GetCursorPos(&mut cursor)?;
        }
        let [left, top, right, bottom] = source.bounds;
        ensure!(
            cursor.x >= left && cursor.x < right && cursor.y >= top && cursor.y < bottom,
            "source pointer left the accepted edge"
        );
        let foreground = unsafe { GetForegroundWindow() };
        let mut process = 0;
        unsafe {
            GetWindowThreadProcessId(foreground, Some(&mut process));
        }
        ensure!(
            foreground == source.foreground && process == source.foreground_process,
            "source foreground changed"
        );
        source.phase = SourcePhase::CancellingOle;
        source.handoff_deadline = Some(now + Duration::from_millis(750));
    }
    let down = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
                dwExtraInfo: SOURCE_ESCAPE_TAG,
                ..Default::default()
            },
        },
    };
    let up = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
                dwFlags: KEYEVENTF_KEYUP,
                dwExtraInfo: SOURCE_ESCAPE_TAG,
                ..Default::default()
            },
        },
    };
    let sent = unsafe { SendInput(&[down, up], size_of::<INPUT>() as i32) };
    if sent == 1 {
        unsafe {
            SendInput(&[up], size_of::<INPUT>() as i32);
        }
    }
    ensure!(sent == 2, "source OLE cancellation input was blocked");
    Ok(())
}

fn hdrop_format() -> FORMATETC {
    FORMATETC {
        cfFormat: CF_HDROP,
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    }
}

struct Medium(STGMEDIUM);
impl Drop for Medium {
    fn drop(&mut self) {
        unsafe {
            ReleaseStgMedium(&mut self.0);
        }
    }
}

fn source_path(object: &IDataObject) -> Result<PathBuf> {
    // CF_HDROP contains existing local names only; no virtual FileContents rendering.
    let medium = Medium(unsafe { object.GetData(&hdrop_format())? });
    ensure!(
        medium.0.tymed == TYMED_HGLOBAL.0 as u32,
        "source is not CF_HDROP memory"
    );
    let handle = unsafe { medium.0.u.hGlobal };
    let size = unsafe { GlobalSize(handle) };
    ensure!(
        (size_of::<DROPFILES>() + 4..=MAX_HDROP_BYTES).contains(&size),
        "invalid CF_HDROP allocation"
    );
    let pointer = unsafe { GlobalLock(handle) };
    ensure!(!pointer.is_null(), "cannot lock CF_HDROP");
    let result = parse_hdrop(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), size) });
    unsafe {
        let _ = GlobalUnlock(handle);
    }
    let path = result?;
    validate_local_file(&path)?;
    Ok(path)
}

fn parse_hdrop(bytes: &[u8]) -> Result<PathBuf> {
    ensure!(
        bytes.len() >= size_of::<DROPFILES>() + 4 && bytes.len() <= MAX_HDROP_BYTES,
        "invalid CF_HDROP length"
    );
    let header = unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<DROPFILES>()) };
    let offset = header.pFiles as usize;
    ensure!(
        header.fWide.as_bool()
            && offset >= size_of::<DROPFILES>()
            && offset.is_multiple_of(2)
            && offset + 4 <= bytes.len(),
        "CF_HDROP must contain Unicode paths"
    );
    let words: Vec<u16> = bytes[offset..]
        .chunks_exact(2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
        .collect();
    let end = words
        .iter()
        .position(|word| *word == 0)
        .context("unterminated CF_HDROP")?;
    ensure!(
        end > 0 && end + 1 < words.len() && words[end + 1] == 0,
        "exactly one file is supported"
    );
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&words[..end])))
}

fn validate_local_file(path: &Path) -> Result<()> {
    ensure!(
        path.as_os_str().encode_wide().count() < 32760,
        "file path too long"
    );
    let mut components = path.components();
    ensure!(
        matches!(components.next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))),
        "only local drive files are supported"
    );
    ensure!(
        matches!(components.next(), Some(Component::RootDir)),
        "file path must be absolute"
    );
    for component in components {
        ensure!(
            matches!(component, Component::Normal(_)),
            "file path must not traverse directories"
        );
        ensure!(
            !component
                .as_os_str()
                .encode_wide()
                .any(|word| word == b':' as u16 || word == 0),
            "alternate streams are unsupported"
        );
    }
    for ancestor in path.ancestors() {
        let metadata = std::fs::symlink_metadata(ancestor).context("inspect local drag path")?;
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "reparse-point drag paths are unsupported"
        );
    }
    ensure!(
        std::fs::metadata(path)?.is_file(),
        "drag requires one regular file"
    );
    Ok(())
}

fn hdrop_bytes(path: &Path) -> Vec<u8> {
    let words: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: BOOL(1),
        ..Default::default()
    };
    let mut bytes = vec![0; size_of::<DROPFILES>() + words.len() * 2];
    unsafe {
        std::ptr::write_unaligned(bytes.as_mut_ptr().cast::<DROPFILES>(), header);
    }
    for (chunk, word) in bytes[size_of::<DROPFILES>()..]
        .chunks_exact_mut(2)
        .zip(words)
    {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

#[implement(IDataObject)]
struct FileData {
    bytes: Vec<u8>,
    _file: File,
}

fn compatible(format: *const FORMATETC) -> bool {
    if format.is_null() {
        return false;
    }
    let format = unsafe { &*format };
    format.cfFormat == CF_HDROP
        && format.dwAspect == DVASPECT_CONTENT.0
        && format.lindex == -1
        && format.tymed & TYMED_HGLOBAL.0 as u32 != 0
        && format.ptd.is_null()
}

#[allow(non_snake_case)]
impl IDataObject_Impl for FileData_Impl {
    fn GetData(&self, format: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if !compatible(format) {
            return Err(DV_E_FORMATETC.into());
        }
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE, self.bytes.len())? };
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            unsafe {
                let _ = GlobalFree(Some(handle));
            }
            return Err(windows::core::Error::from_thread());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(self.bytes.as_ptr(), pointer.cast(), self.bytes.len());
            let _ = GlobalUnlock(handle);
        }
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: handle },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn QueryGetData(&self, format: *const FORMATETC) -> HRESULT {
        if compatible(format) {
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
        unsafe { SHCreateStdEnumFmtEtc(&[hdrop_format()]) }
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

fn file_data(path: &Path) -> Result<IDataObject> {
    validate_local_file(path)?;
    // The receipt cannot be written, replaced, or deleted while a target reads it.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.file_attributes() & 0x400 == 0,
        "received file changed"
    );
    Ok(FileData {
        bytes: hdrop_bytes(path),
        _file: file,
    }
    .into())
}

#[implement(IDropSource)]
struct RemoteSource {
    shared: Arc<Mutex<Shared>>,
    id: String,
}

impl RemoteSource {
    fn native_callback_decision(&self, escape: bool) -> Decision {
        let mut shared = lock(&self.shared);
        let shutdown = shared.shutdown;
        let Some(remote) = shared.remote.as_mut().filter(|remote| remote.id == self.id) else {
            return Decision::Cancel;
        };
        let decision = remote.decision(Instant::now(), escape, shutdown);
        if decision == Decision::Continue && remote.authorized && !remote.released {
            remote.started = true;
        }
        decision
    }
}

#[allow(non_snake_case)]
impl IDropSource_Impl for RemoteSource_Impl {
    fn QueryContinueDrag(&self, escape: BOOL, _native_keys: MODIFIERKEYS_FLAGS) -> HRESULT {
        match self.native_callback_decision(escape.as_bool()) {
            Decision::Continue => S_OK,
            Decision::Drop => DRAGDROP_S_DROP,
            Decision::Cancel => DRAGDROP_S_CANCEL,
        }
    }
    fn GiveFeedback(&self, _: DROPEFFECT) -> HRESULT {
        // Initial feedback also proves that the native loop is running. Do not
        // require another button/key transition while the source is withholding
        // input until Started. Feedback remains valid over a non-drop target and
        // never authorizes a physical release.
        self.native_callback_decision(false);
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

struct OleGuard;
impl Drop for OleGuard {
    fn drop(&mut self) {
        unsafe {
            OleUninitialize();
        }
    }
}

pub const SHELL_DRAG_HELPER_FLAG: &str = "--boundless-shell-drag-helper";
/// Diagnostic marker only; this class never grants input or file authority.
pub const RECEIVER_WINDOW_CLASS: &str = "BoundlessShellDragReceiver";
const FRAME_LIMIT: usize = 256 * 1024;

// The helper bypasses normal tray initialization, including its DPI setup.
// Keep OLE and cursor messages in physical coordinates on every monitor.
// Restore only after all receiver windows and OLE state have been destroyed.
struct ReceiverDpiContext(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);

impl ReceiverDpiContext {
    fn enter() -> Result<Self> {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        ensure!(
            !previous.is_null(),
            "could not set native drag receiver DPI awareness"
        );
        Ok(Self(previous))
    }
}

impl Drop for ReceiverDpiContext {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(self.0);
        }
    }
}

struct ReceiverWindow(HWND);
unsafe extern "system" fn receiver_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
impl ReceiverWindow {
    fn create() -> Result<Self> {
        let instance = unsafe { GetModuleHandleW(None)? }.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(receiver_window_proc),
            hInstance: instance,
            lpszClassName: w!("BoundlessShellDragReceiver"),
            ..Default::default()
        };
        ensure!(
            unsafe { RegisterClassW(&class) } != 0,
            "could not register receiver role window"
        );
        Ok(Self(unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("BoundlessShellDragReceiver"),
                w!("Boundless native file drag receiver"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?
        }))
    }
}
impl Drop for ReceiverWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bootstrap {
    version: u32,
    id: String,
    path: PathBuf,
    lifetime_ms: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pulse {
    authorized: bool,
    lease_ms: u64,
    released: bool,
    cancelled: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum HelperReply {
    Prepared,
    Started,
    Finished(RemoteDragOutcome),
}

fn write_frame(writer: &mut impl Write, value: &impl Serialize) -> Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    ensure!(frame.len() < FRAME_LIMIT, "shell drag frame too large");
    frame.push(b'\n');
    writer.write_all(&frame)?;
    writer.flush()?;
    Ok(())
}

fn read_frame<T: serde::de::DeserializeOwned>(
    reader: &mut impl BufRead,
    limit: usize,
) -> Result<T> {
    let mut frame = Vec::new();
    reader
        .take(limit as u64 + 1)
        .read_until(b'\n', &mut frame)?;
    ensure!(
        !frame.is_empty() && frame.len() <= limit && frame.last() == Some(&b'\n'),
        "closed or invalid shell drag pipe"
    );
    Ok(serde_json::from_slice(&frame)?)
}

/// Call before normal tray initialization. The fixed helper flag creates no UI;
/// its receipt and authority arrive only over inherited anonymous standard pipes.
pub fn run_helper_if_requested() -> Result<bool> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(SHELL_DRAG_HELPER_FLAG)) {
        return Ok(false);
    }
    ensure!(
        args.next().is_none(),
        "unexpected shell drag helper arguments"
    );
    receiver_helper()?;
    Ok(true)
}

fn helper_reply(reply: &HelperReply) -> Result<()> {
    write_frame(&mut std::io::stdout().lock(), reply)
}

fn receiver_helper() -> Result<()> {
    receiver_helper_with_data(file_data)
}

fn receiver_helper_with_data(make_data: impl FnOnce(&Path) -> Result<IDataObject>) -> Result<()> {
    let mut input = BufReader::new(std::io::stdin());
    let bootstrap: Bootstrap = read_frame(&mut input, FRAME_LIMIT)?;
    ensure!(
        bootstrap.version == 1 && uuid::Uuid::parse_str(&bootstrap.id).is_ok(),
        "invalid shell drag bootstrap"
    );
    let lifetime = Duration::from_millis(bootstrap.lifetime_ms);
    ensure!(
        !lifetime.is_zero() && lifetime <= MAX_LIFETIME,
        "invalid helper lifetime"
    );
    let now = Instant::now();
    let shared = Arc::new(Mutex::new(Shared {
        shutdown: false,
        source_probe: None,
        remote: Some(RemoteAuthority {
            id: bootstrap.id.clone(),
            expires: now + lifetime,
            lease: now + lifetime,
            authorized: false,
            started: false,
            released: false,
            cancelled: false,
        }),
    }));
    let last_pulse = Arc::new(Mutex::new(now));
    let reader_shared = shared.clone();
    let reader_pulse = last_pulse.clone();
    let thread_id = unsafe { GetCurrentThreadId() };
    let mut message = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
    }
    // EOF cannot be delayed by a blocked OLE call. This thread exits only this
    // dedicated child, releasing its COM/windows state through process teardown.
    thread::spawn(move || {
        loop {
            let pulse: Pulse = match read_frame(&mut input, 1024) {
                Ok(pulse) => pulse,
                Err(_) => std::process::exit(2),
            };
            if pulse.lease_ms > MAX_LEASE.as_millis() as u64 {
                std::process::exit(2);
            }
            *lock(&reader_pulse) = Instant::now();
            {
                let mut shared = lock(&reader_shared);
                let Some(remote) = shared.remote.as_mut() else {
                    return;
                };
                remote.cancelled |= pulse.cancelled;
                if pulse.authorized && !remote.cancelled {
                    remote.authorized = true;
                    remote.lease = Instant::now() + Duration::from_millis(pulse.lease_ms);
                }
                if pulse.released && !remote.released {
                    if remote.started
                        && remote.authorized
                        && remote.decision(Instant::now(), false, false) == Decision::Continue
                    {
                        remote.released = true;
                    } else {
                        remote.cancelled = true;
                    }
                }
            }
            unsafe {
                let _ = PostThreadMessageW(thread_id, WM_WORK, WPARAM(0), LPARAM(0));
            }
        }
    });
    let watchdog_shared = shared.clone();
    thread::spawn(move || {
        let mut terminal_since = None;
        let mut reported_started = false;
        loop {
            thread::sleep(Duration::from_millis(25));
            let shared = lock(&watchdog_shared);
            if shared.shutdown {
                return;
            }
            let Some(remote) = shared.remote.as_ref() else {
                return;
            };
            if remote.started && !reported_started {
                if helper_reply(&HelperReply::Started).is_err() {
                    std::process::exit(2);
                }
                reported_started = true;
            }
            let now = Instant::now();
            let terminal = now.duration_since(*lock(&last_pulse)) >= Duration::from_secs(1)
                || remote.decision(now, false, false) == Decision::Cancel;
            if terminal {
                let since = terminal_since.get_or_insert(now);
                if now.duration_since(*since) >= Duration::from_millis(250) {
                    std::process::exit(2);
                }
            }
        }
    });
    let _dpi_context = ReceiverDpiContext::enter()?;
    let _role_window = ReceiverWindow::create()?;
    unsafe {
        OleInitialize(None)?;
    }
    let _ole = OleGuard;
    let data = make_data(&bootstrap.path)?;
    helper_reply(&HelperReply::Prepared)?;
    MODAL.with(|slot| *slot.borrow_mut() = Some(shared.clone()));
    let timer = unsafe { SetTimer(None, 0, 25, Some(drag_timer)) };
    ensure!(timer != 0, "could not create OLE lease timer");
    loop {
        let shared = lock(&shared);
        let remote = shared.remote.as_ref().context("lost helper drag")?;
        if remote.decision(Instant::now(), false, false) == Decision::Cancel {
            drop(shared);
            drop(data);
            helper_reply(&HelperReply::Finished(RemoteDragOutcome::Cancelled))?;
            return Ok(());
        }
        if remote.authorized {
            break;
        }
        drop(shared);
        ensure!(
            unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0,
            "helper message loop ended"
        );
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    let source: IDropSource = RemoteSource {
        shared: shared.clone(),
        id: bootstrap.id,
    }
    .into();
    let mut effect = DROPEFFECT_NONE;
    // This helper starts from a private control pipe, not a mouse-message
    // handler. OLE can wait for its first mouse message before calling either
    // IDropSource callback. Wake only this thread's queue so Started does not
    // depend on the remote input that the source is still withholding. This
    // changes neither the global cursor/button state nor physical-drop authority.
    unsafe {
        PostThreadMessageW(thread_id, WM_MOUSEMOVE, WPARAM(0), LPARAM(0))?;
    }
    let result = unsafe { DoDragDrop(&data, &source, DROPEFFECT_COPY, &mut effect) };
    let outcome = if result == DRAGDROP_S_DROP && effect == DROPEFFECT_COPY {
        RemoteDragOutcome::Dropped
    } else if result.is_err() {
        RemoteDragOutcome::Failed(format!("OLE drag failed: {result:?}"))
    } else {
        RemoteDragOutcome::Cancelled
    };
    lock(&shared).shutdown = true;
    unsafe {
        let _ = KillTimer(None, timer);
    }
    MODAL.with(|slot| *slot.borrow_mut() = None);
    // FileData does not offer IDataObjectAsyncCapability: normal shell extraction
    // finishes before DoDragDrop returns. Release our file before reporting it.
    drop(data);
    helper_reply(&HelperReply::Finished(outcome))?;
    Ok(())
}

struct ReceiverProcess {
    child: Child,
    control: SyncSender<Pulse>,
    replies: Receiver<HelperReply>,
    readers: Vec<JoinHandle<()>>,
    id: String,
    path: PathBuf,
    ready: bool,
    startup: Instant,
    terminal: Option<Instant>,
    completion_confirmed: bool,
    reaped: bool,
}

impl ReceiverProcess {
    fn spawn(id: String, path: PathBuf, lifetime: Duration) -> Result<Self> {
        let mut command = std::process::Command::new(std::env::current_exe()?);
        command.arg(SHELL_DRAG_HELPER_FLAG);
        Self::spawn_command(command, id, path, lifetime)
    }

    fn spawn_command(
        mut command: std::process::Command,
        id: String,
        path: PathBuf,
        lifetime: Duration,
    ) -> Result<Self> {
        command
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .context("start native shell drag receiver")?;
        let mut input = child
            .stdin
            .take()
            .context("receiver has no private input pipe")?;
        let output = child
            .stdout
            .take()
            .context("receiver has no private output pipe")?;
        let (control, pulses) = mpsc::sync_channel(8);
        let bootstrap = Bootstrap {
            version: 1,
            id: id.clone(),
            path: path.clone(),
            lifetime_ms: lifetime.as_millis() as u64,
        };
        let writer = thread::spawn(move || {
            if write_frame(&mut input, &bootstrap).is_err() {
                return;
            }
            while let Ok(pulse) = pulses.recv() {
                if write_frame(&mut input, &pulse).is_err() {
                    return;
                }
            }
        });
        let (events, replies) = mpsc::sync_channel(8);
        let reader = thread::spawn(move || {
            let mut output = BufReader::new(output);
            while let Ok(reply) = read_frame(&mut output, 4096) {
                if events.try_send(reply).is_err() {
                    return;
                }
            }
        });
        Ok(Self {
            child,
            control,
            replies,
            readers: vec![writer, reader],
            id,
            path,
            ready: false,
            startup: Instant::now(),
            terminal: None,
            completion_confirmed: false,
            reaped: false,
        })
    }

    fn poll(
        &mut self,
        shared: &Arc<Mutex<Shared>>,
        state: &Rc<RefCell<StaState>>,
    ) -> Option<RemoteDragOutcome> {
        while let Ok(reply) = self.replies.try_recv() {
            match reply {
                HelperReply::Prepared => {
                    self.ready = true;
                    if !state.borrow_mut().event(ShellDragEvent::RemotePrepared {
                        id: self.id.clone(),
                    }) {
                        return Some(RemoteDragOutcome::Cancelled);
                    }
                }
                HelperReply::Started => {
                    if let Some(remote) = lock(shared).remote.as_mut() {
                        remote.started = true;
                    }
                    if !state.borrow_mut().event(ShellDragEvent::RemoteStarted {
                        id: self.id.clone(),
                    }) {
                        return Some(RemoteDragOutcome::Cancelled);
                    }
                }
                HelperReply::Finished(outcome) => {
                    self.completion_confirmed = true;
                    return Some(outcome);
                }
            }
        }
        let now = Instant::now();
        let shared = lock(shared);
        let remote = shared.remote.as_ref()?;
        let decision = remote.decision(now, false, shared.shutdown);
        let cancel = decision == Decision::Cancel
            || (!self.ready && now.duration_since(self.startup) >= Duration::from_secs(5));
        let pulse = Pulse {
            authorized: remote.authorized && self.ready,
            lease_ms: remote
                .lease
                .saturating_duration_since(now)
                .min(MAX_LEASE)
                .as_millis() as u64,
            released: remote.released,
            cancelled: cancel,
        };
        if self.control.try_send(pulse).is_err() {
            return Some(RemoteDragOutcome::Cancelled);
        }
        if cancel {
            let terminal = self.terminal.get_or_insert(now);
            if now.duration_since(*terminal) >= Duration::from_millis(300) {
                return Some(RemoteDragOutcome::Cancelled);
            }
        }
        // A target that never returns from Drop cannot pin the helper indefinitely.
        if decision == Decision::Drop {
            let terminal = self.terminal.get_or_insert(now);
            if now.duration_since(*terminal) >= Duration::from_secs(5) {
                return Some(RemoteDragOutcome::Failed(
                    "native drop target did not finish".into(),
                ));
            }
        }
        match self.child.try_wait() {
            Ok(Some(_)) => Some(RemoteDragOutcome::Cancelled),
            Err(error) => Some(RemoteDragOutcome::Failed(error.to_string())),
            Ok(None) => None,
        }
    }

    fn finish(mut self, mut outcome: RemoteDragOutcome) -> ShellDragEvent {
        let stopped = self.stop();
        // Process exit can race the reader delivering an already-written final
        // reply. stop() joins the reader, so drain it before classifying the exit.
        for reply in self.replies.try_iter() {
            if let HelperReply::Finished(finished) = reply {
                outcome = finished;
                self.completion_confirmed = true;
            }
        }
        ShellDragEvent::RemoteFinished {
            id: self.id.clone(),
            outcome,
            completion_confirmed: self.completion_confirmed && stopped,
        }
    }

    fn stop(&mut self) -> bool {
        if self.reaped {
            return true;
        }
        // Child stores an OS process handle, so a recycled PID cannot select a
        // different process. Killing this helper never targets a user's app.
        let _ = self.child.kill();
        self.reaped = self.child.wait().is_ok();
        // Closing our only sender releases a writer waiting for its next pulse.
        let (closed, _) = mpsc::sync_channel(1);
        self.control = closed;
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
        self.reaped
    }
}

impl Drop for ReceiverProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(
    zones: Vec<EdgeDropZone>,
    inbox: Receiver<Command>,
    events: SyncSender<ShellDragEvent>,
    shared: Arc<Mutex<Shared>>,
    source_waiting: Arc<AtomicBool>,
    ready: SyncSender<std::result::Result<u32, String>>,
) -> Result<()> {
    if let Err(error) = unsafe { OleInitialize(None) } {
        let _ = ready.send(Err(error.to_string()));
        return Err(error.into());
    }
    let _ole = OleGuard;
    let state = Rc::new(RefCell::new(StaState {
        source: None,
        events: events.clone(),
        mouse_hook: None,
        keyboard_hook: None,
        source_waiting,
        shared: shared.clone(),
    }));
    STA.with(|slot| *slot.borrow_mut() = Rc::downgrade(&state));
    let mut edges = match create_edges(&zones, &state) {
        Ok(edges) => edges,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return Err(error);
        }
    };
    let thread_id = unsafe { GetCurrentThreadId() };
    let mut message = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
    }
    let timer = unsafe { SetTimer(None, 0, 50, None) };
    if timer == 0 {
        let _ = ready.send(Err("could not create drag broker timer".into()));
        bail!("could not create drag broker timer");
    }
    let _ = ready.send(Ok(thread_id));
    let mut receiver: Option<ReceiverProcess> = None;
    while !lock(&shared).shutdown {
        while let Ok(command) = inbox.try_recv() {
            match command {
                Command::Zones(zones) => {
                    state.borrow_mut().changing_zones(&zones);
                    edges.clear();
                    match create_edges(&zones, &state) {
                        Ok(new) => edges = new,
                        Err(error) => {
                            state
                                .borrow_mut()
                                .event(ShellDragEvent::Fault(error.to_string()));
                        }
                    }
                    if receiver.is_some() {
                        for edge in &edges {
                            unsafe {
                                let _ = ShowWindow(edge.hwnd, SW_HIDE);
                            }
                        }
                    }
                }
                Command::Handoff(id) => {
                    if let Err(error) = handoff_source(&state, &id) {
                        let mut state = state.borrow_mut();
                        if state.source.as_ref().is_some_and(|source| source.id == id) {
                            state.cancel_source(&error.to_string());
                        }
                    }
                }
                Command::CompleteHandoff(id) => {
                    let mut state = state.borrow_mut();
                    if let Some(source) = state.source.as_mut().filter(|source| {
                        source.id == id
                            && !source.terminated
                            && source.phase == SourcePhase::HandedOff
                    }) {
                        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } >= 0 {
                            state.cancel_source(
                                "source button released before handoff was committed",
                            );
                            continue;
                        }
                        source.phase = SourcePhase::Forwarding;
                        state.source_waiting.store(false, Ordering::Release);
                    }
                }
                Command::Cancel(id) => {
                    let mut state = state.borrow_mut();
                    if state.source.as_ref().is_some_and(|source| source.id == id) {
                        state.cancel_source("coordinator cancelled");
                    }
                    if let Some(remote) = lock(&shared)
                        .remote
                        .as_mut()
                        .filter(|remote| remote.id == id)
                    {
                        remote.cancelled = true;
                    }
                }
                Command::Prepare { id, path, lifetime } => {
                    if let Some(process) = receiver.as_ref().filter(|process| process.id == id) {
                        if process.path != path
                            && let Some(remote) = lock(&shared).remote.as_mut()
                        {
                            remote.cancelled = true;
                        }
                        continue;
                    }
                    if receiver.is_some()
                        || lock(&shared).remote.is_some()
                        || state.borrow().source.is_some()
                    {
                        state.borrow_mut().event(ShellDragEvent::RemoteFinished {
                            id,
                            outcome: RemoteDragOutcome::Failed("another drag is active".into()),
                            completion_confirmed: true,
                        });
                        continue;
                    }
                    match ReceiverProcess::spawn(id.clone(), path, lifetime) {
                        Ok(process) => {
                            let now = Instant::now();
                            lock(&shared).remote = Some(RemoteAuthority {
                                id: id.clone(),
                                expires: now + lifetime,
                                lease: now + lifetime,
                                authorized: false,
                                started: false,
                                released: false,
                                cancelled: false,
                            });
                            receiver = Some(process);
                            for edge in &edges {
                                unsafe {
                                    let _ = ShowWindow(edge.hwnd, SW_HIDE);
                                }
                            }
                        }
                        Err(error) => {
                            state.borrow_mut().event(ShellDragEvent::RemoteFinished {
                                id,
                                outcome: RemoteDragOutcome::Failed(error.to_string()),
                                completion_confirmed: true,
                            });
                        }
                    }
                }
            }
        }
        {
            let mut state = state.borrow_mut();
            let now = Instant::now();
            if state.source.as_ref().is_some_and(|source| {
                now >= source.expires
                    || source
                        .handoff_deadline
                        .is_some_and(|deadline| now >= deadline)
            }) {
                state.cancel_source("source drag expired or OLE cancellation was not acknowledged");
            }
            if state
                .source
                .as_ref()
                .is_some_and(|source| source.terminated)
            {
                state.source = None;
            }
            if state.source.is_none() {
                state.stop_hooks();
            }
        }
        if let Some(process) = receiver.as_mut()
            && let Some(outcome) = process.poll(&shared, &state)
        {
            // Confirmation is published only after the exact helper has stopped,
            // so its pinned source handle cannot race the daemon's stage cleanup.
            let event = receiver.take().unwrap().finish(outcome);
            lock(&shared).remote = None;
            state.borrow_mut().event(event);
            for edge in &edges {
                unsafe {
                    let _ = ShowWindow(edge.hwnd, SW_SHOWNOACTIVATE);
                }
            }
        }
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) }.0;
        if result <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    lock(&shared).shutdown = true;
    state.borrow_mut().cancel_source("drag service stopped");
    state.borrow_mut().stop_hooks();
    edges.clear();
    unsafe {
        let _ = KillTimer(None, timer);
    }
    STA.with(|slot| *slot.borrow_mut() = Weak::new());
    Ok(())
}

thread_local! { static MODAL: RefCell<Option<Arc<Mutex<Shared>>>> = const { RefCell::new(None) }; }

unsafe extern "system" fn drag_timer(_: HWND, _: u32, _: usize, _: u32) {
    let decision = MODAL.with(|slot| {
        slot.borrow().as_ref().and_then(|shared| {
            let shared = lock(shared);
            shared
                .remote
                .as_ref()
                .filter(|remote| remote.started && remote.authorized)
                .map(|remote| remote.decision(Instant::now(), false, shared.shutdown))
        })
    });
    if matches!(decision, Some(Decision::Continue | Decision::Drop)) {
        unsafe {
            let capture = windows::Win32::UI::Input::KeyboardAndMouse::GetCapture();
            let mut point = Default::default();
            if !capture.is_invalid()
                && GetCursorPos(&mut point).is_ok()
                && windows::Win32::Graphics::Gdi::ScreenToClient(capture, &mut point).as_bool()
            {
                let position = ((point.y as u32 & 0xffff) << 16) | (point.x as u32 & 0xffff);
                // A background OLE helper does not reliably receive the mouse
                // messages that update its drop target. Sample the real cursor
                // and post only to this thread's OLE capture window, converting
                // to that window's client coordinates (including DPI mapping).
                // Only an authenticated physical release selects button-up;
                // otherwise retain the authorized source's held left button.
                // These messages never change global cursor or button state.
                let released = decision == Some(Decision::Drop);
                let mut keys = if released { 0 } else { MK_LBUTTON.0 };
                if GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 {
                    keys |= MK_SHIFT.0;
                }
                if GetAsyncKeyState(VK_CONTROL.0 as i32) < 0 {
                    keys |= MK_CONTROL.0;
                }
                let _ = PostMessageW(
                    Some(capture),
                    if released { WM_LBUTTONUP } else { WM_MOUSEMOVE },
                    WPARAM(keys as usize),
                    LPARAM(position as isize),
                );
            }
        }
    } else if decision == Some(Decision::Cancel) {
        // Escape is private to this helper's queue; process supervision remains
        // the fallback if the target or the native modal loop stops pumping.
        unsafe {
            let _ = PostThreadMessageW(
                GetCurrentThreadId(),
                WM_KEYDOWN,
                WPARAM(VK_ESCAPE.0 as usize),
                LPARAM(0),
            );
        }
    }
}

#[cfg(test)]
#[path = "shell_drag_target_fixture.rs"]
mod target_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactive_service_starts_and_joins_without_touching_input() {
        let mut service = ShellDragService::start(vec![]).unwrap();
        assert!(!service.source_drag_waiting());
        service.shutdown();
        assert!(service.worker.is_none());
    }

    fn authority() -> RemoteAuthority {
        let now = Instant::now();
        RemoteAuthority {
            id: "session-a".into(),
            expires: now + MAX_LIFETIME,
            lease: now + MAX_LEASE,
            authorized: true,
            started: true,
            released: false,
            cancelled: false,
        }
    }

    #[test]
    #[ignore = "requires built shell-drag-fixture example via BOUNDLESS_SHELL_DRAG_FIXTURE_EXE; private desktop only"]
    fn receiver_process_fixture_bounds_ole_stall_eof_crash_and_shutdown() {
        let program = std::env::var_os("BOUNDLESS_SHELL_DRAG_FIXTURE_EXE")
            .expect("build the private desktop fixture and set its exact executable path");
        let directory =
            std::env::temp_dir().join(format!("boundless-ole-process-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.txt");
        std::fs::write(&path, b"synthetic fixture").unwrap();
        let (events, _event_rx) = mpsc::sync_channel(64);
        let state = Rc::new(RefCell::new(StaState {
            source: None,
            events,
            mouse_hook: None,
            keyboard_hook: None,
            source_waiting: Arc::new(AtomicBool::new(false)),
            shared: Arc::new(Mutex::new(Shared::default())),
        }));
        for mode in [
            "cancel_before_start",
            "crash_before_start",
            "lease",
            "eof",
            "shutdown",
        ] {
            let id = uuid::Uuid::new_v4().to_string();
            let mut command = std::process::Command::new(&program);
            command.arg(SHELL_DRAG_HELPER_FLAG);
            let mut child = ReceiverProcess::spawn_command(
                command,
                id.clone(),
                path.clone(),
                Duration::from_secs(5),
            )
            .unwrap();
            let mut remote = authority();
            remote.id = id;
            remote.authorized = false;
            remote.started = false;
            let shared = Arc::new(Mutex::new(Shared {
                shutdown: false,
                source_probe: None,
                remote: Some(remote),
            }));
            let startup = Instant::now();
            while !child.ready {
                assert!(
                    child.poll(&shared, &state).is_none(),
                    "{mode}: helper failed before preparation"
                );
                assert!(
                    startup.elapsed() < Duration::from_secs(3),
                    "{mode}: helper preparation timed out"
                );
                thread::sleep(Duration::from_millis(20));
            }
            assert!(
                OpenOptions::new().write(true).open(&path).is_err(),
                "{mode}: prepared helper must pin its source file"
            );
            if !matches!(mode, "cancel_before_start" | "crash_before_start") {
                let mut shared = lock(&shared);
                let remote = shared.remote.as_mut().unwrap();
                remote.authorized = true;
                remote.lease = Instant::now() + Duration::from_millis(200);
            }
            assert!(child.poll(&shared, &state).is_none());
            let before = Instant::now();
            let mut outcome = RemoteDragOutcome::Cancelled;
            if mode == "cancel_before_start" {
                lock(&shared).remote.as_mut().unwrap().cancelled = true;
                loop {
                    if let Some(finished) = child.poll(&shared, &state) {
                        outcome = finished;
                        break;
                    }
                    assert!(before.elapsed() < Duration::from_secs(2));
                    thread::sleep(Duration::from_millis(20));
                }
            } else if mode == "crash_before_start" {
                child.child.kill().unwrap();
                child.child.wait().unwrap();
                outcome = child.poll(&shared, &state).unwrap();
            } else if mode == "lease" {
                loop {
                    if let Some(finished) = child.poll(&shared, &state) {
                        assert_eq!(finished, RemoteDragOutcome::Cancelled);
                        outcome = finished;
                        break;
                    }
                    assert!(
                        before.elapsed() < Duration::from_secs(2),
                        "lease did not retire blocked OLE"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
            } else if mode == "eof" {
                let (closed, _) = mpsc::sync_channel(1);
                child.control = closed;
                loop {
                    if child.child.try_wait().unwrap().is_some() {
                        break;
                    }
                    assert!(
                        before.elapsed() < Duration::from_secs(2),
                        "EOF did not retire blocked OLE"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
            }
            let event = child.finish(outcome);
            let ShellDragEvent::RemoteFinished {
                completion_confirmed,
                outcome,
                ..
            } = event
            else {
                panic!("receiver must emit its terminal event");
            };
            assert_eq!(outcome, RemoteDragOutcome::Cancelled);
            if mode == "cancel_before_start" {
                assert!(
                    completion_confirmed,
                    "normal cancellation must be confirmed"
                );
            } else if mode == "crash_before_start" {
                assert!(
                    !completion_confirmed,
                    "process death is not native completion"
                );
            }
            assert!(
                OpenOptions::new().write(true).open(&path).is_ok(),
                "{mode}: completion must release the helper's source handle"
            );
            assert!(
                before.elapsed() < Duration::from_secs(2),
                "{mode}: exact child cleanup blocked"
            );
        }
        let mut malformed = std::process::Command::new(&program)
            .arg(SHELL_DRAG_HELPER_FLAG)
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        malformed
            .stdin
            .take()
            .unwrap()
            .write_all(b"{invalid}\n")
            .unwrap();
        let started = Instant::now();
        loop {
            if let Some(status) = malformed.try_wait().unwrap() {
                assert!(!status.success());
                break;
            }
            if started.elapsed() >= Duration::from_secs(2) {
                let _ = malformed.kill();
                panic!("malformed bootstrap did not end helper");
            }
            thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn helper_pipe_frames_reject_truncation_oversize_and_unknown_fields() {
        for bytes in [b"".as_slice(), b"{}", b"{}\n", b"{\"authorized\":true,\"lease_ms\":1,\"released\":false,\"cancelled\":false,\"extra\":1}\n"] {
            assert!(read_frame::<Pulse>(&mut std::io::Cursor::new(bytes), 1024).is_err());
        }
        let bytes = vec![b'x'; 1025];
        assert!(read_frame::<Pulse>(&mut std::io::Cursor::new(bytes), 1024).is_err());
    }

    #[test]
    fn source_release_is_irrevocable_and_only_committed_handoff_can_drop() {
        let directory =
            std::env::temp_dir().join(format!("boundless-source-state-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.txt");
        std::fs::write(&path, b"synthetic source").unwrap();
        for phase in [
            SourcePhase::Preparing,
            SourcePhase::CancellingOle,
            SourcePhase::HandedOff,
            SourcePhase::Forwarding,
        ] {
            let (events, received) = mpsc::sync_channel(8);
            let mut state = StaState {
                source: Some(SourceSession {
                    id: "synthetic".into(),
                    zone_id: "right".into(),
                    _data: file_data(&path).unwrap(),
                    foreground: HWND::default(),
                    foreground_process: 0,
                    bounds: [0, 0, 2, 10],
                    expires: Instant::now() + MAX_LIFETIME,
                    phase,
                    handoff_deadline: None,
                    terminated: false,
                }),
                events,
                mouse_hook: None,
                keyboard_hook: None,
                source_waiting: Arc::new(AtomicBool::new(true)),
                shared: Arc::new(Mutex::new(Shared::default())),
            };
            state.physical_end(true);
            assert!(!state.source_waiting.load(Ordering::Acquire));
            assert!(state.source.as_ref().unwrap().terminated);
            if phase == SourcePhase::Forwarding {
                assert!(matches!(
                    received.try_recv().unwrap(),
                    ShellDragEvent::SourceReleased { .. }
                ));
            } else {
                assert!(matches!(
                    received.try_recv().unwrap(),
                    ShellDragEvent::SourceCancelled { .. }
                ));
            }
            state.physical_end(true);
            assert!(
                received.try_recv().is_err(),
                "a later release must not revive the same drag id"
            );
            assert!(
                OpenOptions::new().write(true).open(&path).is_err(),
                "input callback must retain COM until the normal STA loop cleans up"
            );
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn hiding_admission_edges_preserves_handoff_until_physical_release() {
        let directory =
            std::env::temp_dir().join(format!("boundless-source-zones-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.txt");
        std::fs::write(&path, b"synthetic source").unwrap();
        for phase in [
            SourcePhase::Preparing,
            SourcePhase::HandedOff,
            SourcePhase::Forwarding,
        ] {
            let (events, received) = mpsc::sync_channel(8);
            let mut state = StaState {
                source: Some(SourceSession {
                    id: "synthetic".into(),
                    zone_id: "right".into(),
                    _data: file_data(&path).unwrap(),
                    foreground: HWND::default(),
                    foreground_process: 0,
                    bounds: [0, 0, 2, 10],
                    expires: Instant::now() + MAX_LIFETIME,
                    phase,
                    handoff_deadline: None,
                    terminated: false,
                }),
                events,
                mouse_hook: None,
                keyboard_hook: None,
                source_waiting: Arc::new(AtomicBool::new(true)),
                shared: Arc::new(Mutex::new(Shared::default())),
            };
            state.changing_zones(&[]); // daemon activated capture and hides edges
            if phase == SourcePhase::Preparing {
                assert!(state.source.is_none());
                assert!(matches!(
                    received.try_recv().unwrap(),
                    ShellDragEvent::SourceCancelled { .. }
                ));
            } else {
                assert!(received.try_recv().is_err());
                state.source.as_mut().unwrap().phase = SourcePhase::Forwarding;
                state.physical_end(true);
                assert!(matches!(
                    received.try_recv().unwrap(),
                    ShellDragEvent::SourceReleased { .. }
                ));
            }
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn native_button_state_never_authorizes_a_drop() {
        let shared = Arc::new(Mutex::new(Shared {
            shutdown: false,
            source_probe: None,
            remote: Some(authority()),
        }));
        let source: IDropSource = RemoteSource {
            shared: shared.clone(),
            id: "session-a".into(),
        }
        .into();
        unsafe {
            assert_eq!(source.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)), S_OK);
            assert_eq!(source.QueryContinueDrag(false, MK_LBUTTON), S_OK);
            lock(&shared).remote.as_mut().unwrap().released = true;
            assert_eq!(
                source.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)),
                DRAGDROP_S_DROP
            );
            lock(&shared).remote.as_mut().unwrap().cancelled = true;
            assert_eq!(
                source.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)),
                DRAGDROP_S_CANCEL
            );
        }
    }

    #[test]
    fn native_feedback_acknowledges_drag_start_without_an_input_change() {
        // DoDragDrop reports its initial target/cursor through GiveFeedback.
        // QueryContinueDrag is driven by keyboard/button changes, which the
        // source PC withholds until this receiver acknowledges native startup.
        for effect in [DROPEFFECT_COPY, DROPEFFECT_NONE] {
            let mut remote = authority();
            remote.started = false;
            let id = remote.id.clone();
            let shared = Arc::new(Mutex::new(Shared {
                shutdown: false,
                source_probe: None,
                remote: Some(remote),
            }));
            let source: IDropSource = RemoteSource {
                shared: shared.clone(),
                id,
            }
            .into();
            assert_eq!(
                unsafe { source.GiveFeedback(effect) },
                DRAGDROP_S_USEDEFAULTCURSORS
            );
            assert!(
                lock(&shared).remote.as_ref().unwrap().started,
                "native feedback must unblock the source before another input event"
            );
            // Feedback acknowledges a running COPY drag, never a physical drop.
            assert_eq!(
                unsafe { source.QueryContinueDrag(false, MODIFIERKEYS_FLAGS(0)) },
                S_OK
            );
        }
    }

    #[test]
    fn native_start_feedback_preserves_session_lease_and_release_authority() {
        for denied in [
            "not_authorized",
            "stale_session",
            "lease_expired",
            "lifetime_expired",
            "cancelled",
            "shutdown",
            "released_before_start",
        ] {
            let mut remote = authority();
            remote.started = false;
            let id = if denied == "stale_session" {
                "stale-session".into()
            } else {
                remote.id.clone()
            };
            match denied {
                "not_authorized" => remote.authorized = false,
                "lease_expired" => remote.lease = Instant::now(),
                "lifetime_expired" => remote.expires = Instant::now(),
                "cancelled" => remote.cancelled = true,
                "released_before_start" => remote.released = true,
                _ => {}
            }
            let shared = Arc::new(Mutex::new(Shared {
                shutdown: denied == "shutdown",
                source_probe: None,
                remote: Some(remote),
            }));
            let source: IDropSource = RemoteSource {
                shared: shared.clone(),
                id,
            }
            .into();
            let _ = unsafe { source.GiveFeedback(DROPEFFECT_COPY) };
            assert!(
                !lock(&shared).remote.as_ref().unwrap().started,
                "native feedback must not restore {denied} authority"
            );
        }

        let mut remote = authority();
        remote.started = false;
        let shared = Arc::new(Mutex::new(Shared {
            shutdown: false,
            source_probe: None,
            remote: Some(remote),
        }));
        let source: IDropSource = RemoteSource {
            shared: shared.clone(),
            id: "session-a".into(),
        }
        .into();
        assert_eq!(
            unsafe { source.QueryContinueDrag(true, MK_LBUTTON) },
            DRAGDROP_S_CANCEL
        );
        assert!(!lock(&shared).remote.as_ref().unwrap().started);
    }

    #[test]
    fn expiry_broker_loss_escape_and_stale_session_cancel_even_after_release() {
        let mut remote = authority();
        remote.released = true;
        assert_eq!(
            remote.decision(remote.lease, false, false),
            Decision::Cancel
        );
        assert_eq!(
            remote.decision(Instant::now(), true, false),
            Decision::Cancel
        );
        assert_eq!(
            remote.decision(Instant::now(), false, true),
            Decision::Cancel
        );
        let source: IDropSource = RemoteSource {
            shared: Arc::new(Mutex::new(Shared {
                shutdown: false,
                source_probe: None,
                remote: Some(remote),
            })),
            id: "stale-session".into(),
        }
        .into();
        assert_eq!(
            unsafe { source.QueryContinueDrag(false, MK_LBUTTON) },
            DRAGDROP_S_CANCEL
        );
    }

    #[test]
    fn hdrop_parser_rejects_multiple_files_and_malformed_data() {
        let path = Path::new("C:\\fixture\\single.txt");
        let bytes = hdrop_bytes(path);
        assert_eq!(parse_hdrop(&bytes).unwrap(), path);
        assert!(parse_hdrop(&[]).is_err());
        let mut multiple = bytes.clone();
        let end = multiple.len();
        multiple[end - 2] = b'x';
        multiple.extend_from_slice(&[0, 0, 0, 0]);
        assert!(parse_hdrop(&multiple).is_err());
        let mut malformed = bytes.clone();
        malformed[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_hdrop(&malformed).is_err());
        let mut ansi = bytes;
        ansi[16..20].fill(0);
        assert!(parse_hdrop(&ansi).is_err());
    }

    #[test]
    fn source_scope_rejects_network_stream_relative_and_directory_paths() {
        for path in [
            "\\\\server\\share\\file",
            "C:file",
            "C:\\file:stream",
            "C:\\folder\\..\\file",
        ] {
            assert!(validate_local_file(Path::new(path)).is_err(), "{path}");
        }
        assert!(validate_local_file(&std::env::temp_dir()).is_err());
    }

    #[test]
    fn real_com_data_object_round_trips_only_synthetic_fixture_file() {
        let directory =
            std::env::temp_dir().join(format!("boundless-ole-fixture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.txt");
        std::fs::write(&path, b"synthetic fixture").unwrap();
        {
            let object = file_data(&path).unwrap();
            assert_eq!(source_path(&object).unwrap(), path);
            assert_eq!(unsafe { object.QueryGetData(&hdrop_format()) }, S_OK);
            let mut unsupported = hdrop_format();
            unsupported.cfFormat = 13;
            assert_eq!(unsafe { object.QueryGetData(&unsupported) }, DV_E_FORMATETC);
            assert!(OpenOptions::new().write(true).open(&path).is_err());
            assert!(std::fs::remove_file(&path).is_err());
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn edge_windows_are_narrow_unique_and_bounded() {
        let mut zone = EdgeDropZone {
            id: "right".into(),
            peer_id: "peer".into(),
            left: 1918,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(validate_zones(&[zone.clone()]).is_ok());
        assert!(validate_zones(&[zone.clone(), zone.clone()]).is_err());
        zone.left = 0;
        assert!(zone.validate().is_err());
        zone.right = i32::MIN;
        assert!(zone.validate().is_err());
    }
}
