use std::{
    ffi::c_void,
    fs,
    io::Error,
    os::windows::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};

use windows_sys::Win32::{
    Foundation::{GENERIC_ALL, GENERIC_WRITE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
        },
        CreateWellKnownSid, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetSecurityDescriptorDacl,
        GetTokenInformation, IsValidAcl, IsValidSid, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
        TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        DELETE, FILE_APPEND_DATA, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
        FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

use super::Result;

const MUTATING: u32 = GENERIC_WRITE
    | GENERIC_ALL
    | FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | FILE_WRITE_EA
    | FILE_WRITE_ATTRIBUTES
    | FILE_DELETE_CHILD
    | DELETE
    | WRITE_DAC
    | WRITE_OWNER;
const REPLACE_CHILD: u32 = FILE_DELETE_CHILD | GENERIC_ALL | WRITE_DAC | WRITE_OWNER;

struct Descriptor(*mut c_void);

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

fn last_error<T>() -> Result<T> {
    Err(Error::last_os_error().into())
}

pub(super) fn check_installation_directory(path: &Path) -> Result<()> {
    check(path, true, true, MUTATING)?;
    let parent = path
        .parent()
        .ok_or("The installation directory has no parent.")?;
    check(parent, true, false, REPLACE_CHILD)?;
    for ancestor in parent.ancestors().skip(1) {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("The installation directory has an unsafe ancestor.".into());
        }
    }
    Ok(())
}

pub(super) fn protected_file(path: &Path) -> Result<()> {
    check(path, false, true, MUTATING)
}

fn check(path: &Path, directory: bool, require_owner: bool, mask: u32) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err("An installation path is a reparse point or has an invalid file type.".into());
    }
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let token_storage = current_user()?;
    let mut owner = null_mut();
    let mut descriptor = Descriptor(null_mut());
    let mut dacl: *mut ACL = null_mut();
    let mut present = 0;
    let mut defaulted = 0;

    // Windows allocates the named security descriptor with LocalAlloc. The
    // ACL and owner pointers remain valid only while that descriptor lives.
    unsafe {
        let user = (*token_storage.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut system = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
        let mut admins = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
        let system_sid: PSID = system.as_mut_ptr().cast();
        let admin_sid: PSID = admins.as_mut_ptr().cast();
        let mut system_size = size_of_val(&system) as u32;
        let mut admin_size = size_of_val(&admins) as u32;
        if CreateWellKnownSid(WinLocalSystemSid, null_mut(), system_sid, &mut system_size) == 0
            || CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                null_mut(),
                admin_sid,
                &mut admin_size,
            ) == 0
        {
            return last_error();
        }
        let status = GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor.0,
        );
        if status != 0 {
            return Err(Error::from_raw_os_error(status as i32).into());
        }
        if owner.is_null()
            || IsValidSid(owner) == 0
            || (require_owner && EqualSid(owner, user) == 0)
            || (!require_owner && !trusted(owner, user, system_sid, admin_sid))
        {
            return Err("An installation path has an unsafe owner.".into());
        }
        if GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted) == 0
            || present == 0
            || dacl.is_null()
            || IsValidAcl(dacl) == 0
        {
            return Err("An installation path has a missing or null DACL.".into());
        }
        for index in 0..u32::from((*dacl).AceCount) {
            let mut raw = null_mut();
            if GetAce(dacl, index, &mut raw) == 0 || raw.is_null() {
                return Err("An installation ACL entry is unreadable.".into());
            }
            let header = &*raw.cast::<ACE_HEADER>();
            match header.AceType {
                1 => continue, // ACCESS_DENIED_ACE_TYPE
                0 if usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>() + 4 => {}
                _ => return Err("An installation ACL contains an unsupported entry.".into()),
            }
            let allow = &*raw.cast::<ACCESS_ALLOWED_ACE>();
            let sid = (&raw const allow.SidStart).cast_mut().cast();
            if IsValidSid(sid) == 0 {
                return Err("An installation ACL contains an invalid security identifier.".into());
            }
            if allow.Mask & mask != 0 && !trusted(sid, user, system_sid, admin_sid) {
                return Err(
                    "An installation ACL grants mutation rights to another account.".into(),
                );
            }
        }
    }
    Ok(())
}

unsafe fn trusted(sid: PSID, user: PSID, system: PSID, admins: PSID) -> bool {
    unsafe { EqualSid(sid, user) != 0 || EqualSid(sid, system) != 0 || EqualSid(sid, admins) != 0 }
}

fn current_user() -> Result<Vec<usize>> {
    let mut token = null_mut();
    let mut needed = 0;
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return last_error();
        }
        let _token = OwnedHandle::from_raw_handle(token);
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            return last_error();
        }
        let mut token_storage = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token,
            TokenUser,
            token_storage.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return last_error();
        }
        Ok(token_storage)
    }
}

pub(super) fn make_private(path: &Path) -> Result<()> {
    let user = current_user()?;
    let name: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut user_string = null_mut();
    unsafe {
        if ConvertSidToStringSidW(
            (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid,
            &mut user_string,
        ) == 0
        {
            return last_error();
        }
        let _sid = Descriptor(user_string.cast());
        let length = (0..)
            .take_while(|&index| *user_string.add(index) != 0)
            .count();
        let sid = String::from_utf16(std::slice::from_raw_parts(user_string, length))?;
        let sddl: Vec<_> = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{sid})")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut security = Descriptor(null_mut());
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut security.0,
            null_mut(),
        ) == 0
        {
            return last_error();
        }
        let mut acl = null_mut();
        let mut present = 0;
        let mut defaulted = 0;
        if GetSecurityDescriptorDacl(security.0, &mut present, &mut acl, &mut defaulted) == 0
            || present == 0
            || acl.is_null()
        {
            return last_error();
        }
        let mut existing = Descriptor(null_mut());
        let mut current_owner = null_mut();
        let status = GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut current_owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut existing.0,
        );
        if status != 0 {
            return Err(Error::from_raw_os_error(status as i32).into());
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let (owner_flag, owner) = if !current_owner.is_null() && EqualSid(current_owner, sid) != 0 {
            (0, null_mut())
        } else {
            (OWNER_SECURITY_INFORMATION, sid)
        };
        let status = SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            owner_flag | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            owner,
            null_mut(),
            acl,
            null_mut(),
        );
        if status != 0 {
            return Err(Error::from_raw_os_error(status as i32).into());
        }
    }
    Ok(())
}

pub(super) fn check_path_components(path: &Path) -> Result<()> {
    for component in path.ancestors() {
        if fs::symlink_metadata(component)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("The executable path contains a reparse point.".into());
        }
    }
    Ok(())
}
