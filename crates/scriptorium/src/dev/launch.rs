use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(unix)]
use std::{
    fs::DirBuilder,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
};
#[cfg(windows)]
#[path = "windows_runtime.rs"]
mod windows;
#[cfg(unix)]
use self as platform;
#[cfg(windows)]
use windows as platform;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

#[cfg(unix)]
pub(super) fn install_interrupt() -> io::Result<()> {
    // The handler only writes a lock-free atomic and returns.
    let previous =
        unsafe { libc::signal(libc::SIGINT, interrupt as *const () as libc::sighandler_t) };
    if previous == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
pub(super) use windows::install_interrupt;

pub(super) fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

#[cfg(unix)]
fn private_dir(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.uid() != uid() || metadata.mode() & 0o777 != 0o700 {
        return Err(io::Error::other("runtime directory is not owner-only"));
    }
    Ok(())
}

#[cfg(unix)]
fn uid() -> u32 {
    // This accessor does not use caller-provided memory.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
fn lock_file(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != uid()
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(io::Error::other("runtime lock is not owner-only"));
    }
    Ok(file)
}

#[cfg(unix)]
fn private_session(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| {
        metadata.is_dir() && metadata.uid() == uid() && metadata.mode() & 0o777 == 0o700
    })
}

#[cfg(unix)]
fn runtime_name() -> io::Result<String> {
    Ok(format!("scriptorium-dev-{}", uid()))
}

#[cfg(unix)]
fn private_launch(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn discard_stale(parent: &Path) -> io::Result<()> {
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix("session-")) else {
            continue;
        };
        if suffix.len() != 16 || !suffix.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            continue;
        }
        if !platform::private_session(&entry.path()) {
            continue;
        }
        let Ok(lock) = platform::lock_file(&entry.path().join("session.lock"), false) else {
            continue;
        };
        match lock.try_lock() {
            Ok(()) => {
                drop(lock);
                fs::remove_dir_all(entry.path())?;
            }
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(())
}

pub(super) struct Launch {
    _lock: File,
    directory: tempfile::TempDir,
    capability: String,
}

impl Launch {
    pub fn new(project: &Path, host: &str) -> io::Result<Self> {
        let runtime = std::env::temp_dir().canonicalize()?;
        if runtime.starts_with(project) {
            return Err(io::Error::other(
                "temporary directory must be outside the project",
            ));
        }
        let root = runtime.join(platform::runtime_name()?);
        platform::private_dir(&root)?;
        let registry_lock = platform::lock_file(&root.join("registry.lock"), true)?;
        registry_lock.lock()?;
        discard_stale(&root)?;

        let mut builder = tempfile::Builder::new();
        builder.prefix("session-").rand_bytes(16);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(&root)?;
        #[cfg(windows)]
        platform::set_session_owner(directory.path())?;
        let lock = platform::lock_file(&directory.path().join("session.lock"), true)?;
        lock.lock()?;
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let capability: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let url = format!("http://{host}/#{capability}");
        let launch_file: PathBuf = directory.path().join("open.txt");
        let mut file = platform::private_launch(&launch_file)?;
        file.write_all(url.as_bytes())?;
        println!("{}", launch_file.display());
        if io::stdout().is_terminal() && io::stderr().is_terminal() {
            eprintln!("{url}");
        }
        Ok(Self {
            directory,
            _lock: lock,
            capability,
        })
    }

    pub fn capability(&self) -> &[u8] {
        self.capability.as_bytes()
    }

    pub fn directory(&self) -> &Path {
        self.directory.path()
    }
}
