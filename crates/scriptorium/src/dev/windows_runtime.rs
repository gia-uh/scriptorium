use std::{
    ffi::{OsString, c_void},
    fs::{File, OpenOptions},
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
    sync::atomic::Ordering,
};
use windows_sys::Win32::{
    Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SE_FILE_OBJECT, SetSecurityInfo,
        },
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetAclInformation,
        GetSecurityDescriptorControl, GetTokenInformation, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ALL_ACCESS,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_CREATION_DISPOSITION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle, OPEN_ALWAYS, OPEN_EXISTING, READ_CONTROL, WRITE_OWNER,
    },
    System::{
        Console::{CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

unsafe extern "system" fn interrupt(event: u32) -> i32 {
    if matches!(event, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        super::INTERRUPTED.store(true, Ordering::Relaxed);
        1
    } else {
        0
    }
}

pub(in super::super) fn install_interrupt() -> io::Result<()> {
    // The handler writes a lock-free atomic and returns.
    checked(unsafe { SetConsoleCtrlHandler(Some(interrupt), 1) })
}

fn checked(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // The Windows security APIs allocate these buffers with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

struct User {
    // Aligned storage for TOKEN_USER and the SID to which it points.
    token_user: Vec<usize>,
}

impl User {
    fn current() -> io::Result<Self> {
        let mut token: HANDLE = null_mut();
        let mut size = 0;
        // GetTokenInformation first returns the required buffer size.
        unsafe {
            checked(OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY,
                &mut token,
            ))?;
            let token = OwnedHandle::from_raw_handle(token);
            GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
            let mut token_user = vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
            checked(GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                token_user.as_mut_ptr().cast(),
                size,
                &mut size,
            ))?;
            Ok(Self { token_user })
        }
    }

    fn sid(&self) -> PSID {
        // TOKEN_USER lives in this correctly aligned buffer for its lifetime.
        unsafe { (*self.token_user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn sid_string(&self) -> io::Result<OsString> {
        let mut sid = null_mut();
        // ConvertSidToStringSidW returns a null-terminated UTF-16 string.
        unsafe {
            checked(ConvertSidToStringSidW(self.sid(), &mut sid))?;
            let _allocation = LocalAllocation(sid.cast());
            let mut length = 0;
            while *sid.add(length) != 0 {
                length += 1;
            }
            Ok(OsString::from_wide(std::slice::from_raw_parts(sid, length)))
        }
    }

    fn descriptor(&self, directory: bool) -> io::Result<LocalAllocation> {
        let sid = self.sid_string()?;
        let sid = sid
            .to_str()
            .ok_or_else(|| io::Error::other("invalid account SID"))?;
        let inheritance = if directory { "OICI" } else { "" };
        let descriptor: Vec<u16> = format!("O:{sid}D:P(A;{inheritance};FA;;;{sid})")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut result: PSECURITY_DESCRIPTOR = null_mut();
        // The descriptor specifies an owner-only, protected, inheritable DACL.
        unsafe {
            checked(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                descriptor.as_ptr(),
                1,
                &mut result,
                null_mut(),
            ))?;
        }
        Ok(LocalAllocation(result))
    }

    fn verify(&self, file: &File, directory: bool, protected: bool) -> io::Result<()> {
        let metadata = file.metadata()?;
        let invalid = || io::Error::other("runtime object is not owner-only");
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (directory && !metadata.is_dir())
            || (!directory && !metadata.is_file())
        {
            return Err(invalid());
        }
        let mut owner = null_mut();
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor = null_mut();
        // The descriptor owns the owner and ACL buffers. Inspect them before
        // releasing the allocation, and reject any additional ACEs.
        unsafe {
            let code = GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            );
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            let _allocation = LocalAllocation(descriptor);
            if owner.is_null() || dacl.is_null() || EqualSid(owner, self.sid()) == 0 {
                return Err(invalid());
            }
            let mut control = 0;
            let mut revision = 0;
            checked(GetSecurityDescriptorControl(
                descriptor,
                &mut control,
                &mut revision,
            ))?;
            if protected && control & SE_DACL_PROTECTED == 0 {
                return Err(invalid());
            }
            let mut info = ACL_SIZE_INFORMATION::default();
            checked(GetAclInformation(
                dacl,
                (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            ))?;
            if info.AceCount != 1 {
                return Err(invalid());
            }
            let mut ace = null_mut();
            checked(GetAce(dacl, 0, &mut ace))?;
            let ace = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            if ace.Header.AceType != 0
                || ace.Mask != FILE_ALL_ACCESS
                || EqualSid((&ace.SidStart as *const u32).cast_mut().cast(), self.sid()) == 0
                || (directory && ace.Header.AceFlags & 3 != 3)
                || ace.Header.AceFlags & 8 != 0
            {
                return Err(invalid());
            }
            if !directory {
                let mut info = BY_HANDLE_FILE_INFORMATION::default();
                checked(GetFileInformationByHandle(file.as_raw_handle(), &mut info))?;
                if info.nNumberOfLinks != 1 {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
}

pub(super) fn runtime_name() -> io::Result<String> {
    Ok(format!(
        "scriptorium-dev-{}",
        User::current()?.sid_string()?.to_string_lossy()
    ))
}

fn open_directory(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub(super) fn private_dir(path: &Path) -> io::Result<()> {
    let user = User::current()?;
    let descriptor = user.descriptor(true)?;
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // Install the DACL in the same operation as directory creation.
    if let Err(error) = checked(unsafe { CreateDirectoryW(path_wide.as_ptr(), &attributes) })
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    user.verify(&open_directory(path)?, true, true)
}

pub(super) fn private_session(path: &Path) -> bool {
    open_directory(path)
        .and_then(|directory| User::current()?.verify(&directory, true, false))
        .is_ok()
}

pub(super) fn set_session_owner(path: &Path) -> io::Result<()> {
    let user = User::current()?;
    let directory = OpenOptions::new()
        .access_mode(WRITE_OWNER | READ_CONTROL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if directory.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("session directory is a reparse point"));
    }
    // An elevated process can have the administrators group as its default
    // owner. Set the individual user explicitly before storing private data.
    let code = unsafe {
        SetSecurityInfo(
            directory.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            user.sid(),
            null_mut(),
            null(),
            null(),
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    user.verify(&open_directory(path)?, true, false)
}

fn private_file(path: &Path, disposition: FILE_CREATION_DISPOSITION) -> io::Result<File> {
    let user = User::current()?;
    let descriptor = user.descriptor(false)?;
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // OPEN_ALWAYS applies this descriptor only when creating the file.
    let file = unsafe {
        let handle = CreateFileW(
            path_wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &attributes,
            disposition,
            FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_handle(handle)
    };
    user.verify(&file, false, true)?;
    Ok(file)
}

pub(super) fn lock_file(path: &Path, create: bool) -> io::Result<File> {
    private_file(path, if create { OPEN_ALWAYS } else { OPEN_EXISTING })
}

pub(super) fn private_launch(path: &Path) -> io::Result<File> {
    private_file(path, CREATE_NEW)
}
