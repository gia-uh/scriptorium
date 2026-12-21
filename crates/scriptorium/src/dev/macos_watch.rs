use super::files::root_identity;
pub(super) use super::observation::*;
use fsevent_sys::{
    core_foundation::{
        CFArrayAppendValue, CFArrayCreateMutable, CFRelease, CFStringCreateWithCString,
        kCFStringEncodingUTF8, kCFTypeArrayCallBacks,
    },
    *,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, OsStr, OsString, c_char, c_void},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::Mutex,
};

unsafe extern "C" {
    fn dispatch_queue_create(label: *const c_char, attributes: *mut c_void) -> *mut c_void;
    fn dispatch_release(queue: *mut c_void);
    fn dispatch_sync_f(queue: *mut c_void, context: *mut c_void, work: extern "C" fn(*mut c_void));
    fn FSEventStreamSetDispatchQueue(stream: FSEventStreamRef, queue: *mut c_void);
}

struct Interest {
    identity: (u64, u128),
    permissions: (u32, u32, u32),
    after: FSEventStreamEventId,
    all_children: bool,
    children: BTreeSet<OsString>,
}

#[derive(Default)]
struct State {
    interests: BTreeMap<PathBuf, Interest>,
    observations: Vec<Observation>,
    fault: Option<&'static str>,
}

struct Stream {
    stream: FSEventStreamRef,
    queue: *mut c_void,
    state: Box<Mutex<State>>,
}

// The stream is driven by its serial dispatch queue. The state behind the
// callback pointer is pinned by its Box until the queue has drained.
unsafe impl Send for Stream {}
unsafe impl Sync for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        extern "C" fn barrier(_: *mut c_void) {}
        unsafe {
            FSEventStreamStop(self.stream);
            FSEventStreamInvalidate(self.stream);
            dispatch_sync_f(self.queue, null_mut(), barrier);
            FSEventStreamRelease(self.stream);
            dispatch_release(self.queue);
        }
    }
}

pub(super) struct Watch(Stream);

impl Watch {
    pub fn new() -> io::Result<Self> {
        let state = Box::new(Mutex::new(State::default()));
        // Use a continuous host stream. Registering a newly discovered file
        // changes the filter only and cannot interrupt established watches.
        unsafe {
            let paths = CFArrayCreateMutable(null_mut(), 1, &kCFTypeArrayCallBacks);
            if paths.is_null() {
                return Err(io::Error::other("could not create filesystem watch paths"));
            }
            let root = CFStringCreateWithCString(null_mut(), c"/".as_ptr(), kCFStringEncodingUTF8);
            if root.is_null() {
                CFRelease(paths);
                return Err(io::Error::other("could not create filesystem watch root"));
            }
            CFArrayAppendValue(paths, root);
            CFRelease(root);
            let context = FSEventStreamContext {
                version: 0,
                info: (&*state as *const Mutex<State>).cast_mut().cast(),
                retain: None,
                release: None,
                copy_description: None,
            };
            let stream = FSEventStreamCreate(
                null_mut(),
                events,
                &context,
                paths,
                kFSEventStreamEventIdSinceNow,
                0.05,
                kFSEventStreamCreateFlagFileEvents
                    | kFSEventStreamCreateFlagWatchRoot
                    | kFSEventStreamCreateFlagNoDefer,
            );
            CFRelease(paths);
            if stream.is_null() {
                return Err(io::Error::other("could not create filesystem event stream"));
            }
            let queue = dispatch_queue_create(c"scriptorium.dev.watch".as_ptr(), null_mut());
            if queue.is_null() {
                FSEventStreamRelease(stream);
                return Err(io::Error::other("could not create filesystem event queue"));
            }
            FSEventStreamSetDispatchQueue(stream, queue);
            let stream = Stream {
                stream,
                queue,
                state,
            };
            if FSEventStreamStart(stream.stream) == 0 {
                return Err(io::Error::other("could not start filesystem event stream"));
            }
            // Drain the stream's initial backlog before any project path is
            // registered. Events arriving during capture still invalidate it.
            FSEventStreamFlushSync(stream.stream);
            Ok(Self(stream))
        }
    }

    pub fn add(&self, directory: &Path, child: Option<&OsStr>) -> io::Result<()> {
        let after = unsafe { FSEventsGetCurrentEventId() };
        let identity = root_identity(directory)?;
        let permissions = permissions(directory)?;
        let mut state = self.0.state.lock().unwrap();
        let interest = state
            .interests
            .entry(directory.to_owned())
            .or_insert_with(|| Interest {
                identity,
                permissions,
                after,
                all_children: false,
                children: BTreeSet::new(),
            });
        if interest.identity != identity {
            return Err(io::Error::other("watched directory was replaced"));
        }
        if let Some(child) = child {
            interest.children.insert(child.to_owned());
        } else {
            interest.all_children = true;
        }
        Ok(())
    }

    pub fn drain(&self) -> io::Result<Vec<Observation>> {
        let mut state = self.0.state.lock().unwrap();
        if let Some(reason) = state.fault.take() {
            Ok(vec![Observation::CoverageLost(reason)])
        } else {
            Ok(std::mem::take(&mut state.observations))
        }
    }
}

extern "C" fn events(
    _: FSEventStreamRef,
    context: *mut c_void,
    count: usize,
    paths: *mut c_void,
    flags: *const FSEventStreamEventFlags,
    ids: *const FSEventStreamEventId,
) {
    if count == 0 {
        return;
    }
    // With FileEvents and no UseCFTypes, eventPaths is an array of C strings.
    // The stream's queue keeps all of these pointers valid for this callback.
    let flags = unsafe { std::slice::from_raw_parts(flags, count) };
    let paths = unsafe { std::slice::from_raw_parts(paths.cast::<*const c_char>(), count) };
    let ids = unsafe { std::slice::from_raw_parts(ids, count) };
    let state = unsafe { &*context.cast::<Mutex<State>>() };
    let Ok(mut state) = state.lock() else { return };
    let mut changed = false;
    for ((&flag, &raw_path), &id) in flags.iter().zip(paths).zip(ids) {
        let path = Path::new(OsStr::from_bytes(
            unsafe { CStr::from_ptr(raw_path) }.to_bytes(),
        ));
        let path = path.strip_prefix("/System/Volumes/Data").map_or_else(
            |_| path.to_owned(),
            |relative| Path::new("/").join(relative),
        );
        let lost = kFSEventStreamEventFlagMustScanSubDirs
            | kFSEventStreamEventFlagUserDropped
            | kFSEventStreamEventFlagKernelDropped
            | kFSEventStreamEventFlagEventIdsWrapped;
        if flag & lost != 0 {
            state.fault = Some("filesystem event stream reported lost events");
            break;
        }
        let replaced = kFSEventStreamEventFlagRootChanged
            | kFSEventStreamEventFlagItemRemoved
            | kFSEventStreamEventFlagItemRenamed
            | kFSEventStreamEventFlagUnmount;
        if flag & replaced != 0
            && state.interests.iter().any(|(directory, interest)| {
                directory.starts_with(&path)
                    && root_identity(directory).ok() != Some(interest.identity)
            })
        {
            state.fault = Some("watched directory was moved or removed");
            break;
        }
        let writes = kFSEventStreamEventFlagItemCreated
            | kFSEventStreamEventFlagItemRemoved
            | kFSEventStreamEventFlagItemInodeMetaMod
            | kFSEventStreamEventFlagItemRenamed
            | kFSEventStreamEventFlagItemModified
            | kFSEventStreamEventFlagItemChangeOwner
            | kFSEventStreamEventFlagItemXattrMod;
        if flag & writes == 0 {
            continue;
        }
        if let Some(interest) = state.interests.get_mut(&path) {
            if id > interest.after
                && (flag & replaced != 0
                    || permissions(&path).is_ok_and(|new| {
                        if new == interest.permissions {
                            return false;
                        }
                        interest.permissions = new;
                        true
                    }))
            {
                changed = true;
            }
        } else if path
            .parent()
            .and_then(|parent| state.interests.get(parent))
            .is_some_and(|interest| {
                id > interest.after
                    && (interest.all_children
                        || path
                            .file_name()
                            .is_some_and(|name| interest.children.contains(name)))
            })
        {
            changed = true;
        }
    }
    if changed {
        if state.observations.len() >= 4096 {
            state.fault = Some("filesystem event queue overflowed");
        } else {
            state.observations.push(Observation::Change);
        }
    }
}

fn permissions(path: &Path) -> io::Result<(u32, u32, u32)> {
    let metadata = super::files::open_root(path)?.metadata()?;
    Ok((metadata.mode(), metadata.uid(), metadata.gid()))
}
