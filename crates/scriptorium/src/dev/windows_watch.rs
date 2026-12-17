use super::files::{file_identity, open_root, root_identity};
pub(super) use super::observation::*;
use std::{
    cell::UnsafeCell,
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::OpenOptions,
    io,
    os::windows::{
        ffi::OsStringExt,
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::mpsc::{self, Sender},
    thread::{self, JoinHandle},
};
use windows_sys::Win32::{
    Foundation::{ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_NOTIFY_ENUM_DIR},
    Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_OVERLAPPED,
        FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SECURITY,
        FILE_NOTIFY_CHANGE_SIZE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, ReadDirectoryChangesW,
    },
    System::{
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
        Threading::CreateEventW,
    },
};

const CAPACITY: usize = 32768;

struct Pending {
    buffer: UnsafeCell<[u32; CAPACITY / size_of::<u32>()]>,
    parameters: UnsafeCell<OVERLAPPED>,
}

struct Directory {
    identity: (u64, u128),
    all_children: bool,
    children: BTreeSet<OsString>,
    handle: OwnedHandle,
    _event: OwnedHandle,
    pending: Box<Pending>,
    armed: bool,
}

impl Directory {
    fn open(path: &Path) -> io::Result<Self> {
        let directory = open_root(path)?;
        let identity = file_identity(&directory)?;
        // Compare the opened watch handle itself with the verified directory.
        // Checking the path alone would miss replacement during this open.
        let handle = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED | FILE_FLAG_OPEN_REPARSE_POINT,
            )
            .open(path)?;
        if file_identity(&handle)? != identity {
            return Err(io::Error::other(
                "watched directory was replaced during open",
            ));
        }
        let mut watch = unsafe {
            let event = CreateEventW(null(), 1, 0, null());
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            Self {
                identity,
                all_children: false,
                children: BTreeSet::new(),
                handle: handle.into(),
                _event: OwnedHandle::from_raw_handle(event),
                pending: Box::new(Pending {
                    buffer: UnsafeCell::new([0; CAPACITY / size_of::<u32>()]),
                    parameters: UnsafeCell::new(OVERLAPPED {
                        hEvent: event,
                        ..Default::default()
                    }),
                }),
                armed: false,
            }
        };
        watch.arm()?;
        if root_identity(path)? != identity {
            return Err(io::Error::other(
                "watched directory was replaced during registration",
            ));
        }
        Ok(watch)
    }

    fn arm(&mut self) -> io::Result<()> {
        // The aligned buffer and OVERLAPPED remain live until completion.
        let result = unsafe {
            ReadDirectoryChangesW(
                self.handle.as_raw_handle(),
                self.pending.buffer.get().cast(),
                CAPACITY as u32,
                0,
                FILE_NOTIFY_CHANGE_ATTRIBUTES
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SECURITY
                    | FILE_NOTIFY_CHANGE_SIZE,
                null_mut(),
                self.pending.parameters.get(),
                None,
            )
        };
        if result == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
                return Err(error);
            }
        }
        self.armed = true;
        Ok(())
    }

    fn read(&mut self) -> io::Result<Option<Vec<OsString>>> {
        let mut size = 0;
        // A nonblocking status query establishes when the buffer can be read.
        let result = unsafe {
            GetOverlappedResult(
                self.handle.as_raw_handle(),
                self.pending.parameters.get(),
                &mut size,
                0,
            )
        };
        if result == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_IO_INCOMPLETE as i32) {
                return Ok(None);
            }
            self.armed = false;
            return Err(error);
        }
        self.armed = false;
        if size == 0 || size as usize > CAPACITY {
            return Err(io::Error::from_raw_os_error(ERROR_NOTIFY_ENUM_DIR as i32));
        }
        let buffer = unsafe {
            std::slice::from_raw_parts(self.pending.buffer.get().cast::<u8>(), size as usize)
        };
        let names = names(buffer)?;
        self.arm()?;
        Ok(Some(names))
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        if self.armed {
            // Cancellation is asynchronous. Wait for the operation to reach
            // a terminal state before dropping either buffer or event.
            unsafe {
                CancelIoEx(self.handle.as_raw_handle(), self.pending.parameters.get());
                let mut size = 0;
                GetOverlappedResult(
                    self.handle.as_raw_handle(),
                    self.pending.parameters.get(),
                    &mut size,
                    1,
                );
            }
        }
    }
}

fn names(mut batch: &[u8]) -> io::Result<Vec<OsString>> {
    let bad = || io::Error::other("invalid filesystem notification batch");
    let mut names = Vec::new();
    loop {
        let header = batch.get(..12).ok_or_else(bad)?;
        let next = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let size = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        let name = batch
            .get(12..)
            .and_then(|bytes| bytes.get(..size))
            .ok_or_else(bad)?;
        if size % 2 != 0 || (next != 0 && (next < 12 + size || next % 4 != 0)) {
            return Err(bad());
        }
        let wide: Vec<_> = name
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        names.push(OsString::from_wide(&wide));
        if next == 0 {
            return Ok(names);
        }
        batch = batch.get(next..).ok_or_else(bad)?;
    }
}

#[derive(Default)]
struct Registrations(BTreeMap<PathBuf, Directory>);

impl Registrations {
    fn add(&mut self, path: &Path, child: Option<&OsStr>) -> io::Result<()> {
        let directory = match self.0.entry(path.to_owned()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(Directory::open(path)?)
            }
        };
        if directory.identity != root_identity(path)? {
            return Err(io::Error::other("watched directory was replaced"));
        }
        if let Some(child) = child {
            directory.children.insert(child.to_owned());
        } else {
            directory.all_children = true;
        }
        Ok(())
    }

    fn drain(&mut self) -> io::Result<Vec<Observation>> {
        let mut observations = Vec::new();
        let mut affected = BTreeSet::new();
        for (path, directory) in &mut self.0 {
            while let Some(names) = directory.read()? {
                if directory.all_children
                    || names.iter().any(|name| {
                        directory
                            .children
                            .iter()
                            .any(|child| child.eq_ignore_ascii_case(name))
                    })
                {
                    observations.push(Observation::Change);
                    affected.extend(names.into_iter().map(|name| path.join(name)));
                }
            }
        }
        for (path, directory) in &self.0 {
            if affected.iter().any(|changed| path.starts_with(changed))
                && root_identity(path).ok() != Some(directory.identity)
            {
                return Ok(vec![Observation::CoverageLost(
                    "watched directory was moved or removed",
                )]);
            }
        }
        Ok(observations)
    }
}

enum Request {
    Add(PathBuf, Option<OsString>, Sender<io::Result<()>>),
    Drain(Sender<io::Result<Vec<Observation>>>),
    Shutdown,
}

pub(super) struct Watch {
    requests: Sender<Request>,
    worker: Option<JoinHandle<()>>,
}

impl Watch {
    pub fn new() -> io::Result<Self> {
        let (requests, inbox) = mpsc::channel();
        // Windows cancels overlapping requests when their issuing thread
        // exits. Discover dependencies from any thread, but open and rearm all
        // registrations on this one for the entire lifetime of the watcher.
        let worker = thread::Builder::new()
            .name("scriptorium filesystem watch".into())
            .spawn(move || {
                let mut registrations = Registrations::default();
                while let Ok(request) = inbox.recv() {
                    match request {
                        Request::Add(path, child, response) => {
                            let _ = response.send(registrations.add(&path, child.as_deref()));
                        }
                        Request::Drain(response) => {
                            let _ = response.send(registrations.drain());
                        }
                        Request::Shutdown => break,
                    }
                }
            })?;
        Ok(Self {
            requests,
            worker: Some(worker),
        })
    }

    pub fn add(&self, directory: &Path, child: Option<&OsStr>) -> io::Result<()> {
        self.request(|response| {
            Request::Add(directory.to_owned(), child.map(OsStr::to_owned), response)
        })
    }

    pub fn drain(&self) -> io::Result<Vec<Observation>> {
        self.request(Request::Drain)
    }

    fn request<T>(&self, request: impl FnOnce(Sender<io::Result<T>>) -> Request) -> io::Result<T> {
        let (response, receive) = mpsc::channel();
        self.requests
            .send(request(response))
            .map_err(|_| io::Error::other("filesystem watcher disconnected"))?;
        receive
            .recv()
            .map_err(|_| io::Error::other("filesystem watcher disconnected"))?
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
