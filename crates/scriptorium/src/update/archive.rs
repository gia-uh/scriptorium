use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek, Write},
};

use sha2::{Digest, Sha256};

use super::{
    Result,
    metadata::{Target, member_path},
};

pub(super) fn extract(archive: File, target: &Target, output: &mut File) -> Result<()> {
    let found = if target.triple.ends_with("-msvc") {
        extract_zip(archive, target, output)?
    } else {
        extract_tar(archive, target, output)?
    };
    if !found {
        return Err("The archive does not contain the signed executable member.".into());
    }
    output.sync_all()?;
    Ok(())
}

fn unique_path(names: &mut HashSet<String>, path: &str, directory: bool) -> Result<String> {
    let path = if directory {
        path.strip_suffix('/').unwrap_or(path)
    } else {
        path
    };
    if !member_path(path) || !names.insert(path.to_ascii_lowercase()) {
        return Err("The archive contains an unsafe or duplicate member path.".into());
    }
    Ok(path.to_owned())
}

fn extract_zip(archive: impl Read + Seek, target: &Target, output: &mut File) -> Result<bool> {
    let mut archive = zip::ZipArchive::new(archive)?;
    let mut names = HashSet::new();
    let mut found = false;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let directory = entry.is_dir();
        if entry.is_symlink()
            || (!directory && !entry.is_file())
            || entry
                .unix_mode()
                .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000))
        {
            return Err("The ZIP archive contains a link or unsupported member type.".into());
        }
        let name = std::str::from_utf8(entry.name_raw())?;
        let path = unique_path(&mut names, name, directory)?;
        if path == target.executable {
            if directory || entry.size() != target.exe_bytes {
                return Err("The ZIP executable does not have the signed length.".into());
            }
            copy_executable(&mut entry, target, output)?;
            found = true;
        }
    }
    Ok(found)
}

fn extract_tar(archive: impl Read, target: &Target, output: &mut File) -> Result<bool> {
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    let mut names = HashSet::new();
    let mut found = false;
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let directory = kind.is_dir();
        if !directory && !kind.is_file() {
            return Err("The tar archive contains a link or unsupported member type.".into());
        }
        let raw = entry.path_bytes();
        let path = unique_path(&mut names, std::str::from_utf8(&raw)?, directory)?;
        if path == target.executable {
            if directory || entry.size() != target.exe_bytes {
                return Err("The tar executable does not have the signed length.".into());
            }
            copy_executable(&mut entry, target, output)?;
            found = true;
        }
    }
    Ok(found)
}

fn copy_executable(entry: &mut impl Read, target: &Target, output: &mut File) -> Result<()> {
    let mut reader = entry.take(target.exe_bytes + 1);
    let mut size = 0;
    let mut digest = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > target.exe_bytes {
            return Err("The extracted executable exceeds its signed length.".into());
        }
        digest.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
    if size != target.exe_bytes || format!("{:x}", digest.finalize()) != target.exe_sha256 {
        return Err("The extracted executable does not match the signed manifest.".into());
    }
    Ok(())
}
