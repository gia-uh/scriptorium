use std::{
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, IsTerminal, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub(super) fn install_interrupt() -> io::Result<()> {
    // The handler only writes a lock-free atomic and returns.
    let previous =
        unsafe { libc::signal(libc::SIGINT, interrupt as *const () as libc::sighandler_t) };
    if previous == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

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

fn uid() -> u32 {
    // This accessor does not use caller-provided memory.
    unsafe { libc::geteuid() }
}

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
        let metadata = fs::symlink_metadata(entry.path())?;
        if !metadata.is_dir() || metadata.uid() != uid() || metadata.mode() & 0o777 != 0o700 {
            continue;
        }
        let Ok(lock) = lock_file(&entry.path().join("session.lock"), false) else {
            continue;
        };
        match lock.try_lock() {
            Ok(()) => fs::remove_dir_all(entry.path())?,
            Err(TryLockError::WouldBlock) => {}
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
    Ok(())
}

pub(super) struct Launch {
    directory: tempfile::TempDir,
    _lock: File,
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
        let root = runtime.join(format!("scriptorium-dev-{}", uid()));
        private_dir(&root)?;
        let registry_lock = lock_file(&root.join("registry.lock"), true)?;
        registry_lock.lock()?;
        discard_stale(&root)?;

        let directory = tempfile::Builder::new()
            .prefix("session-")
            .rand_bytes(16)
            .tempdir_in(&root)?;
        let lock = lock_file(&directory.path().join("session.lock"), true)?;
        lock.lock()?;
        let mut random = [0; 32];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let capability: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let url = format!("http://{host}/#{capability}");
        let launch_file: PathBuf = directory.path().join("open.txt");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&launch_file)?;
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
