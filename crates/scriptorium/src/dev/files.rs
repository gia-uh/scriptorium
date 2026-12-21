use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags, open, openat2, readlinkat, statat,
};
use rustix::io::Errno;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::{OsStr, OsString},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, PermissionsExt, symlink},
        },
    },
    path::{Path, PathBuf},
};

/// Access derived from a trusted source, before exposing any asset ID.
pub(super) enum Grant<'a> {
    /// Resolve within this root, including relative symlinks which stay inside.
    Root { root: &'a Path, relative: &'a Path },
    /// A single trusted direct reference. No symlink component is accepted.
    Exact(&'a Path),
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Observation {
    identity: Identity,
    digest: [u8; 32],
    links: Vec<LinkStamp>,
}

impl Observation {
    pub fn same_bytes(&self, other: &Self) -> bool {
        self.digest == other.digest
    }
}

#[derive(Debug, Eq, PartialEq)]
struct LinkStamp {
    path: PathBuf,
    target: PathBuf,
    device: u64,
    inode: u64,
}

fn components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .map(|component| component.as_os_str().to_owned())
        .collect()
}

fn open_inside(
    scope: &OwnedFd,
    root: &Path,
    relative: &Path,
) -> io::Result<(OwnedFd, Vec<LinkStamp>)> {
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    let direct = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS;
    match openat2(scope, relative, flags, Mode::empty(), direct) {
        Ok(file) => return Ok((file, Vec::new())),
        Err(Errno::LOOP) => {}
        Err(error) => return Err(error.into()),
    }

    let mut pending = components(relative);
    let mut current = PathBuf::new();
    let mut links = Vec::new();
    while let Some(step) = pending.pop_front() {
        if step == "." {
            continue;
        }
        if step == ".." {
            if !current.pop() {
                return Err(Errno::XDEV.into());
            }
            continue;
        }
        let parent = if current.as_os_str().is_empty() {
            scope.try_clone()?
        } else {
            openat2(
                scope,
                &current,
                flags | OFlags::DIRECTORY,
                Mode::empty(),
                direct,
            )?
        };
        let stat = statat(&parent, &step, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Symlink {
            current.push(step);
            continue;
        }
        if links.len() == 40 {
            return Err(Errno::LOOP.into());
        }
        let raw = readlinkat(&parent, &step, Vec::new())?;
        let target = PathBuf::from(OsStr::from_bytes(raw.to_bytes()));
        links.push(LinkStamp {
            path: current.join(step),
            target: target.clone(),
            device: stat.st_dev,
            inode: stat.st_ino,
        });
        let mut next = if target.is_absolute() {
            current.clear();
            components(target.strip_prefix(root).map_err(|_| Errno::XDEV)?)
        } else {
            components(&target)
        };
        next.append(&mut pending);
        pending = next;
    }
    let final_path = if current.as_os_str().is_empty() {
        Path::new(".")
    } else {
        &current
    };
    Ok((
        openat2(scope, final_path, flags, Mode::empty(), direct)?,
        links,
    ))
}

/// File metadata that should be stable across a successful read.
#[derive(Debug, Eq, PartialEq)]
struct Identity {
    device: u64,
    inode: u64,
    mode: u32,
    owner: u32,
    group: u32,
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<Metadata> for Identity {
    fn from(meta: Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            mode: meta.mode(),
            owner: meta.uid(),
            group: meta.gid(),
            length: meta.size(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        }
    }
}

impl Grant<'_> {
    fn open(&self) -> io::Result<(File, Vec<LinkStamp>)> {
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let direct = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS;
        let (file, links) = match *self {
            Self::Root { root, relative } => open_inside(&open_root(root)?, root, relative)?,
            Self::Exact(path) => {
                let volume = open_root(Path::new("/"))?;
                let relative = path.strip_prefix("/").map_err(io::Error::other)?;
                (
                    openat2(&volume, relative, flags, Mode::empty(), direct)?,
                    Vec::new(),
                )
            }
        };

        // Pin the checked object before opening it for reading. Opening a
        // device or a FIFO for reading even once could have side effects.
        let file = File::from(file);
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        let proc_path = format!("/proc/self/fd/{}", file.as_raw_fd());
        Ok((File::open(proc_path)?, links))
    }

    pub fn bytes(&self) -> io::Result<Vec<u8>> {
        let (mut file, _) = self.open()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    /// Check the full digest, optionally copying the same bytes to a new
    /// private destination. The caller discards the attempt on any error.
    pub fn read(&self, destination: Option<&Path>) -> io::Result<Observation> {
        let (mut file, links) = self.open()?;
        let before = Identity::from(file.metadata()?);
        let mut out = destination
            .map(|path| OpenOptions::new().write(true).create_new(true).open(path))
            .transpose()?;
        let mut hash = Sha256::new();
        let mut buffer = [0; 65536];
        let mut length = 0;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            length += count as u64;
            let bytes = &buffer[..count];
            hash.update(bytes);
            if let Some(output) = &mut out {
                output.write_all(bytes)?;
            }
        }
        let (current, current_links) = self.open()?;
        if length != before.length
            || Identity::from(file.metadata()?) != before
            || Identity::from(current.metadata()?) != before
            || links != current_links
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "file changed while reading",
            ));
        }
        Ok(Observation {
            identity: before,
            digest: hash.finalize().into(),
            links,
        })
    }
}

pub(super) fn open_root(root: &Path) -> io::Result<OwnedFd> {
    let relative = root.strip_prefix("/").map_err(io::Error::other)?;
    let flags = OFlags::PATH | OFlags::CLOEXEC | OFlags::DIRECTORY;
    let volume = open("/", flags, Mode::empty())?;
    if relative.as_os_str().is_empty() {
        return Ok(volume);
    }
    Ok(openat2(
        &volume,
        relative,
        flags,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
    )?)
}

#[derive(Debug, Eq, PartialEq)]
enum Entry {
    File(Observation),
    Directory(Identity),
    Link {
        device: u64,
        inode: u64,
        target: PathBuf,
        internal: bool,
    },
    Special {
        device: u64,
        inode: u64,
        mode: u32,
    },
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Inventory {
    entries: BTreeMap<PathBuf, Entry>,
}

impl Inventory {
    /// Capture one live input root. The optional destination must be a
    /// private nonexistent directory outside the captured trees.
    pub fn read(root: &Path, destination: Option<&Path>) -> io::Result<Self> {
        let handle = open_root(root)?;
        let mut inventory = Self {
            entries: BTreeMap::new(),
        };
        inventory.walk(root, &handle, Path::new(""), destination)?;
        Ok(inventory)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn directories(&self) -> impl Iterator<Item = &Path> {
        self.entries.iter().filter_map(|(path, entry)| {
            matches!(entry, Entry::Directory(_)).then_some(path.as_path())
        })
    }

    pub fn omitted(&self) -> impl Iterator<Item = &Path> {
        self.entries.iter().filter_map(|(path, entry)| {
            matches!(
                entry,
                Entry::Special { .. }
                    | Entry::Link {
                        internal: false,
                        ..
                    }
            )
            .then_some(path.as_path())
        })
    }

    fn walk(
        &mut self,
        root: &Path,
        handle: &OwnedFd,
        relative: &Path,
        destination: Option<&Path>,
    ) -> io::Result<()> {
        let lookup = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        let directory = openat2(
            handle,
            lookup,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::DIRECTORY,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
        )?;
        let dir_identity = Identity::from(File::from(directory.try_clone()?).metadata()?);
        self.entries
            .insert(relative.to_owned(), Entry::Directory(dir_identity));
        if let Some(base) = destination {
            fs::create_dir(base.join(relative))?;
        }

        let mut children = Dir::read_from(&directory)?;
        while let Some(child) = children.read() {
            let child = child?;
            let name = child.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let path = relative.join(std::ffi::OsStr::from_bytes(name.to_bytes()));
            let output = destination.map(|base| base.join(&path));
            let stat = statat(&directory, name, AtFlags::SYMLINK_NOFOLLOW)?;
            let child_entry = match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => {
                    self.walk(root, handle, &path, destination)?;
                    continue;
                }
                FileType::RegularFile => {
                    let file = Grant::Root {
                        root,
                        relative: &path,
                    }
                    .read(output.as_deref())?;
                    if file.identity.device != stat.st_dev || file.identity.inode != stat.st_ino {
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "directory entry replaced while reading",
                        ));
                    }
                    if let Some(output) = output {
                        fs::set_permissions(
                            output,
                            fs::Permissions::from_mode(file.identity.mode & 0o777),
                        )?;
                    }
                    Entry::File(file)
                }
                FileType::Symlink => {
                    let raw = readlinkat(&directory, name, Vec::new())?;
                    let target = PathBuf::from(std::ffi::OsStr::from_bytes(raw.to_bytes()));
                    let internal = open_inside(handle, root, &path).is_ok_and(|(fd, _)| {
                        File::from(fd)
                            .metadata()
                            .is_ok_and(|meta| meta.is_file() || meta.is_dir())
                    });
                    if internal && let Some(output) = output {
                        let staged_target = if target.is_absolute() {
                            let mut relative = PathBuf::new();
                            for _ in path.parent().unwrap().components() {
                                relative.push("..");
                            }
                            relative.join(target.strip_prefix(root).map_err(io::Error::other)?)
                        } else {
                            target.clone()
                        };
                        let staged_target = if staged_target.as_os_str().is_empty() {
                            PathBuf::from(".")
                        } else {
                            staged_target
                        };
                        symlink(staged_target, output)?;
                    }
                    Entry::Link {
                        device: stat.st_dev,
                        inode: stat.st_ino,
                        target,
                        internal,
                    }
                }
                _ => Entry::Special {
                    device: stat.st_dev,
                    inode: stat.st_ino,
                    mode: stat.st_mode,
                },
            };
            self.entries.insert(path, child_entry);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn exact_external_grant_does_not_authorize_an_escape_through_a_link() {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().join("project");
        fs::create_dir(&project).unwrap();
        let external = temporary.path().join("selected.txt");
        fs::write(&external, "external").unwrap();
        fs::write(project.join("chapter.txt"), "internal").unwrap();
        symlink("chapter.txt", project.join("internal.txt")).unwrap();
        symlink(
            project.join("chapter.txt"),
            project.join("absolute-internal.txt"),
        )
        .unwrap();
        symlink("../selected.txt", project.join("escape.txt")).unwrap();
        symlink(&project, temporary.path().join("linked-project")).unwrap();
        symlink(&external, temporary.path().join("linked-file")).unwrap();

        let local = |relative: &str| {
            Grant::Root {
                root: &project,
                relative: Path::new(relative),
            }
            .read(None)
        };
        let direct = project.join("../selected.txt");
        assert_eq!(
            Grant::Exact(&direct).read(None).unwrap(),
            Grant::Exact(&external).read(None).unwrap()
        );
        let chapter = local("chapter.txt").unwrap();
        let link = local("internal.txt").unwrap();
        assert!(chapter.same_bytes(&link));
        assert_ne!(chapter, link);
        assert!(local("absolute-internal.txt").is_ok());
        assert!(local("escape.txt").is_err());
        assert!(local("../selected.txt").is_err());
        assert!(
            Grant::Exact(&temporary.path().join("linked-file"))
                .read(None)
                .is_err()
        );
        assert!(
            Grant::Exact(&temporary.path().join("linked-project/chapter.txt"))
                .read(None)
                .is_err()
        );
        assert!(
            Grant::Exact(&temporary.path().join("linked-project/../selected.txt"))
                .read(None)
                .is_err()
        );

        fs::remove_file(project.join("internal.txt")).unwrap();
        symlink("../selected.txt", project.join("internal.txt")).unwrap();
        assert!(local("internal.txt").is_err());
    }

    #[test]
    fn reading_after_an_equal_length_edit_with_restored_mtime_detects_change() {
        let temporary = tempfile::tempdir().unwrap();
        let source = temporary.path().join("input.txt");
        let copy = temporary.path().join("copy.txt");
        fs::write(&source, "aaaa").unwrap();
        let file = OpenOptions::new().write(true).open(&source).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        let grant = Grant::Exact(&source);
        let before = grant.read(Some(&copy)).unwrap();
        assert_eq!(before, grant.read(None).unwrap());
        fs::write(&source, "bbbb").unwrap();
        file.set_modified(modified).unwrap();
        let after = grant.read(None).unwrap();
        assert_ne!(before.digest, after.digest);
        assert_eq!(fs::read_to_string(copy).unwrap(), "aaaa");
        assert!(Grant::Exact(temporary.path()).read(None).is_err());
    }

    #[test]
    fn captures_hidden_files_membership_and_internal_links() {
        let original = tempfile::tempdir().unwrap();
        let private = tempfile::tempdir().unwrap();
        let root = original.path();
        let copy = private.path().join("sealed");
        fs::create_dir(root.join("data")).unwrap();
        fs::write(root.join("data/.helper-input"), "red").unwrap();
        symlink("data/.helper-input", root.join("input")).unwrap();
        let outside = private.path().join("external.txt");
        fs::write(&outside, "external").unwrap();
        symlink(&outside, root.join("escape")).unwrap();
        let first = Inventory::read(root, Some(&copy)).unwrap();
        assert_eq!(first, Inventory::read(root, None).unwrap());
        assert_eq!(fs::read_to_string(copy.join("input")).unwrap(), "red");
        assert!(!copy.join("escape").exists());
        assert_eq!(first.omitted().collect::<Vec<_>>(), [Path::new("escape")]);
        assert_eq!(
            first.directories().collect::<Vec<_>>(),
            [Path::new(""), Path::new("data")]
        );
        fs::write(root.join("data/.helper-input"), "blu").unwrap();
        assert_ne!(first, Inventory::read(root, None).unwrap());
        fs::write(root.join(".new"), "").unwrap();
        assert_ne!(first, Inventory::read(root, None).unwrap());
        assert_eq!(fs::read_to_string(copy.join("input")).unwrap(), "red");
    }
}
