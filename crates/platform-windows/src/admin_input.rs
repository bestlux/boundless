//! Persisted local consent and service-owned launch of the narrow input helper.
//!
//! The opt-in is machine-protected. Only the explicit UAC helper may enable it;
//! the installed service can revoke it and resume the fixed helper for its exact
//! fresh tray broker. There is no user-supplied executable, token or command.

use std::{
    ffi::OsStr,
    os::windows::ffi::OsStrExt,
    ptr,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail};
use ipc_api::{
    boundless::v1::{
        AdminInputResumeReply, AdminInputStatusReply, Empty,
        admin_input_service_client::AdminInputServiceClient,
        admin_input_service_server::{AdminInputService, AdminInputServiceServer},
    },
    client_identity::ControlClientIdentity,
};
use tonic::{Request, Response, Status};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, FILETIME, HANDLE, LocalFree, WAIT_OBJECT_0},
    Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        DACL_SECURITY_INFORMATION, DuplicateTokenEx, GROUP_SECURITY_INFORMATION,
        GetTokenInformation, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        SECURITY_ATTRIBUTES, SecurityImpersonation, TOKEN_ALL_ACCESS, TOKEN_ELEVATION,
        TOKEN_LINKED_TOKEN, TOKEN_QUERY, TOKEN_STATISTICS, TokenElevation, TokenLinkedToken,
        TokenPrimary, TokenSessionId, TokenStatistics,
    },
    Storage::FileSystem::{WRITE_DAC, WRITE_OWNER},
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY,
            REG_DWORD, REG_OPTION_NON_VOLATILE, RRF_RT_REG_DWORD, RegCloseKey, RegCreateKeyExW,
            RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetKeySecurity, RegSetValueExW,
        },
        RemoteDesktop::WTSQueryUserToken,
        Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
            QueryServiceConfigW, QueryServiceStatusEx, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO,
            SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS_PROCESS,
            SERVICE_WIN32_OWN_PROCESS,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
            GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_INFORMATION,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, ResumeThread, STARTUPINFOW,
            TerminateProcess, WaitForSingleObject,
        },
    },
    UI::Shell::CommandLineToArgvW,
};

use crate::process_identity::{
    ImageTrustState, WindowsProcessIdentity, canonical_paths_equal, current_process_identity,
    expected_boundless_image, process_identity, validate_injector_pair,
};

const CONSENT_KEY: &str = r"SOFTWARE\Boundless\AdministratorInput";
// The owner must be Administrators, not the approving user's SID: ownership
// would otherwise let the filtered tray token rewrite this DACL later.
const CONSENT_SDDL: &str = "O:BAG:BAD:P(A;;KA;;;SY)(A;;KA;;;BA)(A;;KR;;;BU)";
const MAX_MESSAGE_BYTES: usize = 4096;
type BrokerVerifier = dyn Fn(&ControlClientIdentity) -> bool + Send + Sync;

#[derive(Debug)]
struct Handle(HANDLE);
// Owned Windows handles are process-wide. No thread impersonation is retained.
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// A failed validation, panic, or canceled launch worker must not orphan a
/// suspended high-integrity process. Ownership transfers only after resume.
struct SuspendedChild {
    process: Option<Handle>,
    thread: Handle,
    process_id: u32,
}

impl SuspendedChild {
    fn new(info: PROCESS_INFORMATION) -> Self {
        Self {
            process: Some(Handle(info.hProcess)),
            thread: Handle(info.hThread),
            process_id: info.dwProcessId,
        }
    }

    fn resume(mut self) -> Result<Handle> {
        if unsafe { ResumeThread(self.thread.0) } == u32::MAX {
            return Err(std::io::Error::last_os_error())
                .context("resume verified administrator-input helper");
        }
        Ok(self.process.take().expect("suspended child owns process"))
    }
}

impl Drop for SuspendedChild {
    fn drop(&mut self) {
        if let Some(process) = self.process.as_ref() {
            unsafe {
                TerminateProcess(process.0, 1);
            }
        }
    }
}

struct RegistryKey(HKEY);
impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe {
            RegCloseKey(self.0);
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(Some(0)).collect()
}

fn token_value<T: Copy>(token: HANDLE, class: i32) -> Result<T> {
    let mut result = std::mem::MaybeUninit::<T>::uninit();
    let mut returned = 0;
    if unsafe {
        GetTokenInformation(
            token,
            class,
            result.as_mut_ptr().cast(),
            std::mem::size_of::<T>() as u32,
            &mut returned,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("read admin-input token information");
    }
    if returned != std::mem::size_of::<T>() as u32 {
        bail!("unexpected admin-input token size");
    }
    Ok(unsafe { result.assume_init() })
}

fn creation_time(process: HANDLE) -> Result<u64> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(std::io::Error::last_os_error())
            .context("read admin-input process incarnation");
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn open_process(pid: u32) -> Result<Handle> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error()).context("open admin-input process");
    }
    Ok(Handle(handle))
}

fn process_token(process: HANDLE) -> Result<Handle> {
    let mut token = ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error()).context("open admin-input process token");
    }
    Ok(Handle(token))
}

/// A missing consent value means disabled; malformed/inaccessible state fails closed.
pub fn consent_enabled(sid: &str) -> Result<bool> {
    if !crate::runtime::validate_allowed_user_sid_shape(sid) {
        bail!("invalid consent user SID");
    }
    let mut key = ptr::null_mut();
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(CONSENT_KEY).as_ptr(),
            0,
            KEY_READ | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result as i32))
            .context("read administrator-input consent");
    }
    let key = RegistryKey(key);
    let mut enabled = 0u32;
    let mut len = std::mem::size_of_val(&enabled) as u32;
    let result = unsafe {
        RegGetValueW(
            key.0,
            ptr::null(),
            wide(sid).as_ptr(),
            RRF_RT_REG_DWORD,
            ptr::null_mut(),
            (&mut enabled as *mut u32).cast(),
            &mut len,
        )
    };
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result as i32))
            .context("read administrator-input choice");
    }
    Ok(enabled == 1 && len == 4)
}

/// Called only by the authenticated same-user high-integrity helper after its
/// explicit launch has attached, or by the LocalSystem service when revoking.
pub(crate) fn write_consent(sid: &str, enabled: bool) -> Result<()> {
    let identity = current_process_identity()?;
    if !crate::runtime::validate_allowed_user_sid_shape(sid)
        || (enabled && (!identity.is_high_elevated() || identity.user_sid != sid))
        || (!enabled && identity.user_sid != "S-1-5-18")
    {
        bail!("administrator-input consent authority rejected");
    }
    if enabled
        && !canonical_paths_equal(
            &identity.image_path,
            &expected_boundless_image("boundless-input-injector.exe")?,
        )?
    {
        bail!("consent must come from the installed input helper");
    }
    let mut descriptor = ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(CONSENT_SDDL).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("build consent security descriptor");
    }
    struct Descriptor(*mut std::ffi::c_void);
    impl Drop for Descriptor {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
    let descriptor = Descriptor(descriptor);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    let mut key = ptr::null_mut();
    let result = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(CONSENT_KEY).as_ptr(),
            0,
            ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_WOW64_64KEY | WRITE_DAC | WRITE_OWNER,
            &attributes,
            &mut key,
            ptr::null_mut(),
        )
    };
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result as i32))
            .context("open administrator-input consent for update");
    }
    let key = RegistryKey(key);
    // Apply the protected DACL even when upgrading an existing key.
    let result = unsafe {
        RegSetKeySecurity(
            key.0,
            OWNER_SECURITY_INFORMATION
                | GROUP_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    };
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result as i32))
            .context("protect administrator-input consent");
    }
    let value = u32::from(enabled).to_ne_bytes();
    let result = unsafe {
        RegSetValueExW(
            key.0,
            wide(sid).as_ptr(),
            0,
            REG_DWORD,
            value.as_ptr(),
            value.len() as u32,
        )
    };
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result as i32))
            .context("save administrator-input choice");
    }
    Ok(())
}

/// MSI calls this exact operation under its service token on a real uninstall.
/// Upgrade removal deliberately does not invoke it, preserving the user's choice.
pub(crate) fn remove_consent_for_uninstall() -> Result<()> {
    let identity = current_process_identity()?;
    if identity.user_sid != "S-1-5-18"
        || identity.session_id != 0
        || !canonical_paths_equal(
            &identity.image_path,
            &expected_boundless_image("boundless-input-injector.exe")?,
        )?
    {
        bail!("only the installed MSI service context may remove persistent input consent");
    }
    let mut key = ptr::null_mut();
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            wide(r"SOFTWARE\Boundless").as_ptr(),
            0,
            KEY_ALL_ACCESS | KEY_WOW64_64KEY,
            &mut key,
        )
    };
    if result == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result as i32))
            .context("open uninstall consent parent");
    }
    let key = RegistryKey(key);
    let result = unsafe { RegDeleteTreeW(key.0, wide("AdministratorInput").as_ptr()) };
    if result != 0 && result != ERROR_FILE_NOT_FOUND {
        return Err(std::io::Error::from_raw_os_error(result as i32))
            .context("remove administrator-input consent");
    }
    Ok(())
}

fn validate_service(identity: &WindowsProcessIdentity) -> Result<()> {
    if identity.user_sid != "S-1-5-18"
        || identity.session_id != 0
        || identity.image_trust == ImageTrustState::Invalid
        || !canonical_paths_equal(
            &identity.image_path,
            &expected_boundless_image("boundless-service.exe")?,
        )?
    {
        bail!("administrator-input requires the installed LocalSystem service");
    }
    Ok(())
}

pub(crate) fn service_process_id() -> Result<u32> {
    struct ServiceHandle(windows_sys::Win32::System::Services::SC_HANDLE);
    impl Drop for ServiceHandle {
        fn drop(&mut self) {
            unsafe {
                CloseServiceHandle(self.0);
            }
        }
    }
    let manager = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT) };
    if manager.is_null() {
        return Err(std::io::Error::last_os_error())
            .context("open service manager for administrator input");
    }
    let manager = ServiceHandle(manager);
    let service = unsafe {
        OpenServiceW(
            manager.0,
            wide("BoundlessService").as_ptr(),
            SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
        )
    };
    if service.is_null() {
        return Err(std::io::Error::last_os_error())
            .context("query installed administrator-input service");
    }
    let service = ServiceHandle(service);
    let mut needed = 0;
    unsafe {
        QueryServiceConfigW(service.0, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 || needed > 64 * 1024 {
        bail!("administrator-input service configuration unavailable");
    }
    let mut config_buffer = vec![0u8; needed as usize];
    if unsafe {
        QueryServiceConfigW(
            service.0,
            config_buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error())
            .context("read administrator-input service configuration");
    }
    let config = unsafe {
        config_buffer
            .as_ptr()
            .cast::<QUERY_SERVICE_CONFIGW>()
            .read_unaligned()
    };
    let account = unsafe { wide_string(config.lpServiceStartName) };
    if config.dwServiceType != SERVICE_WIN32_OWN_PROCESS
        || !account.eq_ignore_ascii_case("LocalSystem")
    {
        bail!("administrator-input requires the installed LocalSystem own-process service");
    }
    let mut count = 0;
    let argv = unsafe { CommandLineToArgvW(config.lpBinaryPathName, &mut count) };
    if argv.is_null() || count == 0 {
        bail!("administrator-input service executable unavailable");
    }
    let executable = unsafe { wide_string(*argv) };
    unsafe {
        LocalFree(argv.cast());
    }
    let executable = std::path::PathBuf::from(executable);
    if !canonical_paths_equal(
        &executable,
        &expected_boundless_image("boundless-service.exe")?,
    )? || crate::process_identity::authenticode_trust(&executable) == ImageTrustState::Invalid
    {
        bail!("administrator-input service executable was not the valid installed image");
    }
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0;
    if unsafe {
        QueryServiceStatusEx(
            service.0,
            SC_STATUS_PROCESS_INFO,
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
            std::mem::size_of_val(&status) as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error())
            .context("query administrator-input service process");
    }
    if status.dwCurrentState != SERVICE_RUNNING || status.dwProcessId == 0 {
        bail!("administrator-input service is unavailable");
    }
    Ok(status.dwProcessId)
}

unsafe fn wide_string(value: *const u16) -> String {
    if value.is_null() {
        return String::new();
    }
    let mut len = 0;
    while unsafe { *value.add(len) } != 0 {
        len += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(value, len) })
}

async fn client(endpoint: &str) -> Result<AdminInputServiceClient<tonic::transport::Channel>> {
    let pid = service_process_id()?;
    let channel = control_plane_client::channel_to_named_pipe_service(endpoint, pid).await?;
    if service_process_id()? != pid {
        bail!("administrator-input service changed while connecting");
    }
    Ok(AdminInputServiceClient::new(channel)
        .max_decoding_message_size(MAX_MESSAGE_BYTES)
        .max_encoding_message_size(MAX_MESSAGE_BYTES))
}

pub async fn disable(endpoint: &str) -> Result<()> {
    let mut client = client(endpoint).await?;
    if client.disable(Empty {}).await?.into_inner().enabled {
        bail!("administrator-input revocation was not confirmed");
    }
    Ok(())
}

pub async fn resume(endpoint: &str) -> Result<crate::elevated_input::ExplicitInjectorLaunch> {
    let mut client = client(endpoint).await?;
    let reply = client.resume(Empty {}).await?.into_inner();
    crate::elevated_input::launch_from_service(reply)
}

#[derive(Clone)]
pub struct AdminInputServiceImpl {
    allowed_sid: String,
    broker_is_fresh: Arc<BrokerVerifier>,
    launched: Arc<Mutex<Option<Handle>>>,
}

impl AdminInputServiceImpl {
    pub fn new(
        allowed_sid: String,
        broker_is_fresh: impl Fn(&ControlClientIdentity) -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        validate_service(&current_process_identity()?)?;
        if !crate::runtime::validate_allowed_user_sid_shape(&allowed_sid) {
            bail!("invalid administrator-input allowed user");
        }
        Ok(Self {
            allowed_sid,
            broker_is_fresh: Arc::new(broker_is_fresh),
            launched: Arc::new(Mutex::new(None)),
        })
    }

    pub fn into_server(self) -> AdminInputServiceServer<Self> {
        AdminInputServiceServer::new(self)
            .max_decoding_message_size(MAX_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_MESSAGE_BYTES)
    }

    fn authenticate(
        &self,
        client: &ControlClientIdentity,
    ) -> Result<(WindowsProcessIdentity, Handle)> {
        let pid = client
            .process_id
            .context("missing administrator-input client PID")?;
        let handle = open_process(pid)?;
        let identity = process_identity(pid)?;
        validate_client_fields(
            client,
            &identity,
            &self.allowed_sid,
            crate::runtime::active_console_session_id(),
            creation_time(handle.0)?,
        )?;
        if !canonical_paths_equal(
            &identity.image_path,
            &expected_boundless_image("boundlesstray.exe")?,
        )? {
            bail!("administrator-input client is not the installed tray");
        }
        Ok((identity, handle))
    }

    fn resume_sync(&self, client: &ControlClientIdentity) -> Result<AdminInputResumeReply> {
        let mut launched = self
            .launched
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (tray, tray_handle) = self.authenticate(client)?;
        if !(self.broker_is_fresh)(client) {
            bail!("administrator-input requires the current fresh broker");
        }
        if !consent_enabled(&self.allowed_sid)? {
            bail!("administrator-input has no saved local consent");
        }
        // A quick tray restart can beat the old helper's 250 ms parent watch.
        // Allow bounded cleanup, then recheck authority before creating anything.
        let cleanup_deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            let previous_exited = launched.as_ref().is_none_or(
                |process| unsafe { WaitForSingleObject(process.0, 0) } == WAIT_OBJECT_0,
            );
            if previous_exited
                && crate::elevated_input::direct_input_lane_available_for(
                    &tray.user_sid,
                    tray.session_id,
                )?
            {
                break;
            }
            if std::time::Instant::now() >= cleanup_deadline
                || !(self.broker_is_fresh)(client)
                || !consent_enabled(&self.allowed_sid)?
            {
                bail!("previous administrator-input helper cleanup remains pending");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let mut user_token = ptr::null_mut();
        if unsafe { WTSQueryUserToken(tray.session_id, &mut user_token) } == 0 {
            return Err(std::io::Error::last_os_error())
                .context("resolve administrator-input console token");
        }
        let user_token = Handle(user_token);
        let tray_token = process_token(tray_handle.0)?;
        let console_logon =
            token_value::<TOKEN_STATISTICS>(user_token.0, TokenStatistics)?.AuthenticationId;
        let tray_logon =
            token_value::<TOKEN_STATISTICS>(tray_token.0, TokenStatistics)?.AuthenticationId;
        if crate::runtime::token_user_sid_string(user_token.0)? != tray.user_sid
            || token_value::<u32>(user_token.0, TokenSessionId)? != tray.session_id
            || token_value::<TOKEN_ELEVATION>(user_token.0, TokenElevation)?.TokenIsElevated != 0
            || console_logon.LowPart != tray_logon.LowPart
            || console_logon.HighPart != tray_logon.HighPart
        {
            bail!("administrator-input console token does not match the selected tray logon");
        }
        let linked =
            Handle(token_value::<TOKEN_LINKED_TOKEN>(user_token.0, TokenLinkedToken)?.LinkedToken);
        if crate::runtime::token_user_sid_string(linked.0)? != tray.user_sid
            || token_value::<u32>(linked.0, TokenSessionId)? != tray.session_id
            || token_value::<TOKEN_ELEVATION>(linked.0, TokenElevation)?.TokenIsElevated == 0
        {
            bail!("administrator-input requires a same-user split administrator token");
        }
        let mut primary = ptr::null_mut();
        if unsafe {
            DuplicateTokenEx(
                linked.0,
                TOKEN_ALL_ACCESS,
                ptr::null(),
                SecurityImpersonation,
                TokenPrimary,
                &mut primary,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error())
                .context("duplicate administrator-input primary token");
        }
        let primary = Handle(primary);
        let helper_path = expected_boundless_image("boundless-input-injector.exe")?;
        if !helper_path.is_file()
            || crate::process_identity::authenticode_trust(&helper_path) == ImageTrustState::Invalid
        {
            bail!("installed administrator-input helper is missing or invalid");
        }
        let nonce = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let pipe_name = format!("boundless-elevated-input-v1-{}-{nonce}", tray.session_id);
        let mut command = wide(&format!(
            "\"{}\" --pipe-name {pipe_name} --launch-nonce {nonce} --origin-pid {} --origin-sid {} --origin-session {} --require-consent --service-pid {}",
            helper_path.display(),
            tray.process_id,
            tray.user_sid,
            tray.session_id,
            std::process::id()
        ));
        let application = helper_path
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let working_dir = helper_path
            .parent()
            .context("missing helper installation directory")?
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut desktop = wide(r"winsta0\default");
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: desktop.as_mut_ptr(),
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        let mut environment = ptr::null_mut();
        if unsafe { CreateEnvironmentBlock(&mut environment, primary.0, 0) } == 0 {
            return Err(std::io::Error::last_os_error())
                .context("create administrator-input user environment");
        }
        let created = unsafe {
            CreateProcessAsUserW(
                primary.0,
                application.as_ptr(),
                command.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                environment,
                working_dir.as_ptr(),
                &startup,
                &mut info,
            )
        };
        unsafe {
            DestroyEnvironmentBlock(environment);
        }
        if created == 0 {
            return Err(std::io::Error::last_os_error())
                .context("start administrator-input helper as selected user");
        }
        let child = SuspendedChild::new(info);
        // The guard terminates only our own suspended child on rejection/unwind.
        let helper = process_identity(child.process_id)?;
        validate_injector_pair(&tray, &helper, tray.process_id)?;
        let _ = self.authenticate(client)?;
        if !(self.broker_is_fresh)(client) || !consent_enabled(&self.allowed_sid)? {
            bail!("administrator-input authority changed during launch");
        }
        let reply = AdminInputResumeReply {
            process_id: child.process_id,
            endpoint: format!("npipe://./pipe/{pipe_name}"),
            launch_nonce: nonce,
            signature_trust: crate::elevated_input::signature_trust(helper.image_trust) as i32,
        };
        *launched = Some(child.resume()?);
        Ok(reply)
    }
}

fn validate_client_fields(
    client: &ControlClientIdentity,
    tray: &WindowsProcessIdentity,
    allowed_sid: &str,
    active_session: Option<u32>,
    created: u64,
) -> Result<()> {
    if client.process_id != Some(tray.process_id)
        || client.process_creation_time != Some(created)
        || client.user_sid.as_deref() != Some(allowed_sid)
        || tray.user_sid != allowed_sid
        || client.session_id != Some(tray.session_id)
        || active_session != Some(tray.session_id)
        || tray.session_id == 0
        || !tray.is_medium_unelevated()
        || tray.image_trust == ImageTrustState::Invalid
    {
        bail!("administrator-input client identity rejected");
    }
    Ok(())
}

fn request_identity(request: &Request<Empty>) -> Result<ControlClientIdentity, Status> {
    request
        .extensions()
        .get::<ControlClientIdentity>()
        .cloned()
        .ok_or_else(|| Status::permission_denied("verified local pipe identity required"))
}

#[tonic::async_trait]
impl AdminInputService for AdminInputServiceImpl {
    async fn get_status(
        &self,
        request: Request<Empty>,
    ) -> Result<Response<AdminInputStatusReply>, Status> {
        let client = request_identity(&request)?;
        let service = self.clone();
        tokio::task::spawn_blocking(move || {
            service
                .authenticate(&client)
                .map_err(|_| Status::permission_denied("installed selected-user tray required"))?;
            let enabled = consent_enabled(&service.allowed_sid)
                .map_err(|_| Status::unavailable("administrator-input choice unavailable"))?;
            Ok(Response::new(AdminInputStatusReply { enabled }))
        })
        .await
        .map_err(|_| Status::internal("administrator-input status worker failed"))?
    }
    async fn resume(
        &self,
        request: Request<Empty>,
    ) -> Result<Response<AdminInputResumeReply>, Status> {
        let client = request_identity(&request)?;
        let service = self.clone();
        tokio::task::spawn_blocking(move || {
            service.resume_sync(&client).map(Response::new).map_err(|error| {
                tracing::warn!(reason = %error, "administrator-input resume refused");
                Status::failed_precondition("administrator-input resume unavailable; verify saved consent, selected administrator account and fresh broker")
            })
        }).await.map_err(|_| Status::internal("administrator-input launch worker failed"))?
    }
    async fn disable(
        &self,
        request: Request<Empty>,
    ) -> Result<Response<AdminInputStatusReply>, Status> {
        let client = request_identity(&request)?;
        let service = self.clone();
        tokio::task::spawn_blocking(move || {
            let _launch_guard = service
                .launched
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            service
                .authenticate(&client)
                .map_err(|_| Status::permission_denied("installed selected-user tray required"))?;
            write_consent(&service.allowed_sid, false)
                .map_err(|_| Status::unavailable("administrator-input revocation failed"))?;
            Ok(Response::new(AdminInputStatusReply { enabled: false }))
        })
        .await
        .map_err(|_| Status::internal("administrator-input revocation worker failed"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suspended_fixture() -> SuspendedChild {
        // Re-exec this test binary only to list tests. It runs as the current
        // ordinary user, has no window, and never exercises the input backend.
        let executable = std::env::current_exe().unwrap();
        let application = executable
            .as_os_str()
            .encode_wide()
            .chain(Some(0))
            .collect::<Vec<_>>();
        let mut command = wide(&format!("\"{}\" --list", executable.display()));
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        assert_ne!(
            unsafe {
                windows_sys::Win32::System::Threading::CreateProcessW(
                    application.as_ptr(),
                    command.as_mut_ptr(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    CREATE_SUSPENDED | CREATE_NO_WINDOW,
                    ptr::null(),
                    ptr::null(),
                    &startup,
                    &mut info,
                )
            },
            0
        );
        SuspendedChild::new(info)
    }

    #[test]
    fn rejected_or_panicking_launch_reaps_its_suspended_child() {
        for unwind in [false, true] {
            let child = suspended_fixture();
            let watch = open_process(child.process_id).unwrap();
            if unwind {
                let result = std::panic::catch_unwind(move || {
                    let _child_guard = child;
                    panic!("simulated final authority validation failure");
                });
                assert!(result.is_err());
            } else {
                drop(child);
            }
            assert_eq!(
                unsafe { WaitForSingleObject(watch.0, 5_000) },
                WAIT_OBJECT_0
            );
        }
    }

    #[test]
    fn verified_resume_transfers_process_ownership_and_exits_normally() {
        let child = suspended_fixture();
        let process = child.resume().unwrap();
        assert_eq!(
            unsafe { WaitForSingleObject(process.0, 10_000) },
            WAIT_OBJECT_0
        );
        let mut code = 1;
        assert_ne!(
            unsafe {
                windows_sys::Win32::System::Threading::GetExitCodeProcess(process.0, &mut code)
            },
            0
        );
        assert_eq!(code, 0);
    }

    #[test]
    fn consent_descriptor_has_administrators_ownership_and_protected_acl() {
        use windows_sys::Win32::Security::{
            GetSecurityDescriptorControl, GetSecurityDescriptorOwner, IsWellKnownSid,
            SE_DACL_PROTECTED, WinBuiltinAdministratorsSid,
        };
        let mut descriptor = ptr::null_mut();
        assert_ne!(
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide(CONSENT_SDDL).as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    ptr::null_mut(),
                )
            },
            0
        );
        let mut owner = ptr::null_mut();
        let mut defaulted = 0;
        let mut control = 0;
        let mut revision = 0;
        assert_ne!(
            unsafe { GetSecurityDescriptorOwner(descriptor, &mut owner, &mut defaulted) },
            0
        );
        assert_ne!(
            unsafe { IsWellKnownSid(owner, WinBuiltinAdministratorsSid) },
            0
        );
        assert_ne!(
            unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) },
            0
        );
        assert_ne!(control & SE_DACL_PROTECTED, 0);
        unsafe {
            LocalFree(descriptor);
        }
    }

    #[test]
    #[ignore = "read-only installed-service identity probe; requires a running installed service"]
    fn installed_service_can_be_authenticated_from_the_ordinary_tray_account() {
        assert!(current_process_identity().unwrap().is_medium_unelevated());
        let pid =
            service_process_id().expect("SCM authenticates the canonical LocalSystem service");
        assert!(pid > 0);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _client = runtime
            .block_on(client(&control_plane_client::default_endpoint()))
            .expect("connected pipe belongs to the configured service PID in session zero");
    }

    fn identities() -> (ControlClientIdentity, WindowsProcessIdentity) {
        let tray = WindowsProcessIdentity {
            process_id: 123,
            user_sid: "S-1-5-21-1-2-3-1001".into(),
            session_id: 2,
            integrity_rid: 8192,
            elevated: false,
            image_path: "unused".into(),
            image_trust: ImageTrustState::UnsignedDogfood,
        };
        let client = ControlClientIdentity {
            process_id: Some(123),
            process_creation_time: Some(77),
            user_sid: Some(tray.user_sid.clone()),
            session_id: Some(2),
        };
        (client, tray)
    }
    #[test]
    fn resume_identity_rejects_every_unverified_or_changed_field() {
        let (client, tray) = identities();
        assert!(validate_client_fields(&client, &tray, &tray.user_sid, Some(2), 77).is_ok());
        for mutate in [
            |c: &mut ControlClientIdentity| c.process_id = None,
            |c: &mut ControlClientIdentity| c.process_creation_time = Some(78),
            |c: &mut ControlClientIdentity| c.user_sid = Some("S-1-5-18".into()),
            |c: &mut ControlClientIdentity| c.session_id = Some(3),
        ] {
            let mut changed = client.clone();
            mutate(&mut changed);
            assert!(validate_client_fields(&changed, &tray, &tray.user_sid, Some(2), 77).is_err());
        }
        assert!(validate_client_fields(&client, &tray, &tray.user_sid, None, 77).is_err());
        assert!(validate_client_fields(&client, &tray, &tray.user_sid, Some(3), 77).is_err());
        assert!(validate_client_fields(&client, &tray, "S-1-5-21-999", Some(2), 77).is_err());
        let mut elevated = tray.clone();
        elevated.elevated = true;
        elevated.integrity_rid = 12288;
        assert!(validate_client_fields(&client, &elevated, &tray.user_sid, Some(2), 77).is_err());
        let mut invalid = tray.clone();
        invalid.image_trust = ImageTrustState::Invalid;
        assert!(validate_client_fields(&client, &invalid, &tray.user_sid, Some(2), 77).is_err());
    }
    #[test]
    fn tcp_or_unverified_request_cannot_select_launch_authority() {
        assert!(request_identity(&Request::new(Empty {})).is_err());
        let (client, _) = identities();
        let mut request = Request::new(Empty {});
        request.extensions_mut().insert(client.clone());
        assert_eq!(request_identity(&request).unwrap(), client);
    }
    #[test]
    fn malformed_consent_sid_is_rejected_without_registry_access() {
        assert!(consent_enabled("S-1-5-21-1\\unexpected").is_err());
        assert!(consent_enabled("").is_err());
    }
}
