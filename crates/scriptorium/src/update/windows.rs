use std::{
    fs,
    io::{BufRead, BufReader, Error, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::{
    Foundation::{FILETIME, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, SYNCHRONIZE,
    },
    System::{
        Console::{GetStdHandle, STD_INPUT_HANDLE},
        Threading::{
            CREATE_NO_WINDOW, GetCurrentProcessId, GetProcessTimes, OpenProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
};

use super::{
    EXECUTABLE, Result, ownership,
    transaction::{self, Binding, Journal},
    transport::Profile,
    windows_access,
};

pub(super) const OUTCOME: &str = ".scriptorium-update-result.json";
pub(super) const HANDOFF: &str = ".scriptorium-update-handoff.json";
pub(super) const HELPER: &str = ".scriptorium-update-helper.exe";
pub(super) const RECOVERY_HELPER: &str = ".scriptorium-update-recovery.exe";
const CONSUMED: &str = ".scriptorium-update-consumed.json";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    id: String,
    binding: Binding,
    helper_pid: u32,
    helper_started: u64,
    activate: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Outcome {
    id: String,
    binding: Binding,
    status: u8,
    diagnostic: String,
    notice_shown: bool,
}

#[repr(C)]
struct OsVersion {
    size: u32,
    major: u32,
    minor: u32,
    build: u32,
    platform: u32,
    service_pack: [u16; 128],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn RtlGetVersion(version: *mut OsVersion) -> i32;
}

pub(super) fn host_version() -> Result<String> {
    let mut version: OsVersion = unsafe { std::mem::zeroed() };
    version.size = size_of::<OsVersion>() as u32;
    if unsafe { RtlGetVersion(&mut version) } != 0 {
        return Err("The Windows version is unavailable.".into());
    }
    Ok(format!(
        "{}.{}.{}",
        version.major, version.minor, version.build
    ))
}

pub(super) fn replace_path(source: &Path, destination: &Path) -> Result<()> {
    let source: Vec<_> = source.as_os_str().encode_wide().chain([0]).collect();
    let destination: Vec<_> = destination.as_os_str().encode_wide().chain([0]).collect();
    if unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        return Err(Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn check_outcome(image: &Path, dir: &Path, profile: &Profile) -> Result<()> {
    if transaction::exists(&dir.join(OUTCOME))? {
        read_outcome(image, dir, profile)?;
    }
    if transaction::exists(&dir.join(HANDOFF))? {
        let path = dir.join(HANDOFF);
        windows_access::protected_file(&path)?;
        let handoff: Handoff = serde_json::from_slice(&ownership::read_limited(&path, 64 * 1024)?)
            .map_err(|_| "Pending handoff has no valid binding. Recover with the matching build or reinstall.")?;
        if handoff.binding != Binding::new(image, profile) {
            return Err("Pending handoff belongs to another trusted build. Recover with the matching build or reinstall.".into());
        }
    }
    Ok(())
}

pub(super) fn handoff_active(image: &Path, dir: &Path, profile: &Profile) -> Result<bool> {
    let path = dir.join(HANDOFF);
    if !transaction::exists(&path)? {
        return Ok(false);
    }
    windows_access::protected_file(&path)?;
    let handoff: Handoff = serde_json::from_slice(&ownership::read_limited(&path, 64 * 1024)?)?;
    if handoff.binding != Binding::new(image, profile) {
        return Err("The pending handoff belongs to another trusted build.".into());
    }
    live(&handoff)
}

fn read_outcome(image: &Path, dir: &Path, profile: &Profile) -> Result<Outcome> {
    let path = dir.join(OUTCOME);
    windows_access::protected_file(&path)?;
    let outcome: Outcome = serde_json::from_slice(&ownership::read_limited(&path, 64 * 1024)?)
        .map_err(|_| "The saved update outcome has no valid binding. Recover with the matching build or reinstall.")?;
    if outcome.id.len() != 32
        || outcome.status > 1
        || outcome.binding != Binding::new(image, profile)
    {
        return Err("The saved update outcome belongs to another trusted build or is invalid. Recover with the matching build or reinstall.".into());
    }
    Ok(outcome)
}

fn read_handoff(dir: &Path, journal: &Journal) -> Result<Option<Handoff>> {
    let path = dir.join(HANDOFF);
    if !transaction::exists(&path)? {
        return Ok(None);
    }
    windows_access::protected_file(&path)?;
    let handle: Handoff = serde_json::from_slice(&ownership::read_limited(&path, 64 * 1024)?)?;
    if handle.id != journal.id || handle.binding != journal.binding {
        return Err("The pending Windows handoff describes a different transaction.".into());
    }
    Ok(Some(handle))
}

fn creation_time(handle: HANDLE) -> Result<u64> {
    let (mut created, mut exited, mut kernel, mut user): (FILETIME, FILETIME, FILETIME, FILETIME) =
        unsafe { std::mem::zeroed() };
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(Error::last_os_error().into());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn live(handoff: &Handoff) -> Result<bool> {
    let handle = unsafe {
        OpenProcess(
            SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            handoff.helper_pid,
        )
    };
    if handle.is_null() {
        let error = Error::last_os_error();
        if error.raw_os_error() == Some(87) {
            return Ok(false); // The PID has no process.
        }
        return Err(error.into());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    if creation_time(handle.as_raw_handle())? != handoff.helper_started {
        return Ok(false);
    }
    match unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) } {
        WAIT_OBJECT_0 => Ok(false),
        WAIT_TIMEOUT => Ok(true),
        _ => Err(Error::last_os_error().into()),
    }
}

fn save_outcome(dir: &Path, journal: &Journal, status: u8, diagnostic: String) -> Result<()> {
    let outcome = Outcome {
        id: journal.id.clone(),
        binding: journal.binding.clone(),
        status,
        diagnostic,
        notice_shown: false,
    };
    super::checkpoint("before-outcome");
    transaction::write_json(dir, OUTCOME, &outcome)?;
    super::checkpoint("after-outcome");
    Ok(())
}

pub(super) fn resume(
    image: &Path,
    dir: &Path,
    profile: &Profile,
    update: bool,
) -> Result<Option<u8>> {
    if transaction::exists(&dir.join(transaction::JOURNAL))? {
        let journal = match transaction::load_journal(image, dir, profile) {
            Ok(journal) => journal,
            Err(error) => {
                eprintln!(
                    "Cannot recover the installation: {error} Reinstall using an independently verified archive."
                );
                return Ok(Some(1));
            }
        };
        if let Some(handoff) = read_handoff(dir, &journal)?
            && live(&handoff)?
        {
            eprintln!("An update handoff is pending. Repeat your command after it finishes.");
            return Ok(Some(3));
        }
        let recovered = (|| {
            if transaction::exists(&dir.join(OUTCOME))? {
                let outcome = read_outcome(image, dir, profile)?;
                if outcome.id != journal.id {
                    return Err(
                        "The recorded update outcome describes a different transaction.".into(),
                    );
                }
            } else {
                if transaction::needs_image_rollback(image, dir, &journal)? {
                    return handoff(image, dir, &journal, false).map(Some);
                }
                let status = transaction::recover_pair(image, dir, &journal)?;
                save_outcome(
                    dir,
                    &journal,
                    status,
                    if status == 0 {
                        "Recovered the committed update.".into()
                    } else {
                        "Rolled back the interrupted update.".into()
                    },
                )?;
            }
            transaction::clean(dir)?;
            Ok::<_, Box<dyn std::error::Error>>(None)
        })();
        match recovered {
            Ok(Some(status)) => return Ok(Some(status)),
            Ok(None) => {}
            Err(error) => {
                eprintln!(
                    "Cannot recover the installation: {error} Reinstall using an independently verified archive."
                );
                return Ok(Some(1));
            }
        }
    }
    for name in [HELPER, RECOVERY_HELPER] {
        let helper = dir.join(name);
        if transaction::exists(&helper)? {
            windows_access::protected_file(&helper)?;
            fs::remove_file(helper)?;
        }
    }
    transaction::installed_receipt(image, dir)?;
    let mut outcome = read_outcome(image, dir, profile)?;
    if update {
        eprintln!("{}", outcome.diagnostic);
        let consumed = dir.join(CONSUMED);
        if transaction::exists(&consumed)? {
            windows_access::protected_file(&consumed)?;
        }
        replace_path(&dir.join(OUTCOME), &consumed)?;
        fs::remove_file(consumed)?;
        return Ok(Some(outcome.status));
    }
    if !outcome.notice_shown {
        eprintln!("{}", outcome.diagnostic);
        outcome.notice_shown = true;
        transaction::write_json(dir, OUTCOME, &outcome)?;
    }
    Ok(None)
}

pub(super) fn handoff(image: &Path, dir: &Path, journal: &Journal, activate: bool) -> Result<u8> {
    // The failed activation's image may still be held open after its process
    // exits. Recovery runs a copy of the current image from a separate path.
    let name = if activate { HELPER } else { RECOVERY_HELPER };
    let helper = dir.join(name);
    windows_access::protected_file(image)?;
    let current = std::env::current_exe()?;
    let expected = ownership::hash(&current)?;
    let reusable = if transaction::exists(&helper)? {
        windows_access::protected_file(&helper)?;
        ownership::hash(&helper).is_ok_and(|hash| hash == expected)
    } else {
        false
    };
    if !reusable {
        super::checkpoint(if activate {
            "before-copy-helper"
        } else {
            "before-copy-recovery-helper"
        });
        transaction::copy_to(dir, name, 0o700, image)
            .map_err(|error| format!("Cannot prepare the Windows update helper: {error}"))?;
        super::checkpoint(if activate {
            "after-copy-helper"
        } else {
            "after-copy-recovery-helper"
        });
    }
    windows_access::protected_file(&helper)?;
    if ownership::hash(&helper)? != expected {
        return Err("The temporary helper does not match the running executable.".into());
    }
    let process = unsafe {
        OpenProcess(
            SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            GetCurrentProcessId(),
        )
    };
    if process.is_null() {
        return Err(Error::last_os_error().into());
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    super::checkpoint("before-helper");
    let mut child = Command::new(helper)
        .arg("--internal-update-helper")
        .arg(&journal.id)
        .current_dir(dir)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::from(process))
        .stdout(Stdio::piped())
        .stderr(
            if cfg!(feature = "staging-update")
                && std::env::var_os("SCRIPTORIUM_STAGING_PAUSE_FILE").is_some()
            {
                Stdio::inherit()
            } else {
                Stdio::null()
            },
        )
        .spawn()
        .map_err(|error| format!("Cannot launch the verified Windows update helper: {error}"))?;
    let setup = (|| {
        let info = Handoff {
            id: journal.id.clone(),
            binding: journal.binding.clone(),
            helper_pid: child.id(),
            helper_started: creation_time(child.as_raw_handle())?,
            activate,
        };
        transaction::write_json(dir, HANDOFF, &info)?;
        let (ready, receive) = mpsc::sync_channel(1);
        let pipe = child
            .stdout
            .take()
            .ok_or("The update helper has no ready pipe.")?;
        std::thread::spawn(move || {
            let mut line = String::new();
            let result = BufReader::new(pipe).read_line(&mut line).map(|_| line);
            let _ = ready.send(result);
        });
        if receive.recv_timeout(Duration::from_secs(30))??.trim_end() != "ready" {
            return Err("The update helper did not report readiness.".into());
        }
        Ok::<(), Box<dyn std::error::Error>>(())
    })();
    if let Err(error) = setup {
        let _ = child.kill();
        eprintln!("The update helper could not start: {error}");
        return Ok(1);
    }
    super::checkpoint("after-helper-ready");
    eprintln!("The update handoff is pending. Repeat your command after it finishes.");
    Ok(3)
}

pub(super) fn helper(current: &Path, id: &str, profile: &Profile) -> Result<u8> {
    let dir = current
        .parent()
        .ok_or("The helper has no installation directory.")?;
    let activate = match current.file_name().and_then(|name| name.to_str()) {
        Some(HELPER) => true,
        Some(RECOVERY_HELPER) => false,
        _ => return Err("The updater helper was invoked from an unexpected path.".into()),
    };
    windows_access::check_installation_directory(dir)?;
    windows_access::protected_file(current)?;
    let image = dir.join(EXECUTABLE);
    let journal = transaction::load_journal(&image, dir, profile)?;
    if journal.id != id || ownership::hash(current)? != ownership::hash(&image)? {
        return Err("The updater helper does not match the recorded transaction.".into());
    }
    let parent = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if parent.is_null() || unsafe { WaitForSingleObject(parent, 0) } != WAIT_TIMEOUT {
        return Err("The helper did not inherit a live invoking-process handle.".into());
    }
    let mut parent_path = vec![0u16; 32768];
    let mut length = parent_path.len() as u32;
    if unsafe { QueryFullProcessImageNameW(parent, 0, parent_path.as_mut_ptr(), &mut length) } == 0
        || Path::new(&std::ffi::OsString::from_wide(
            &parent_path[..length as usize],
        ))
        .canonicalize()?
            != image
    {
        return Err("The inherited process does not own this installation entry point.".into());
    }
    println!("ready");
    std::io::stdout().flush()?;
    if unsafe { WaitForSingleObject(parent, u32::MAX) } != WAIT_OBJECT_0 {
        return Err("The helper could not wait for the invoking process.".into());
    }
    let _lock = transaction::installation_lock(dir)?;
    let journal = transaction::load_journal(&image, dir, profile)?;
    let handoff = read_handoff(dir, &journal)?.ok_or("The updater handoff record is missing.")?;
    if journal.id != id
        || handoff.activate != activate
        || handoff.helper_pid != unsafe { GetCurrentProcessId() }
    {
        return Err("The helper no longer owns this update handoff.".into());
    }

    let (status, diagnostic) = if handoff.activate {
        let staged = dir.join(transaction::STAGED_IMAGE);
        match transaction::activate(&image, dir, &staged, journal) {
            Ok(()) => (0, "The update committed successfully.".into()),
            Err(error) => {
                let journal = transaction::load_journal(&image, dir, profile)?;
                let status = transaction::recover_pair(&image, dir, &journal)?;
                (
                    status,
                    format!("Update activation ended with recovery: {error}"),
                )
            }
        }
    } else {
        let status = transaction::recover_pair(&image, dir, &journal)?;
        (status, "Recovered the interrupted update.".into())
    };
    let journal = transaction::load_journal(&image, dir, profile)?;
    save_outcome(dir, &journal, status, diagnostic)?;
    Ok(status)
}
