use rustix::{
    fs::inotify::{self, CreateFlags, ReadFlags, Reader, WatchFlags},
    io::Errno,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    sync::Mutex,
};

#[derive(Debug)]
pub(super) struct CoverageFault(pub String);

impl std::fmt::Display for CoverageFault {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for CoverageFault {}

pub(super) fn coverage<T>(result: io::Result<T>) -> scriptorium_core::Result<T> {
    result
        .map_err(|error| CoverageFault(format!("Filesystem watch coverage failed: {error}")).into())
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Observation {
    Change,
    CoverageLost(&'static str),
}

#[derive(Default)]
struct Interest {
    all_children: bool,
    children: BTreeSet<OsString>,
}

pub(super) struct Watch {
    fd: OwnedFd,
    interests: Mutex<BTreeMap<i32, Interest>>,
}

impl Watch {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            fd: inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?,
            interests: Mutex::new(BTreeMap::new()),
        })
    }

    /// Watch an inventoried directory, or one named entry under its parent.
    /// Distinct paths naming the same directory share the inotify watch.
    pub fn add(&self, directory: &Path, child: Option<&OsStr>) -> io::Result<()> {
        let mut interests = self.interests.lock().unwrap();
        let handle = super::files::open_root(directory)?;
        let pinned = format!("/proc/self/fd/{}", handle.as_raw_fd());
        let descriptor = inotify::add_watch(
            &self.fd,
            pinned,
            WatchFlags::ONLYDIR
                | WatchFlags::CREATE
                | WatchFlags::DELETE
                | WatchFlags::DELETE_SELF
                | WatchFlags::MOVE
                | WatchFlags::MOVE_SELF
                | WatchFlags::MODIFY
                | WatchFlags::ATTRIB,
        )?;
        let interest = interests.entry(descriptor).or_default();
        if let Some(child) = child {
            interest.children.insert(child.to_owned());
        } else {
            interest.all_children = true;
        }
        Ok(())
    }

    /// Return one observation for each relevant kernel batch. In particular,
    /// repeated batches are not collapsed by path or by content hash.
    pub fn drain(&self) -> io::Result<Vec<Observation>> {
        let mut buffer = [MaybeUninit::<u8>::uninit(); 32768];
        let mut reader = Reader::new(&self.fd, &mut buffer);
        let mut observations = Vec::new();
        loop {
            let mut observed = None;
            loop {
                match reader.next() {
                    Ok(event) => {
                        let outcome = self.classify(
                            event.wd(),
                            event.events(),
                            event
                                .file_name()
                                .map(|name| OsStr::from_bytes(name.to_bytes())),
                        );
                        if observed.is_none()
                            || matches!(outcome, Some(Observation::CoverageLost(_)))
                        {
                            observed = outcome;
                        }
                    }
                    Err(Errno::AGAIN) => return Ok(observations),
                    Err(error) => return Err(error.into()),
                }
                if reader.is_buffer_empty() {
                    break;
                }
            }
            observations.extend(observed);
        }
    }

    fn classify(
        &self,
        descriptor: i32,
        mask: ReadFlags,
        child: Option<&OsStr>,
    ) -> Option<Observation> {
        if mask.contains(ReadFlags::QUEUE_OVERFLOW) {
            return Some(Observation::CoverageLost(
                "filesystem watch queue overflowed",
            ));
        }
        let interests = self.interests.lock().unwrap();
        let Some(interest) = interests.get(&descriptor) else {
            return Some(Observation::CoverageLost(
                "filesystem watch lost its registration",
            ));
        };
        if mask.intersects(
            ReadFlags::IGNORED | ReadFlags::UNMOUNT | ReadFlags::MOVE_SELF | ReadFlags::DELETE_SELF,
        ) {
            return Some(Observation::CoverageLost(
                "watched directory was moved or removed",
            ));
        }
        let relevant = match child {
            Some(name) => interest.all_children || interest.children.contains(name),
            None => true,
        };
        relevant.then_some(Observation::Change)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_relevant_batched_changes_and_directory_removal_are_observed() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("input");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("source.md"), "first").unwrap();
        let watch = Watch::new().unwrap();
        watch
            .add(&directory, Some(OsStr::new("source.md")))
            .unwrap();
        fs::read(directory.join("source.md")).unwrap();
        fs::write(directory.join("unrelated.txt"), "").unwrap();
        assert_eq!(watch.drain().unwrap(), []);

        fs::write(directory.join("source.md"), "second").unwrap();
        fs::write(directory.join("source.md"), "third").unwrap();
        assert_eq!(watch.drain().unwrap(), [Observation::Change]);
        fs::write(directory.join("source.md"), "third").unwrap();
        assert_eq!(watch.drain().unwrap(), [Observation::Change]);

        fs::rename(&directory, temporary.path().join("removed")).unwrap();
        assert_eq!(
            watch.drain().unwrap(),
            [Observation::CoverageLost(
                "watched directory was moved or removed"
            )]
        );
    }

    #[test]
    fn overflow_and_unknown_registrations_fail_closed() {
        let watch = Watch::new().unwrap();
        assert_eq!(
            watch.classify(-1, ReadFlags::QUEUE_OVERFLOW, None),
            Some(Observation::CoverageLost(
                "filesystem watch queue overflowed"
            ))
        );
        assert_eq!(
            watch.classify(5, ReadFlags::MODIFY, None),
            Some(Observation::CoverageLost(
                "filesystem watch lost its registration"
            ))
        );
    }
}
