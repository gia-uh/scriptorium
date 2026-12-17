#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use semver::Version;
use serde::{Deserialize, Serialize};
use tempfile::{NamedTempFile, TempDir};

use super::{
    EXECUTABLE, REPOSITORY, Result, TARGET, archive,
    ownership::{self, RECEIPT, Receipt},
    transport::{Profile, Service},
};

pub(super) const JOURNAL: &str = ".scriptorium-update.json";
const LOCK: &str = ".scriptorium-update.lock";
const OLD_IMAGE: &str = ".scriptorium-update-old";
const OLD_RECEIPT: &str = ".scriptorium-update-old.json";
pub(super) const STAGED_IMAGE: &str = if cfg!(windows) {
    ".scriptorium-update-new.exe"
} else {
    ".scriptorium-update-new"
};

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    repo: String,
    path: PathBuf,
    profile: String,
    origin: String,
    asset_origin: String,
    key_sha256: String,
}

impl Binding {
    pub(super) fn new(image: &Path, profile: &Profile) -> Self {
        Self {
            repo: REPOSITORY.into(),
            path: image.into(),
            profile: profile.name.into(),
            origin: profile.api.as_str().into(),
            asset_origin: profile.redirect.as_str().into(),
            key_sha256: profile.key_digest(),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    pub(super) id: String,
    pub(super) binding: Binding,
    old: Receipt,
    new: Receipt,
    pub(super) committed: bool,
}

pub(super) fn probe(image: &Path, profile: &Profile) -> Result<()> {
    // The staged image uses its own path for startup, so compare the profile
    // and version separately from the installation path.
    let binding = Binding::new(image, profile);
    println!(
        "{}",
        serde_json::to_string(&(
            env!("CARGO_PKG_VERSION"),
            TARGET,
            binding.repo,
            binding.profile,
            binding.origin,
            binding.asset_origin,
            binding.key_sha256
        ))?
    );
    Ok(())
}

pub(super) fn dispatch(
    image: &Path,
    update: bool,
    profile: Option<&Profile>,
) -> Result<Option<u8>> {
    let dir = image
        .parent()
        .ok_or("The executable has no installation directory.")?;
    let pending = exists(&dir.join(JOURNAL))?;
    #[cfg(windows)]
    let saved =
        exists(&dir.join(super::windows::OUTCOME))? || exists(&dir.join(super::windows::HANDOFF))?;
    #[cfg(not(windows))]
    let saved = false;
    let pending = pending || saved;
    if !update && !pending {
        return Ok(None);
    }
    if pending && profile.is_none() {
        return Err("Pending update state requires the matching trusted build or an independently verified reinstall.".into());
    }
    if update && !pending {
        if let Some(manager) = ownership::manager(&image.canonicalize()?)? {
            return Err(manager.advice().into());
        }
        if profile.is_none() {
            return Err(
                "Self-update is unavailable because this build has no release public key.".into(),
            );
        }
    }

    protected_directory(dir)?;
    if update && !pending {
        installed_receipt(image, dir).map_err(|error| {
            format!("Unknown or invalid installation: {error} Replace it manually with an independently verified archive.")
        })?;
    }
    let profile = profile.ok_or("This build has no release public key.")?;
    if pending {
        // Check a foreign binding before creating a lock or changing any files.
        validate_pending_binding(image, dir, profile)?;
        #[cfg(windows)]
        if super::windows::handoff_active(image, dir, profile)? {
            eprintln!("An update handoff is pending. Repeat your command after it finishes.");
            return Ok(Some(3));
        }
    }
    let _lock = installation_lock(dir)?;
    #[cfg(windows)]
    if exists(&dir.join(JOURNAL))? || exists(&dir.join(super::windows::OUTCOME))? {
        return super::windows::resume(image, dir, profile, update);
    }
    #[cfg(unix)]
    if exists(&dir.join(JOURNAL))? {
        let recovery =
            load_journal(image, dir, profile).and_then(|journal| recover(image, dir, &journal));
        let status = match recovery {
            Ok(status) => status,
            Err(error) => {
                eprintln!(
                    "Cannot recover the installation: {error} Reinstall using an independently verified archive."
                );
                return Ok(Some(1));
            }
        };
        if update {
            return Ok(Some(status));
        }
        if installed_receipt(image, dir).is_err() {
            eprintln!(
                "The installation changed during recovery. Repeat the command with the original arguments."
            );
            return Ok(Some(1));
        }
        return Ok(None);
    }
    if !update {
        return Ok(None);
    }
    if let Some(manager) = ownership::manager(&image.canonicalize()?)? {
        return Err(manager.advice().into());
    }
    let old = installed_receipt(image, dir).map_err(|error| {
        format!("Unknown or invalid installation: {error} Replace it manually with an independently verified archive.")
    })?;
    match upgrade(image, dir, profile, old) {
        Ok(status) => Ok(Some(status)),
        Err(error) => {
            eprintln!("Self-update failed: {error}");
            Ok(Some(1))
        }
    }
}

pub(super) fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn protected_directory(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    let user = unsafe { libc::geteuid() };
    if !metadata.is_dir()
        || metadata.uid() != user
        || metadata.mode() & 0o022 != 0
        || path.canonicalize()? != path
    {
        return Err(
            "The installation directory is not a protected, owner-controlled directory.".into(),
        );
    }
    for ancestor in path.ancestors().skip(1) {
        let info = fs::symlink_metadata(ancestor)?;
        if !info.is_dir()
            || !matches!(info.uid(), 0) && info.uid() != user
            || info.mode() & 0o022 != 0 && (info.mode() & 0o1000 == 0 || info.uid() != 0)
        {
            return Err("An installation ancestor permits unsafe replacement.".into());
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn protected_file(path: &Path) -> Result<fs::Metadata> {
    let info = fs::symlink_metadata(path)?;
    if !info.is_file()
        || info.file_type().is_symlink()
        || info.nlink() != 1
        || info.uid() != unsafe { libc::geteuid() }
        || info.mode() & 0o022 != 0
    {
        return Err("An installation file is not a protected regular file.".into());
    }
    Ok(info)
}

#[cfg(windows)]
fn protected_directory(path: &Path) -> Result<()> {
    super::windows_access::check_installation_directory(path)
}

#[cfg(windows)]
pub(super) fn protected_file(path: &Path) -> Result<fs::Metadata> {
    super::windows_access::protected_file(path)?;
    Ok(fs::symlink_metadata(path)?)
}

pub(super) fn installation_lock(dir: &Path) -> Result<File> {
    let path = dir.join(LOCK);
    if exists(&path)? {
        protected_file(&path)?;
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let lock = options.open(&path)?;
    let info = protected_file(&path)?;
    #[cfg(unix)]
    {
        let opened = lock.metadata()?;
        if (opened.dev(), opened.ino()) != (info.dev(), info.ino()) {
            return Err("The installation lock changed while opening it.".into());
        }
    }
    #[cfg(windows)]
    let _ = info;
    lock.lock()?;
    Ok(lock)
}

pub(super) fn installed_receipt(image: &Path, dir: &Path) -> Result<Receipt> {
    if image.file_name().and_then(|name| name.to_str()) != Some(EXECUTABLE) {
        return Err(
            "Unknown installation. Replace it manually with an independently verified archive."
                .into(),
        );
    }
    let receipt_path = dir.join(RECEIPT);
    protected_file(&receipt_path).map_err(
        |_| "Unknown installation. Replace it manually with an independently verified archive.",
    )?;
    protected_file(image)?;
    #[cfg(target_os = "linux")]
    let running = Path::new("/proc/self/exe");
    #[cfg(not(target_os = "linux"))]
    let running = image;
    verify_running_image(image, running)?;
    let receipt: Receipt =
        serde_json::from_slice(&ownership::read_limited(&receipt_path, 64 * 1024)?)?;
    receipt.check(image)?;
    if receipt.version != env!("CARGO_PKG_VERSION") || ownership::hash(running)? != receipt.sha256 {
        return Err("The installation receipt does not match the running executable.".into());
    }
    Ok(receipt)
}

#[cfg(target_os = "linux")]
fn verify_running_image(image: &Path, running: &Path) -> Result<()> {
    let entry = fs::metadata(image)?;
    let process = fs::metadata(running)?;
    if (entry.dev(), entry.ino()) != (process.dev(), process.ino()) {
        return Err("The installation entry point does not match the running executable.".into());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn verify_running_image(image: &Path, _: &Path) -> Result<()> {
    // Match XNU's proc_regionwithpathinfo ABI. proc_regioninfo is a 96-byte
    // prefix on arm64 and libc provides the vnode layout.
    #[repr(C)]
    struct RegionWithPath {
        region: [u64; 12],
        vnode: libc::vnode_info_path,
    }
    const PROC_PIDREGIONPATHINFO: libc::c_int = 8;
    let mut region = std::mem::MaybeUninit::<RegionWithPath>::uninit();
    let size = size_of::<RegionWithPath>() as libc::c_int;
    let bytes = unsafe {
        let header = libc::_dyld_get_image_header(0);
        if header.is_null() {
            return Err("The running executable has no Mach-O image header.".into());
        }
        libc::proc_pidinfo(
            libc::getpid(),
            PROC_PIDREGIONPATHINFO,
            header as u64,
            region.as_mut_ptr().cast(),
            size,
        )
    };
    if bytes != size {
        return Err("The running executable's mapped vnode is unavailable.".into());
    }
    let mapped = unsafe { region.assume_init() }.vnode.vip_vi.vi_stat;
    let entry = fs::metadata(image)?;
    if (entry.dev(), entry.ino()) != (u64::from(mapped.vst_dev), mapped.vst_ino) {
        return Err("The installation entry point does not match the running executable.".into());
    }
    Ok(())
}

#[cfg(windows)]
fn verify_running_image(_: &Path, _: &Path) -> Result<()> {
    // Windows keeps the executable image section open until the process exits.
    // The handoff waits for precisely this reason before replacing the image.
    Ok(())
}

#[cfg(unix)]
fn sync_directory(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

pub(super) fn replace(
    dir: &Path,
    name: &str,
    mode: u32,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let mut temporary = NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    temporary
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    #[cfg(windows)]
    {
        let _ = mode;
        super::windows_access::make_private(temporary.path())?;
    }
    write(temporary.as_file_mut())?;
    temporary.as_file().sync_all()?;
    #[cfg(unix)]
    {
        temporary.persist(dir.join(name))?;
        sync_directory(dir)?;
    }
    #[cfg(windows)]
    {
        super::windows::replace_path(temporary.path(), &dir.join(name))?;
    }
    Ok(())
}

pub(super) fn write_json(dir: &Path, name: &str, value: &impl Serialize) -> Result<()> {
    replace(dir, name, 0o600, |file| {
        serde_json::to_writer(&mut *file, value)?;
        file.write_all(b"\n")?;
        Ok(())
    })
}

pub(super) fn copy_to(dir: &Path, name: &str, mode: u32, source: &Path) -> Result<()> {
    replace(dir, name, mode, |output| {
        std::io::copy(&mut File::open(source)?, output)?;
        Ok(())
    })
}

fn installed_pair(image: &Path, dir: &Path) -> Result<(String, Receipt)> {
    protected_file(image)?;
    let path = dir.join(RECEIPT);
    protected_file(&path)?;
    let receipt = serde_json::from_slice::<Receipt>(&ownership::read_limited(&path, 64 * 1024)?)?;
    receipt.check(image)?;
    Ok((ownership::hash(image)?, receipt))
}

pub(super) fn clean(dir: &Path) -> Result<()> {
    super::checkpoint("before-cleanup");
    let names = [
        (
            OLD_IMAGE,
            "before-remove-old-image",
            "after-remove-old-image",
        ),
        (
            OLD_RECEIPT,
            "before-remove-old-receipt",
            "after-remove-old-receipt",
        ),
        (
            STAGED_IMAGE,
            "before-remove-staged-image",
            "after-remove-staged-image",
        ),
        #[cfg(windows)]
        (
            super::windows::HELPER,
            "before-remove-helper",
            "after-remove-helper",
        ),
        #[cfg(windows)]
        (
            super::windows::RECOVERY_HELPER,
            "before-remove-recovery-helper",
            "after-remove-recovery-helper",
        ),
        #[cfg(windows)]
        (
            super::windows::HANDOFF,
            "before-remove-handoff",
            "after-remove-handoff",
        ),
        (JOURNAL, "before-remove-journal", "after-remove-journal"),
    ];
    let mut removable = Vec::new();
    for (name, before, after) in names {
        let path = dir.join(name);
        if exists(&path)? {
            protected_file(&path)?;
            removable.push((path, before, after));
        }
    }
    for (path, before, after) in removable {
        super::checkpoint(before);
        fs::remove_file(path)?;
        #[cfg(unix)]
        sync_directory(dir)?;
        super::checkpoint(after);
    }
    Ok(())
}

#[cfg(unix)]
fn recover(image: &Path, dir: &Path, journal: &Journal) -> Result<u8> {
    let status = recover_pair(image, dir, journal)?;
    clean(dir)?;
    if status == 0 {
        eprintln!("Recovered committed update to {}.", journal.new.version);
    } else {
        eprintln!("Rolled back interrupted update to {}.", journal.old.version);
    }
    Ok(status)
}

pub(super) fn recover_pair(image: &Path, dir: &Path, journal: &Journal) -> Result<u8> {
    journal.old.check(image)?;
    journal.new.check(image)?;
    let mut expected = journal.old.clone();
    expected.version.clone_from(&journal.new.version);
    expected.sha256.clone_from(&journal.new.sha256);
    if expected != journal.new
        || journal.old.version.parse::<Version>()? >= journal.new.version.parse::<Version>()?
    {
        return Err(
            "The recorded update does not describe a newer image with the same ownership.".into(),
        );
    }
    let (digest, receipt) = installed_pair(image, dir)?;
    if journal.committed {
        if digest != journal.new.sha256 || receipt != journal.new {
            return Err("The committed installation does not match the recorded new pair.".into());
        }
    } else {
        if (digest != journal.old.sha256 && digest != journal.new.sha256)
            || (receipt != journal.old && receipt != journal.new)
        {
            return Err(
                "The installed image or receipt does not match either recorded pair.".into(),
            );
        }
        let old_image = dir.join(OLD_IMAGE);
        let old_receipt = dir.join(OLD_RECEIPT);
        if digest != journal.old.sha256 {
            protected_file(&old_image)?;
            if ownership::hash(&old_image)? != journal.old.sha256 {
                return Err(
                    "The recovery image does not match the recorded original image.".into(),
                );
            }
        }
        if receipt != journal.old {
            protected_file(&old_receipt)?;
            let backup: Receipt =
                serde_json::from_slice(&ownership::read_limited(&old_receipt, 64 * 1024)?)?;
            if backup != journal.old {
                return Err(
                    "The recovery receipt does not match the recorded original receipt.".into(),
                );
            }
        }
        if digest != journal.old.sha256 {
            super::checkpoint("before-rollback-image");
            copy_to(dir, EXECUTABLE, 0o700, &old_image)?;
            super::checkpoint("after-rollback-image");
        }
        if receipt != journal.old {
            super::checkpoint("before-rollback-receipt");
            copy_to(dir, RECEIPT, 0o600, &old_receipt)?;
            super::checkpoint("after-rollback-receipt");
        }
        if installed_pair(image, dir)? != (journal.old.sha256.clone(), journal.old.clone()) {
            return Err(
                "The installation could not be restored to the recorded original pair.".into(),
            );
        }
    }
    Ok(u8::from(!journal.committed))
}

#[cfg(unix)]
fn host_version() -> Result<String> {
    let mut command = if cfg!(target_os = "linux") {
        let mut command = Command::new("/usr/bin/uname");
        command.arg("-r");
        command
    } else {
        let mut command = Command::new("/usr/bin/sw_vers");
        command.arg("-productVersion");
        command
    };
    let output = command.env_clear().output()?;
    if !output.status.success() {
        return Err("The host OS version is unavailable.".into());
    }
    Ok(std::str::from_utf8(&output.stdout)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

#[cfg(windows)]
fn host_version() -> Result<String> {
    super::windows::host_version()
}

fn preflight(staged: &Path, scratch: &Path, version: &Version, profile: &Profile) -> Result<()> {
    let mut command = Command::new(staged);
    command
        .arg("--internal-update-probe")
        .current_dir(scratch)
        .env_clear()
        .env("HOME", scratch)
        .env("PATH", scratch)
        .stdin(Stdio::null());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    let output = command.output()?;
    let expected = serde_json::to_vec(&(
        version.to_string(),
        TARGET,
        REPOSITORY,
        profile.name,
        profile.api.as_str(),
        profile.redirect.as_str(),
        profile.key_digest(),
    ))?;
    if !output.status.success() || output.stdout.strip_suffix(b"\n") != Some(&expected) {
        return Err(
            "The staged executable failed its version and update-profile startup check.".into(),
        );
    }
    Ok(())
}

fn upgrade(image: &Path, dir: &Path, profile: &Profile, old: Receipt) -> Result<u8> {
    let service = Service::new(profile);
    let (release, manifest) = service.manifest()?;
    let target = manifest.target(TARGET, &host_version()?)?;
    let version = manifest.version()?;
    match version.cmp(&old.version.parse::<Version>()?) {
        std::cmp::Ordering::Less => {
            return Err("The signed release is older than this installation.".into());
        }
        std::cmp::Ordering::Equal => {
            println!("Scriptorium {} is already current.", old.version);
            return Ok(0);
        }
        std::cmp::Ordering::Greater => {}
    }
    let scratch = TempDir::with_prefix_in(".scriptorium-stage-", dir)?;
    let mut container = tempfile::tempfile_in(scratch.path())?;
    service.archive(&release, target, &mut container)?;
    use std::io::Seek;
    container.rewind()?;
    let staged = scratch.path().join(EXECUTABLE);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o700);
    let mut output = options.open(&staged)?;
    archive::extract(container, target, &mut output)?;
    drop(output);
    preflight(&staged, scratch.path(), &version, profile)?;

    let mut new = old.clone();
    new.version = version.to_string();
    new.sha256.clone_from(&target.exe_sha256);
    let mut identifier = [0; 16];
    getrandom::fill(&mut identifier)
        .map_err(|_| "Could not generate an update transaction identifier.")?;
    let journal = Journal {
        id: format!("{:032x}", u128::from_be_bytes(identifier)),
        binding: Binding::new(image, profile),
        old,
        new,
        committed: false,
    };
    super::checkpoint("before-copy-old-image");
    copy_to(dir, OLD_IMAGE, 0o600, image)?;
    super::checkpoint("after-copy-old-image");
    super::checkpoint("before-copy-old-receipt");
    copy_to(dir, OLD_RECEIPT, 0o600, &dir.join(RECEIPT))?;
    super::checkpoint("after-copy-old-receipt");
    super::checkpoint("before-copy-staged-image");
    copy_to(dir, STAGED_IMAGE, 0o700, &staged)?;
    super::checkpoint("after-copy-staged-image");
    scratch.close()?;
    super::checkpoint("before-journal");
    write_json(dir, JOURNAL, &journal)?;
    super::checkpoint("after-journal");
    #[cfg(windows)]
    {
        super::windows::handoff(image, dir, &journal, true)
    }
    #[cfg(unix)]
    {
        let version = journal.new.version.clone();
        if let Err(error) = activate(image, dir, &dir.join(STAGED_IMAGE), journal) {
            let journal = load_journal(image, dir, profile)?;
            recover(image, dir, &journal)?;
            return Err(error);
        }
        clean(dir)?;
        println!("Updated Scriptorium to {version}.");
        Ok(0)
    }
}

pub(super) fn activate(
    image: &Path,
    dir: &Path,
    staged: &Path,
    mut journal: Journal,
) -> Result<()> {
    protected_file(staged)?;
    if ownership::hash(staged)? != journal.new.sha256
        || installed_pair(image, dir)? != (journal.old.sha256.clone(), journal.old.clone())
    {
        return Err(
            "The staged or installed files no longer match the verified transaction.".into(),
        );
    }
    super::checkpoint("before-image");
    copy_to(dir, EXECUTABLE, 0o700, staged)?;
    super::checkpoint("after-image");
    super::checkpoint("before-receipt");
    write_json(dir, RECEIPT, &journal.new)?;
    super::checkpoint("after-receipt");
    if installed_pair(image, dir)? != (journal.new.sha256.clone(), journal.new.clone()) {
        return Err(
            "The activated image and receipt do not match the verified replacement.".into(),
        );
    }
    journal.committed = true;
    super::checkpoint("before-commit");
    write_json(dir, JOURNAL, &journal)?;
    super::checkpoint("after-commit");
    Ok(())
}

fn bound_journal_bytes(image: &Path, dir: &Path, profile: &Profile) -> Result<Vec<u8>> {
    #[derive(Deserialize)]
    struct Identity {
        binding: Binding,
    }
    let path = dir.join(JOURNAL);
    protected_file(&path)?;
    let bytes = ownership::read_limited(&path, 64 * 1024)?;
    let identity: Identity = serde_json::from_slice(&bytes).map_err(|_| {
        "Pending update state has no valid binding. Recover with the matching build or reinstall."
    })?;
    if identity.binding != Binding::new(image, profile) {
        return Err("Pending update state belongs to another trusted build. Recover with the matching build or reinstall.".into());
    }
    Ok(bytes)
}

pub(super) fn load_journal(image: &Path, dir: &Path, profile: &Profile) -> Result<Journal> {
    let journal: Journal = serde_json::from_slice(&bound_journal_bytes(image, dir, profile)?)?;
    if journal.id.len() != 32
        || !journal
            .id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err("The pending update has an invalid transaction identifier.".into());
    }
    Ok(journal)
}

fn validate_pending_binding(image: &Path, dir: &Path, profile: &Profile) -> Result<()> {
    if exists(&dir.join(JOURNAL))? {
        bound_journal_bytes(image, dir, profile)?;
    }
    #[cfg(windows)]
    super::windows::check_outcome(image, dir, profile)?;
    Ok(())
}

#[cfg(windows)]
pub(super) fn needs_image_rollback(image: &Path, dir: &Path, journal: &Journal) -> Result<bool> {
    let (digest, receipt) = installed_pair(image, dir)?;
    if (digest != journal.old.sha256 && digest != journal.new.sha256)
        || (receipt != journal.old && receipt != journal.new)
    {
        return Err("The installation does not match either recorded pair.".into());
    }
    Ok(!journal.committed && digest != journal.old.sha256)
}
