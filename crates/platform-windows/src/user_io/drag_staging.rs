//! A drag source owns temporary storage until Windows finishes consuming it.
//! Losing an exposed source without that confirmation deliberately retains it:
//! DoDragDrop can return before an asynchronous shell copy has finished.

use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

use anyhow::Result;

use super::UserIoLease;

const UNEXPOSED: u8 = 0;
const EXPOSED: u8 = 1;
const FINISHED: u8 = 2;

/// Clones share one cleanup decision. Dropping the last owner cleans up only
/// unexposed storage or storage whose native consumer confirmed completion. A
/// cleanup error preserves the private file; there is no timed retry or sweep.
#[derive(Clone, Debug)]
pub struct OwnedDragStaging {
    inner: Arc<StagingInner>,
}

#[derive(Debug)]
struct StagingInner {
    user_io: UserIoLease,
    temp_path: PathBuf,
    final_path: PathBuf,
    exposure: AtomicU8,
    storage: Option<platform::Storage>,
}

impl OwnedDragStaging {
    /// Create one private directory and an exclusively created file using its
    /// original basename. The file exists privately at both accessors' identical
    /// path; the caller must flush and close its writer before publish and must
    /// not expose that path to a native consumer before publish succeeds.
    pub async fn create(
        user_io: UserIoLease,
        root: PathBuf,
        file_name: String,
    ) -> Result<(Self, File)> {
        let retained_lease = user_io.clone();
        user_io
            .run_sync(move || {
                let (storage, file, temp_path, final_path) = platform::create(root, file_name)?;
                Ok((
                    Self {
                        inner: Arc::new(StagingInner {
                            user_io: retained_lease,
                            temp_path,
                            final_path,
                            exposure: AtomicU8::new(UNEXPOSED),
                            storage: Some(storage),
                        }),
                    },
                    file,
                ))
            })
            .await
    }

    pub fn final_path(&self) -> &Path {
        &self.inner.final_path
    }

    pub fn temp_path(&self) -> &Path {
        &self.inner.temp_path
    }

    /// Validate and pin the completed file before the caller exposes its path.
    /// Publication is that broker handoff; no rename or filesystem copy occurs.
    pub async fn publish(&self) -> Result<()> {
        let inner = self.inner.clone();
        self.inner
            .user_io
            .run_sync(move || {
                inner
                    .storage
                    .as_ref()
                    .expect("live staging storage")
                    .publish()
            })
            .await
    }

    /// Call before handing the path to the native broker. Exposure is sticky
    /// until confirm_finished; delayed duplicate exposure cannot undo completion.
    pub fn mark_exposed(&self) {
        let _ = self.inner.exposure.compare_exchange(
            UNEXPOSED,
            EXPOSED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// The caller must know that the native drag and any asynchronous shell data
    /// consumer have finished. A timeout or lost broker is not that evidence.
    pub fn confirm_finished(&self) {
        self.inner.exposure.store(FINISHED, Ordering::Release);
    }
}

impl Drop for StagingInner {
    fn drop(&mut self) {
        if self.exposure.load(Ordering::Acquire) != EXPOSED
            && let Some(storage) = self.storage.take()
        {
            self.user_io.spawn_cleanup(move || storage.cleanup());
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::*;
    #[derive(Debug)]
    pub(super) struct Storage;
    pub(super) fn create(_: PathBuf, _: String) -> Result<(Storage, File, PathBuf, PathBuf)> {
        anyhow::bail!("owned native drag staging is only supported on Windows")
    }
    impl Storage {
        pub(super) fn publish(&self) -> Result<()> {
            anyhow::bail!("owned native drag staging is only supported on Windows")
        }
        pub(super) fn cleanup(self) -> Result<()> {
            Ok(())
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use anyhow::{Context, bail};
    use std::{
        ffi::OsStr,
        fs::OpenOptions,
        mem,
        os::windows::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::{AsRawHandle, FromRawHandle},
        },
        path::{Component, Prefix},
        ptr,
        sync::Mutex,
    };
    use windows_sys::{
        Wdk::{
            Foundation::OBJECT_ATTRIBUTES,
            Storage::FileSystem::{
                FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
                FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
            },
        },
        Win32::{
            Foundation::{
                OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, RtlNtStatusToDosError, UNICODE_STRING,
            },
            Storage::FileSystem::{
                DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
                FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
                FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_READ,
                FILE_SHARE_WRITE, FILE_WRITE_DATA, FileDispositionInfo, FileIdInfo,
                GetFileInformationByHandleEx, SYNCHRONIZE, SetFileInformationByHandle,
            },
            System::IO::IO_STATUS_BLOCK,
        },
    };

    #[derive(Debug, PartialEq, Eq)]
    struct Identity {
        volume: u64,
        id: [u8; 16],
    }

    #[derive(Debug)]
    pub(super) struct Storage {
        // Retain each ancestor against rename while permitting unrelated sibling
        // writes. Resolve descendants by handle with OBJ_DONT_REPARSE, then
        // validate their directory metadata; sharing alone does not block changes
        // through WRITE_ATTRIBUTES. The UUID stage is created atomically.
        _parents: Vec<File>,
        directory: File,
        final_name: String,
        identity: Identity,
        published: Mutex<Option<File>>,
    }

    pub(super) fn create(
        root: PathBuf,
        file_name: String,
    ) -> Result<(Storage, File, PathBuf, PathBuf)> {
        validate_basename(&file_name)?;
        let parents = pin_root(&root)?;
        let stage_name = uuid::Uuid::new_v4().to_string();
        let directory = open_relative(
            parents.last().context("drag staging root is missing")?,
            &stage_name,
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ,
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
        )
        .context("create private drag directory")?;
        validate_directory(&directory)?;
        let result = (|| {
            let file = open_relative(
                &directory,
                &file_name,
                FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_CREATE,
                FILE_NON_DIRECTORY_FILE,
            )
            .context("create private owned drag file")?;
            let identity = file_identity(&file)?;
            let stage_path = root.join(stage_name);
            Ok((
                file,
                identity,
                stage_path.join(&file_name),
                stage_path.join(&file_name),
            ))
        })();
        match result {
            Ok((file, identity, temp_path, final_path)) => Ok((
                Storage {
                    _parents: parents,
                    directory,
                    final_name: file_name,
                    identity,
                    published: Mutex::new(None),
                },
                file,
                temp_path,
                final_path,
            )),
            Err(error) => {
                // An identity-query failure may leave a file we cannot prove we
                // own. Directory deletion succeeds only when already empty.
                let _ = delete_handle(&directory);
                Err(error)
            }
        }
    }

    fn validate_basename(name: &str) -> Result<()> {
        let mut components = Path::new(name).components();
        if !matches!(components.next(), Some(Component::Normal(_)))
            || components.next().is_some()
            || name.trim() != name
            || name.ends_with('.')
            || name
                .chars()
                .any(|c| c.is_control() || ":<>\"|?*\\/".contains(c))
        {
            bail!("drag staging needs an ordinary file basename");
        }
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$" | "CONIN$" | "CONOUT$"
        ) || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            bail!("drag staging cannot use a Windows device name");
        }
        Ok(())
    }

    fn pin_root(root: &Path) -> Result<Vec<File>> {
        let mut components = root.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            bail!("drag staging root must be an absolute local path");
        };
        if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            || components.next() != Some(Component::RootDir)
        {
            bail!("drag staging root must be an absolute local path");
        }
        let mut volume_root = PathBuf::from(prefix.as_os_str());
        volume_root.push(Path::new(r"\"));
        let mut guards = vec![pin_volume_root(&volume_root)?];
        for component in components {
            let Component::Normal(name) = component else {
                bail!("drag staging root cannot contain relative components");
            };
            let directory = open_relative(
                guards.last().expect("retained ancestor"),
                name.to_str()
                    .context("drag staging ancestry must be Unicode")?,
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_OPEN_IF,
                FILE_DIRECTORY_FILE,
            )
            .context("open drag staging ancestor relative to its parent")?;
            validate_directory(&directory)?;
            guards.push(directory);
        }
        Ok(guards)
    }

    fn pin_volume_root(path: &Path) -> Result<File> {
        let file = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .context("pin drag staging directory")?;
        validate_directory(&file)?;
        Ok(file)
    }

    fn validate_directory(file: &File) -> Result<()> {
        let metadata = file.metadata()?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("drag staging ancestry cannot contain reparse points");
        }
        Ok(())
    }

    fn open_relative(
        parent: &File,
        name: &str,
        access: u32,
        share: u32,
        disposition: u32,
        options: u32,
    ) -> Result<File> {
        let mut wide = OsStr::new(name).encode_wide().collect::<Vec<_>>();
        let length = u16::try_from(wide.len() * 2).context("drag filename exceeds native limit")?;
        let mut name = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: wide.as_mut_ptr(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.as_raw_handle(),
            ObjectName: &mut name,
            Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
            ..Default::default()
        };
        let mut handle = ptr::null_mut();
        let mut status = IO_STATUS_BLOCK::default();
        // SAFETY: parent and the single-component Unicode buffer remain live.
        // FILE_CREATE returns the newly created directory's handle atomically;
        // no path-based reopen can substitute a different ownership object.
        let result = unsafe {
            NtCreateFile(
                &mut handle,
                access,
                &attributes,
                &mut status,
                ptr::null(),
                FILE_ATTRIBUTE_NORMAL,
                share,
                disposition,
                options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
                ptr::null(),
                0,
            )
        };
        if result < 0 {
            return Err(std::io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(result) } as i32,
            )
            .into());
        }
        // SAFETY: successful NtCreateFile returned a uniquely owned file handle.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    fn file_identity(file: &File) -> Result<Identity> {
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("owned drag payload must be an ordinary file");
        }
        let mut info = FILE_ID_INFO::default();
        // SAFETY: info is the correctly sized writable output for FileIdInfo.
        if unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                mem::size_of::<FILE_ID_INFO>() as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error()).context("identify owned drag file");
        }
        Ok(Identity {
            volume: info.VolumeSerialNumber,
            id: info.FileId.Identifier,
        })
    }

    fn delete_handle(file: &File) -> Result<()> {
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the handle was granted DELETE under the captured user token.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&info as *const FILE_DISPOSITION_INFO).cast(),
                mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error())
                .context("delete owned drag object by handle");
        }
        Ok(())
    }

    impl Storage {
        pub(super) fn publish(&self) -> Result<()> {
            let mut published = self
                .published
                .lock()
                .map_err(|_| anyhow::anyhow!("drag publication lock poisoned"))?;
            if published.is_some() {
                return Ok(());
            }
            let source = open_relative(
                &self.directory,
                &self.final_name,
                FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ,
                FILE_OPEN,
                FILE_NON_DIRECTORY_FILE,
            )
            .context("open owned drag file for publication")?;
            if file_identity(&source)? != self.identity {
                bail!("owned drag file was replaced before publication");
            }
            // This read handle denies replacement/writes while the native
            // consumer owns a source path, without asking its readers to share
            // DELETE access. Cleanup closes the guard before opening for DELETE.
            *published = Some(source);
            Ok(())
        }

        pub(super) fn cleanup(mut self) -> Result<()> {
            drop(
                self.published
                    .get_mut()
                    .map_err(|_| anyhow::anyhow!("drag publication lock poisoned"))?
                    .take(),
            );
            match open_relative(
                &self.directory,
                &self.final_name,
                DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_OPEN,
                FILE_NON_DIRECTORY_FILE,
            ) {
                Ok(file) if file_identity(&file).is_ok_and(|id| id == self.identity) => {
                    delete_handle(&file)?;
                }
                Ok(_) => {} // A substituted file is never ours to delete.
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
                Err(error) => return Err(error).context("open owned drag file for cleanup"),
            }
            // Windows refuses directory disposition when unknown children remain.
            delete_handle(&self.directory)
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{
        fs,
        io::{Read, Write},
        os::windows::fs::OpenOptionsExt,
        time::Duration,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("boundless-drag-staging-{}", uuid::Uuid::new_v4()));
            fs::create_dir(&path).expect("fixture root");
            Self(path)
        }
        async fn create(&self, name: &str) -> (OwnedDragStaging, File) {
            OwnedDragStaging::create(
                UserIoLease::capture(None).await.expect("fixture user"),
                self.0.join("staging"),
                name.into(),
            )
            .await
            .expect("create fixture stage")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    async fn removed(path: &Path) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("owned cleanup completed");
    }

    #[tokio::test]
    async fn repeated_drag_names_stay_original_and_cleanup_waits_for_last_clone() {
        let fixture = Fixture::new();
        let (first, mut first_file) = fixture.create("report.txt").await;
        let (second, mut second_file) = fixture.create("report.txt").await;
        let first_dir = first.final_path().parent().unwrap().to_path_buf();
        let second_dir = second.final_path().parent().unwrap().to_path_buf();
        assert_ne!(first_dir, second_dir);
        assert_eq!(first.final_path().file_name().unwrap(), "report.txt");
        assert_eq!(second.final_path().file_name().unwrap(), "report.txt");
        assert_eq!(first.temp_path(), first.final_path());
        assert!(first.temp_path().exists());
        first_file.write_all(b"first payload").unwrap();
        second_file.write_all(b"second payload").unwrap();
        first_file.sync_all().unwrap();
        second_file.sync_all().unwrap();
        drop(first_file);
        drop(second_file);
        first.publish().await.unwrap();
        second.publish().await.unwrap();
        assert_eq!(fs::read(first.final_path()).unwrap(), b"first payload");
        assert_eq!(fs::read(second.final_path()).unwrap(), b"second payload");
        let retained = first.clone();
        drop(first);
        assert!(retained.final_path().exists());
        drop(retained);
        drop(second);
        removed(&first_dir).await;
        removed(&second_dir).await;
    }

    #[tokio::test]
    async fn exposed_drag_waits_for_native_confirmation_and_allows_read_only_sharing() {
        let fixture = Fixture::new();
        let (stage, mut file) = fixture.create("文.txt").await;
        file.write_all(b"native source").unwrap();
        drop(file);
        stage.publish().await.unwrap();
        let dir = stage.final_path().parent().unwrap().to_path_buf();
        stage.mark_exposed();
        let retained = stage.clone();
        drop(stage);
        let mut native_reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(retained.final_path())
            .expect("native readers need not share delete");
        let mut content = String::new();
        native_reader.read_to_string(&mut content).unwrap();
        assert_eq!(content, "native source");
        drop(native_reader);
        retained.confirm_finished();
        retained.mark_exposed(); // A delayed repeated prepare cannot undo completion.
        drop(retained);
        removed(&dir).await;
    }

    #[tokio::test]
    async fn unconfirmed_exposed_source_is_retained_after_lost_owner() {
        let fixture = Fixture::new();
        let (stage, mut file) = fixture.create("a").await;
        file.write_all(b"still readable").unwrap();
        drop(file);
        stage.publish().await.unwrap();
        let path = stage.final_path().to_path_buf();
        stage.mark_exposed();
        drop(stage);
        // Drop is synchronous for this state: no cleanup worker is dispatched.
        assert_eq!(fs::read(&path).unwrap(), b"still readable");
    }

    #[tokio::test]
    async fn unpublished_cancellation_removes_only_the_owned_private_payload() {
        let fixture = Fixture::new();
        let (stage, file) = fixture.create("report.txt").await;
        let dir = stage.final_path().parent().unwrap().to_path_buf();
        assert!(stage.temp_path().exists());
        drop(file);
        drop(stage);
        removed(&dir).await;
    }

    #[tokio::test]
    async fn cleanup_preserves_replaced_file_and_unknown_directory_contents() {
        let fixture = Fixture::new();
        let (stage, mut file) = fixture.create("report.txt").await;
        file.write_all(b"owned source").unwrap();
        drop(file);
        let path = stage.final_path().to_path_buf();
        let outside = fixture.0.join("moved-user-source.txt");
        fs::copy(&path, &outside).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement must survive").unwrap();
        let unknown = path.with_file_name("user-added.txt");
        fs::write(&unknown, b"unknown must survive").unwrap();
        // Run the same cleanup synchronously under user authority so this test
        // asserts preservation after the worker's completed attempt.
        let inner = Arc::try_unwrap(stage.inner).expect("single fixture owner");
        let mut inner = inner;
        let storage = inner.storage.take().unwrap();
        assert!(
            inner
                .user_io
                .run_sync(move || storage.cleanup())
                .await
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"replacement must survive");
        assert_eq!(fs::read(&unknown).unwrap(), b"unknown must survive");
        assert_eq!(fs::read(outside).unwrap(), b"owned source");
    }

    #[tokio::test]
    async fn publication_rejects_open_writer_and_substituted_private_payload() {
        let fixture = Fixture::new();
        let (stage, mut file) = fixture.create("report.txt").await;
        file.write_all(b"owned").unwrap();
        assert!(stage.publish().await.is_err());
        drop(file);
        let foreign = stage.final_path().to_path_buf();
        fs::remove_file(&foreign).unwrap();
        fs::write(&foreign, b"foreign").unwrap();
        assert!(stage.publish().await.is_err());
        assert_eq!(fs::read(&foreign).unwrap(), b"foreign");
        let mut inner = Arc::try_unwrap(stage.inner).expect("single fixture owner");
        let storage = inner.storage.take().unwrap();
        assert!(
            inner
                .user_io
                .run_sync(move || storage.cleanup())
                .await
                .is_err()
        );
        assert_eq!(fs::read(foreign).unwrap(), b"foreign");
    }

    #[tokio::test]
    async fn owned_stage_and_ancestors_cannot_be_renamed_while_exposed() {
        let fixture = Fixture::new();
        let (stage, file) = fixture.create("report.txt").await;
        drop(file);
        stage.publish().await.unwrap();
        stage.mark_exposed();
        let dir = stage.final_path().parent().unwrap().to_path_buf();
        assert!(fs::rename(&dir, fixture.0.join("moved-stage")).is_err());
        assert!(fs::rename(fixture.0.join("staging"), fixture.0.join("moved-root")).is_err());
        stage.confirm_finished();
        drop(stage);
        removed(&dir).await;
    }

    #[tokio::test]
    async fn live_drag_allows_sibling_atomic_saves_and_renames() {
        let fixture = Fixture::new();
        let (stage, file) = fixture.create("report.txt").await;
        drop(file);
        stage.publish().await.unwrap();
        stage.mark_exposed();
        let cache_root = fixture.0.join("staging");
        for parent in [&fixture.0, &cache_root] {
            let config = parent.join("config.json");
            let next = parent.join("config.tmp");
            fs::write(&config, b"old fixture configuration").unwrap();
            fs::write(&next, b"new fixture configuration").unwrap();
            fs::rename(&next, &config).expect("sibling atomic save while drag is live");
            assert_eq!(fs::read(&config).unwrap(), b"new fixture configuration");
            let source = parent.join("ordinary.tmp");
            let destination = parent.join("ordinary.txt");
            fs::write(&source, b"ordinary sibling").unwrap();
            fs::rename(&source, &destination).expect("sibling rename while drag is live");
            assert_eq!(fs::read(&destination).unwrap(), b"ordinary sibling");
        }
        let directory = stage.final_path().parent().unwrap().to_path_buf();
        stage.confirm_finished();
        drop(stage);
        removed(&directory).await;
    }

    #[test]
    fn cleanup_outside_tokio_keeps_captured_user_authority() {
        let fixture = Fixture::new();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (stage, file) = runtime.block_on(fixture.create("report.txt"));
        let dir = stage.final_path().parent().unwrap().to_path_buf();
        drop(file);
        drop(runtime);
        drop(stage);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while dir.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!dir.exists());
    }
}
