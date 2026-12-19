use cap_primitives::fs::{
    FollowSymlinks, OpenOptions as RelativeOptions, open, open_ambient_dir, open_dir_nofollow,
    read_base_dir, read_link_contents, stat,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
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
    identity: Identity,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Identity {
    object: (u64, u128),
    modified: i128,
    changed: i128,
    mode: u32,
    length: u64,
}

impl Identity {
    #[cfg(unix)]
    fn read(file: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        Ok(Self {
            object: (meta.dev(), meta.ino().into()),
            modified: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
            changed: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
            mode: meta.mode(),
            length: meta.len(),
        })
    }

    #[cfg(windows)]
    fn read(file: &File) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_BASIC_INFO, FILE_ID_INFO, FileBasicInfo, FileIdInfo, GetFileInformationByHandleEx,
        };
        let mut basic = FILE_BASIC_INFO::default();
        let mut id = FILE_ID_INFO::default();
        // Both buffers have the type and size required by their information class.
        unsafe {
            if GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileBasicInfo,
                (&mut basic as *mut FILE_BASIC_INFO).cast(),
                size_of::<FILE_BASIC_INFO>() as u32,
            ) == 0
                || GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileIdInfo,
                    (&mut id as *mut FILE_ID_INFO).cast(),
                    size_of::<FILE_ID_INFO>() as u32,
                ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(Self {
            object: (
                id.VolumeSerialNumber,
                u128::from_le_bytes(id.FileId.Identifier),
            ),
            modified: basic.LastWriteTime.into(),
            changed: basic.ChangeTime.into(),
            mode: basic.FileAttributes,
            length: file.metadata()?.len(),
        })
    }
}

/// Split the volume from the unnormalized path. Parent components must still
/// be walked: removing them could hide an intermediate link.
fn volume_and_relative(path: &Path) -> io::Result<(PathBuf, &Path)> {
    let mut parts = path.components();
    let mut volume = PathBuf::new();
    if let Some(Component::Prefix(prefix)) = parts.clone().next() {
        volume.push(prefix.as_os_str());
        parts.next();
    }
    let Some(Component::RootDir) = parts.next() else {
        return Err(io::Error::other("expected an absolute filesystem path"));
    };
    volume.push(std::path::MAIN_SEPARATOR_STR);
    Ok((volume, parts.as_path()))
}

fn no_follow_options() -> RelativeOptions {
    let mut options = RelativeOptions::new();
    options.read(true)._cap_fs_ext_follow(FollowSymlinks::No);
    #[cfg(unix)]
    options._cap_fs_ext_nonblock(true);
    options
}

#[cfg(windows)]
fn is_reparse(meta: &cap_primitives::fs::Metadata) -> bool {
    use cap_primitives::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(unix)]
fn is_reparse(meta: &cap_primitives::fs::Metadata) -> bool {
    meta.is_symlink()
}

#[cfg(windows)]
fn validate_component(name: &std::ffi::OsStr) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    if name.encode_wide().any(|code| code == u16::from(b':')) {
        return Err(io::Error::other(
            "alternate streams are outside the file grant",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn validate_component(_: &std::ffi::OsStr) -> io::Result<()> {
    Ok(())
}

fn directory(parent: &File, name: &Path) -> io::Result<File> {
    let metadata = stat(parent, name, FollowSymlinks::No)?;
    if !metadata.is_dir() || is_reparse(&metadata) {
        return Err(io::Error::other("expected a direct directory"));
    }
    let directory = open_dir_nofollow(parent, name)?;
    #[cfg(windows)]
    if Identity::read(&directory)?.mode
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0
    {
        return Err(io::Error::other("directory is a reparse point"));
    }
    Ok(directory)
}

pub(super) fn open_root(path: &Path) -> io::Result<File> {
    let (volume, relative) = volume_and_relative(path)?;
    let mut current = open_ambient_dir(&volume, cap_primitives::ambient_authority())?;
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(io::Error::other("expected a normalized directory"));
        };
        validate_component(name)?;
        current = directory(&current, Path::new(name))?;
    }
    Ok(current)
}

pub(super) fn root_identity(path: &Path) -> io::Result<(u64, u128)> {
    file_identity(&open_root(path)?)
}

pub(super) fn file_identity(file: &File) -> io::Result<(u64, u128)> {
    Ok(Identity::read(file)?.object)
}

enum Resolved {
    File(File),
    Directory,
}

fn components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .map(|step| step.as_os_str().to_owned())
        .collect()
}

fn resolve(
    root: &Path,
    relative: &Path,
    allow_links: bool,
) -> io::Result<(Resolved, Vec<LinkStamp>)> {
    if relative.has_root() || matches!(relative.components().next(), Some(Component::Prefix(_))) {
        return Err(io::Error::other("expected a relative filesystem path"));
    }
    let mut directories = vec![open_root(root)?];
    let mut current = PathBuf::new();
    let mut pending = components(relative);
    let mut links = Vec::new();
    while let Some(step) = pending.pop_front() {
        if step == "." {
            continue;
        }
        if step == ".." {
            if !current.pop() {
                return Err(io::Error::other("path escaped its root"));
            }
            directories.pop();
            continue;
        }
        validate_component(&step)?;
        let parent = directories.last().unwrap();
        let name = Path::new(&step);
        let meta = stat(parent, name, FollowSymlinks::No)?;
        if is_reparse(&meta) {
            if !allow_links || !meta.is_symlink() || links.len() == 40 {
                return Err(io::Error::other("link is outside the grant or unsupported"));
            }
            let identity = link_identity(parent, name)?;
            let target = read_link_contents(parent, name)?;
            // Read the same link again after collecting its target. The resolver
            // never asks the OS to follow it.
            if link_identity(parent, name)? != identity
                || read_link_contents(parent, name)? != target
            {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let mut next = if target.is_absolute() {
                let absolute = super::snapshot::original_join(root, &target);
                let inside = absolute.strip_prefix(root).map_err(io::Error::other)?;
                current.clear();
                directories.truncate(1);
                components(inside)
            } else if target.has_root()
                || matches!(target.components().next(), Some(Component::Prefix(_)))
            {
                return Err(io::Error::other("link escaped its root"));
            } else {
                components(&target)
            };
            links.push(LinkStamp {
                path: current.join(step),
                target,
                identity,
            });
            next.append(&mut pending);
            pending = next;
            continue;
        }
        if meta.is_dir() {
            directories.push(directory(parent, name)?);
            current.push(step);
            continue;
        }
        if !meta.is_file() || !pending.is_empty() {
            return Err(io::Error::other("expected a regular file"));
        }
        let file = open(parent, name, &no_follow_options())?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("expected a regular file"));
        }
        #[cfg(windows)]
        if Identity::read(&file)?.mode
            & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
        {
            return Err(io::Error::other("file is a reparse point"));
        }
        return Ok((Resolved::File(file), links));
    }
    Ok((Resolved::Directory, links))
}

#[cfg(unix)]
fn link_identity(parent: &File, name: &Path) -> io::Result<Identity> {
    use cap_primitives::fs::MetadataExt;
    let meta = stat(parent, name, FollowSymlinks::No)?;
    if !meta.is_symlink() {
        return Err(io::Error::from(io::ErrorKind::Interrupted));
    }
    Ok(Identity {
        object: (meta.dev(), meta.ino().into()),
        modified: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        changed: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        mode: meta.mode(),
        length: meta.len(),
    })
}

#[cfg(windows)]
fn link_identity(parent: &File, name: &Path) -> io::Result<Identity> {
    use cap_primitives::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES,
    };
    let mut options = RelativeOptions::new();
    options
        ._cap_fs_ext_follow(FollowSymlinks::No)
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    let identity = Identity::read(&open(parent, name, &options)?)?;
    if identity.mode & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Err(io::Error::from(io::ErrorKind::Interrupted));
    }
    Ok(identity)
}

impl Grant<'_> {
    fn open(&self) -> io::Result<(File, Vec<LinkStamp>)> {
        let (resolved, links) = match *self {
            Self::Root { root, relative } => resolve(root, relative, true)?,
            Self::Exact(path) => {
                let (volume, relative) = volume_and_relative(path)?;
                resolve(&volume, relative, false)?
            }
        };
        match resolved {
            Resolved::File(file) => Ok((file, links)),
            Resolved::Directory => Err(io::Error::other("expected a regular file")),
        }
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
        let before = Identity::read(&file)?;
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
            || Identity::read(&file)? != before
            || Identity::read(&current)? != before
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

#[derive(Debug, Eq, PartialEq)]
enum Entry {
    File(Observation),
    Directory(Identity),
    Link {
        identity: Identity,
        target: PathBuf,
        internal: bool,
    },
    Special,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Inventory {
    entries: BTreeMap<PathBuf, Entry>,
}

impl Inventory {
    pub fn read(root: &Path, destination: Option<&Path>) -> io::Result<Self> {
        let mut inventory = Self {
            entries: BTreeMap::new(),
        };
        inventory.walk(root, &open_root(root)?, Path::new(""), destination)?;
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
                Entry::Special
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
        handle: &File,
        relative: &Path,
        destination: Option<&Path>,
    ) -> io::Result<()> {
        self.entries.insert(
            relative.to_owned(),
            Entry::Directory(Identity::read(handle)?),
        );
        if let Some(base) = destination {
            fs::create_dir(base.join(relative))?;
        }
        for child in read_base_dir(handle)? {
            let child = child?;
            let name = child.file_name();
            let name = Path::new(&name);
            let path = relative.join(name);
            let output = destination.map(|base| base.join(&path));
            let meta = stat(handle, name, FollowSymlinks::No)?;
            let entry = if meta.is_symlink() {
                let target = read_link_contents(handle, name)?;
                let identity = link_identity(handle, name)?;
                let resolved = resolve(root, &path, true).ok();
                if let (Some((resolved, _)), Some(output)) = (&resolved, &output) {
                    let staged_target = if target.is_absolute() {
                        let mut up = PathBuf::new();
                        for _ in relative.components() {
                            up.push("..");
                        }
                        up.join(
                            super::snapshot::original_join(root, &target)
                                .strip_prefix(root)
                                .map_err(io::Error::other)?,
                        )
                    } else {
                        target.clone()
                    };
                    make_link(
                        &staged_target,
                        output,
                        matches!(resolved, Resolved::Directory),
                    )?;
                }
                Entry::Link {
                    identity,
                    target,
                    internal: resolved.is_some(),
                }
            } else if is_reparse(&meta) {
                Entry::Special
            } else if meta.is_dir() {
                self.walk(root, &directory(handle, name)?, &path, destination)?;
                continue;
            } else if meta.is_file() {
                let observation = Grant::Root {
                    root,
                    relative: &path,
                }
                .read(output.as_deref())?;
                if !observation.links.is_empty() {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                #[cfg(unix)]
                if let Some(output) = output {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(
                        output,
                        fs::Permissions::from_mode(observation.identity.mode & 0o777),
                    )?;
                }
                Entry::File(observation)
            } else {
                Entry::Special
            };
            self.entries.insert(path, entry);
        }
        Ok(())
    }
}

#[cfg(unix)]
fn make_link(target: &Path, path: &Path, _: bool) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(windows)]
fn make_link(target: &Path, path: &Path, directory: bool) -> io::Result<()> {
    if directory {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}
