//! OS operations shared by the daemon, clients and host.
use std::{fs, io, path::Path};

mod console_vt;
pub use console_vt::*;

pub fn lock_exclusive(file: &fs::File) -> io::Result<()> {
    file.lock()
}
pub fn try_lock_exclusive(file: &fs::File) -> io::Result<()> {
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
        fs::TryLockError::Error(e) => e,
    })
}
pub fn unlock(file: &fs::File) -> io::Result<()> {
    file.unlock()
}

pub fn private_options() -> fs::OpenOptions {
    #[allow(unused_mut)]
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

#[cfg(unix)]
pub fn set_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
pub fn secure_directory(path: &Path) -> io::Result<()> {
    set_mode(path, 0o700)
}

#[cfg(all(windows, test))]
pub(crate) use windows::current_user_sid;
#[cfg(all(windows, test))]
pub(crate) use windows::private_to_user;
#[cfg(windows)]
pub(crate) use windows::UserOnlyDescriptor;
#[cfg(windows)]
pub use windows::{
    grant_installer_access, owned_socket, process_alive, require_private_directory,
    secure_directory, set_mode, user_directory,
};
#[cfg(windows)]
mod windows {
    use super::*;
    use std::{
        os::windows::{ffi::OsStrExt, fs::MetadataExt},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::*,
        Security::{Authorization::*, *},
        System::Threading::*,
    };
    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    struct Local(*mut core::ffi::c_void);
    impl Drop for Local {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }
    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    /// A security descriptor that grants only the current user, protected
    /// from inherited entries. For named pipes a pmux server and its pane
    /// holders share. The descriptor lives as long as this value.
    pub(crate) struct UserOnlyDescriptor(Local);

    impl UserOnlyDescriptor {
        pub(crate) fn new() -> io::Result<Self> {
            let sid = user_sid()?;
            let sddl = wide(std::ffi::OsStr::new(&format!("D:P(A;;GA;;;{sid})")));
            let mut sd = ptr::null_mut();
            // SAFETY: `sddl` is NUL-terminated; on success `sd` is a
            // LocalAlloc'd descriptor that `Local` frees.
            if unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    ptr::null_mut(),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(Local(sd)))
        }

        /// Attributes that apply this descriptor and are not inherited.
        pub(crate) fn attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0 .0,
                bInheritHandle: 0,
            }
        }
    }

    /// The current user's SID as a string, for tests.
    #[cfg(test)]
    pub(crate) fn current_user_sid() -> io::Result<String> {
        user_sid()
    }

    fn user_sid() -> io::Result<String> {
        unsafe {
            let mut token = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let token = Handle(token);
            let mut len = 0;
            GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut len);
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            // Allocate pointer-aligned storage for TOKEN_USER and its trailing SID.
            let mut storage = vec![0usize; (len as usize).div_ceil(std::mem::size_of::<usize>())];
            if GetTokenInformation(
                token.0,
                TokenUser,
                storage.as_mut_ptr().cast(),
                len,
                &mut len,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let user = &*storage.as_ptr().cast::<TOKEN_USER>();
            let mut text = ptr::null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _guard = Local(text.cast());
            let mut n = 0;
            while *text.add(n) != 0 {
                n += 1;
            }
            Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
                text, n,
            )))
        }
    }
    #[cfg(test)]
    thread_local! {
        static SET_MODE_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    pub fn set_mode(path: &Path, _mode: u32) -> io::Result<()> {
        #[cfg(test)]
        SET_MODE_CALLS.with(|calls| calls.set(calls.get().saturating_add(1)));
        // Windows grants the current user full control and protects the DACL
        // from inherited access. The directory ACE stays inheritable so a
        // new child is private at creation. SetFileSecurity writes that
        // DACL onto this directory only. SetNamedSecurityInfo would walk
        // every existing child on the calling thread.
        let sid = user_sid()?;
        let directory = path.is_dir();
        let inherit = if directory { "OICI" } else { "" };
        let sddl = wide(std::ffi::OsStr::new(&format!(
            "D:P(A;{inherit};FA;;;{sid})"
        )));
        unsafe {
            let mut sd = ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let _guard = Local(sd);
            if directory {
                // BOOL: zero is failure. This does not propagate to children.
                if SetFileSecurityW(
                    wide(path.as_os_str()).as_ptr(),
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    sd,
                ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                return Ok(());
            }
            let mut present = 0;
            let mut defaulted = 0;
            let mut acl = ptr::null_mut();
            if GetSecurityDescriptorDacl(sd, &mut present, &mut acl, &mut defaulted) == 0
                || present == 0
            {
                return Err(io::Error::last_os_error());
            }
            // Owner and DACL in one call. An elevated token would otherwise
            // leave the new file owned by BUILTIN\Administrators, which
            // `owned_socket` refuses.
            let mut owner = ptr::null_mut();
            if ConvertStringSidToSidW(wide(std::ffi::OsStr::new(&sid)).as_ptr(), &mut owner) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _owner = Local(owner);
            let info = OWNER_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION;
            set_security(path, info, owner, acl)?;
        }
        Ok(())
    }
    /// Let Windows Installer replace a file the in-app updater published into
    /// the install directory. `set_mode` leaves a protected user-only DACL.
    /// The installer service cannot read that descriptor, so setup fails
    /// while getting file security. SYSTEM and Administrators are added
    /// without taking the file from the user. A reparse point is refused.
    pub fn grant_installer_access(path: &Path) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        let meta = fs::symlink_metadata(path)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "refusing to widen a reparse point",
            ));
        }
        if meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "installer access is for a published file",
            ));
        }
        let sid = user_sid()?;
        let sddl = wide(std::ffi::OsStr::new(&format!(
            "D:P(A;;FA;;;{sid})(A;;FA;;;SY)(A;;FA;;;BA)"
        )));
        unsafe {
            let mut sd = ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let _guard = Local(sd);
            if SetFileSecurityW(
                wide(path.as_os_str()).as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                sd,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
    fn set_security(
        path: &Path,
        info: u32,
        owner: *mut core::ffi::c_void,
        acl: *mut ACL,
    ) -> io::Result<()> {
        let apply = |owner| unsafe {
            SetNamedSecurityInfoW(
                wide(path.as_os_str()).as_ptr(),
                SE_FILE_OBJECT,
                info,
                owner,
                ptr::null_mut(),
                acl,
                ptr::null_mut(),
            )
        };
        let mut code = apply(owner);
        if (code == ERROR_INVALID_OWNER || code == ERROR_ACCESS_DENIED)
            && enable_restore_privilege()
        {
            code = apply(owner);
            disable_restore_privilege();
        }
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        Ok(())
    }
    fn enable_restore_privilege() -> bool {
        adjust_restore_privilege(SE_PRIVILEGE_ENABLED)
    }
    fn disable_restore_privilege() {
        let _ = adjust_restore_privilege(0);
    }
    fn adjust_restore_privilege(attributes: u32) -> bool {
        unsafe {
            let mut token = ptr::null_mut();
            if OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            ) == 0
            {
                return false;
            }
            let token = Handle(token);
            let mut luid = std::mem::zeroed();
            if LookupPrivilegeValueW(ptr::null(), SE_RESTORE_NAME, &mut luid) == 0 {
                return false;
            }
            let privileges = TOKEN_PRIVILEGES {
                PrivilegeCount: 1,
                Privileges: [LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: attributes,
                }],
            };
            let ok =
                AdjustTokenPrivileges(token.0, 0, &privileges, 0, ptr::null_mut(), ptr::null_mut());
            ok != 0 && GetLastError() != ERROR_NOT_ALL_ASSIGNED
        }
    }
    fn sid_eq(left: *mut core::ffi::c_void, text: &str) -> bool {
        if left.is_null() {
            return false;
        }
        unsafe {
            let mut right = ptr::null_mut();
            if ConvertStringSidToSidW(wide(std::ffi::OsStr::new(text)).as_ptr(), &mut right) == 0 {
                return false;
            }
            let _right = Local(right);
            EqualSid(left, right) != 0
        }
    }
    /// User-owned, or an elevated create whose owner is still
    /// BUILTIN\Administrators but whose DACL was already replaced with the
    /// private user ACL. Anything else stays foreign and is not unlinked.
    fn security_is_user_socket(
        owner: *mut core::ffi::c_void,
        dacl: *mut ACL,
        sd: *mut core::ffi::c_void,
    ) -> bool {
        let Ok(user) = user_sid() else {
            return false;
        };
        if sid_eq(owner, &user) {
            return true;
        }
        if !sid_eq(owner, "S-1-5-32-544") {
            return false;
        }
        use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
        unsafe {
            let mut control = 0;
            let mut revision = 0;
            if GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0
                || control & SE_DACL_PROTECTED == 0
                || dacl.is_null()
                || (*dacl).AceCount != 1
            {
                return false;
            }
            let mut ace = ptr::null_mut();
            if GetAce(dacl, 0, &mut ace) == 0 {
                return false;
            }
            let header = &*ace.cast::<ACE_HEADER>();
            if header.AceType != 0 || u32::from(header.AceFlags) & INHERITED_ACE != 0 {
                return false;
            }
            let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            if allowed.Mask != FILE_ALL_ACCESS {
                return false;
            }
            sid_eq((&allowed.SidStart as *const u32).cast_mut().cast(), &user)
        }
    }
    pub fn user_directory() -> io::Result<std::path::PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is unset"))?;
        let dir = std::path::PathBuf::from(base)
            .join("Prismattyc")
            .join("run");
        if !dir.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "LOCALAPPDATA must be absolute",
            ));
        }
        fs::create_dir_all(&dir)?;
        secure_directory(&dir)?;
        Ok(dir)
    }
    fn directory_security(path: &Path, require_private: bool) -> io::Result<()> {
        directory_security_claim(path, require_private, true)
    }
    fn directory_security_claim(
        path: &Path,
        require_private: bool,
        claim_admin_owner: bool,
    ) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        // Refuse redirects at every existing component before touching a DACL.
        for ancestor in path.ancestors() {
            if ancestor.as_os_str().is_empty() {
                continue;
            }
            if fs::symlink_metadata(ancestor)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "runtime directory contains a reparse point",
                ));
            }
        }
        if !path.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "runtime path is not a directory",
            ));
        }
        unsafe {
            let mut owner = ptr::null_mut();
            let mut acl = ptr::null_mut();
            let mut sd = ptr::null_mut();
            let code = GetNamedSecurityInfoW(
                wide(path.as_os_str()).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut acl,
                ptr::null_mut(),
                &mut sd,
            );
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            let _guard = Local(sd);
            let sid = user_sid()?;
            let mut expected = ptr::null_mut();
            if ConvertStringSidToSidW(wide(std::ffi::OsStr::new(&sid)).as_ptr(), &mut expected) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let _sid = Local(expected);
            if owner.is_null() || EqualSid(owner, expected) == 0 {
                // An elevated creator owns new directories as Administrators.
                // Take the owner back before the private DACL is applied.
                if !claim_admin_owner || !sid_eq(owner, "S-1-5-32-544") {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "runtime directory belongs to another user",
                    ));
                }
                drop(_guard);
                set_security(path, OWNER_SECURITY_INFORMATION, expected, ptr::null_mut())?;
                return directory_security_claim(path, require_private, false);
            }
            if !require_private {
                return Ok(());
            }
            // Exactly one inheritable owner ACE: socket files are private from
            // creation, including the interval before their explicit DACL is set.
            if acl.is_null() || (*acl).AceCount != 1 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "socket parent requires a private inheritable user DACL",
                ));
            }
            let mut ace = ptr::null_mut();
            if GetAce(acl, 0, &mut ace) == 0 {
                return Err(io::Error::last_os_error());
            }
            let header = &*ace.cast::<ACE_HEADER>();
            if header.AceType != 0 /* ACCESS_ALLOWED_ACE_TYPE */ || u32::from(header.AceFlags) & (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) != (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE)
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "socket parent requires an inheritable user allow ACE",
                ));
            }
            let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            if EqualSid(
                (&allowed.SidStart as *const u32).cast_mut().cast(),
                expected,
            ) == 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "socket parent permits another user",
                ));
            }
        }
        Ok(())
    }
    /// Only apply a private DACL to an owned application directory, never a redirect.
    ///
    /// The first call writes the DACL with `SetFileSecurity`, which does not
    /// walk existing children. A second call is a lookup. Repeating
    /// `SetNamedSecurityInfo` on an inheritable DACL propagates it through
    /// the whole tree on the calling thread.
    pub fn secure_directory(path: &Path) -> io::Result<()> {
        if require_private_directory(path).is_ok() {
            return Ok(());
        }
        directory_security(path, false)?;
        set_mode(path, 0o700)?;
        require_private_directory(path)
    }
    pub fn require_private_directory(path: &Path) -> io::Result<()> {
        directory_security(path, true)
    }
    pub fn owned_socket(path: &Path) -> bool {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        // AF_UNIX endpoints are IO_REPARSE_TAG_AF_UNIX, not ordinary files.
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::*;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            return false;
        }
        let Ok(file) = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
        else {
            return false;
        };
        unsafe {
            let mut info: FILE_ATTRIBUTE_TAG_INFO = std::mem::zeroed();
            if GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileAttributeTagInfo,
                (&mut info as *mut FILE_ATTRIBUTE_TAG_INFO).cast(),
                std::mem::size_of_val(&info) as u32,
            ) == 0
                || info.ReparseTag != 0x80000023
            {
                return false;
            }
            let mut owner = ptr::null_mut();
            let mut dacl = ptr::null_mut();
            let mut sd = ptr::null_mut();
            let code = GetNamedSecurityInfoW(
                wide(path.as_os_str()).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut sd,
            );
            if code != 0 {
                return false;
            }
            let _guard = Local(sd);
            security_is_user_socket(owner, dacl, sd)
        }
    }
    pub fn process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let process = Handle(process);
            let mut exit = 0;
            GetExitCodeProcess(process.0, &mut exit) != 0 && exit == STILL_ACTIVE as u32
        }
    }

    #[cfg(test)]
    pub(crate) fn owner_text(path: &Path) -> io::Result<String> {
        unsafe {
            let mut owner = ptr::null_mut();
            let mut sd = ptr::null_mut();
            let code = GetNamedSecurityInfoW(
                wide(path.as_os_str()).as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut sd,
            );
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            let _guard = Local(sd);
            let mut text = ptr::null_mut();
            if ConvertSidToStringSidW(owner, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let _text = Local(text.cast());
            let mut n = 0;
            while *text.add(n) != 0 {
                n += 1;
            }
            Ok(String::from_utf16_lossy(std::slice::from_raw_parts(
                text, n,
            )))
        }
    }

    #[cfg(test)]
    pub(crate) fn file_dacl_is_private_user(path: &Path) -> bool {
        unsafe {
            let mut dacl = ptr::null_mut();
            let mut sd = ptr::null_mut();
            let code = GetNamedSecurityInfoW(
                wide(path.as_os_str()).as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut sd,
            );
            if code != 0 {
                return false;
            }
            let _guard = Local(sd);
            let mut control = 0;
            let mut revision = 0;
            if GetSecurityDescriptorControl(sd, &mut control, &mut revision) == 0
                || control & SE_DACL_PROTECTED == 0
                || dacl.is_null()
                || (*dacl).AceCount != 1
            {
                return false;
            }
            let mut ace = ptr::null_mut();
            if GetAce(dacl, 0, &mut ace) == 0 {
                return false;
            }
            let header = &*ace.cast::<ACE_HEADER>();
            if header.AceType != 0 || u32::from(header.AceFlags) & INHERITED_ACE != 0 {
                return false;
            }
            let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;
            allowed.Mask == FILE_ALL_ACCESS
                && sid_eq(
                    (&allowed.SidStart as *const u32).cast_mut().cast(),
                    &user_sid().unwrap(),
                )
        }
    }

    #[cfg(test)]
    pub(crate) fn file_dacl_has_sid(path: &Path, sid: &str) -> bool {
        unsafe {
            let mut dacl = ptr::null_mut();
            let mut sd = ptr::null_mut();
            let code = GetNamedSecurityInfoW(
                wide(path.as_os_str()).as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut sd,
            );
            if code != 0 || dacl.is_null() {
                return false;
            }
            let _guard = Local(sd);
            for index in 0..u32::from((*dacl).AceCount) {
                let mut ace = ptr::null_mut();
                if GetAce(dacl, index, &mut ace) == 0 {
                    return false;
                }
                let header = &*ace.cast::<ACE_HEADER>();
                if header.AceType != 0 {
                    continue;
                }
                let allowed = &*ace.cast::<ACCESS_ALLOWED_ACE>();
                if sid_eq((&allowed.SidStart as *const u32).cast_mut().cast(), sid) {
                    return true;
                }
            }
            false
        }
    }

    /// The Windows counterpart of mode 0o600: owned by the current user, with
    /// a protected DACL whose only entry gives that user full access.
    #[cfg(test)]
    pub(crate) fn private_to_user(path: &Path) -> bool {
        owner_text(path).ok() == user_sid().ok() && file_dacl_is_private_user(path)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::ptr;

        #[test]
        fn second_secure_directory_does_not_rewrite_the_dacl() {
            let dir =
                std::env::temp_dir().join(format!("prismattyc-secure-{}", std::process::id()));
            let _cleanup = RemoveDir(&dir);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            SET_MODE_CALLS.with(|calls| calls.set(0));
            secure_directory(&dir).unwrap();
            let once = SET_MODE_CALLS.with(|calls| calls.get());
            assert_eq!(once, 1, "a new directory is secured once");
            fs::write(dir.join("child.txt"), b"pane").unwrap();
            secure_directory(&dir).unwrap();
            assert_eq!(
                SET_MODE_CALLS.with(|calls| calls.get()),
                once,
                "an already-private directory must not propagate a new DACL"
            );
        }

        #[test]
        fn administrators_owned_private_socket_counts_as_the_user() {
            let user = user_sid().unwrap();
            assert!(
                accepts_sddl(&format!("O:{user}D:(A;;GA;;;WD)")),
                "a user-owned socket stays usable"
            );
            assert!(
                accepts_sddl(&format!("O:BAD:P(A;;FA;;;{user})")),
                "an elevated install's private socket must not stay foreign"
            );
            assert!(
                !accepts_sddl("O:BAD:P(A;;FA;;;BA)"),
                "an Administrators ACL is foreign"
            );
            assert!(
                !accepts_sddl(&format!("O:BAD:(A;;FA;;;{user})")),
                "an unprotected Administrators-owned DACL is foreign"
            );
            assert!(
                !accepts_sddl(&format!("O:SYD:P(A;;FA;;;{user})")),
                "a system-owned socket is foreign"
            );
        }

        #[test]
        fn set_mode_assigns_the_user_owner_and_private_dacl() {
            let dir = std::env::temp_dir().join(format!("prismattyc-owner-{}", std::process::id()));
            let _cleanup = RemoveDir(&dir);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join("endpoint");
            fs::write(&file, b"x").unwrap();
            set_mode(&file, 0o600).unwrap();
            let user = user_sid().unwrap();
            assert_eq!(owner_text(&file).unwrap(), user);
            assert!(
                file_dacl_is_private_user(&file),
                "set_mode must leave one protected user ACE"
            );
        }

        #[test]
        fn grant_installer_access_keeps_the_user_and_adds_system() {
            let dir = std::env::temp_dir()
                .join(format!("prismattyc-installer-acl-{}", std::process::id()));
            let _cleanup = RemoveDir(&dir);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let file = dir.join("pmux-activity-monitor.exe");
            fs::write(&file, b"x").unwrap();
            set_mode(&file, 0o755).unwrap();
            assert!(
                file_dacl_is_private_user(&file),
                "the updater-shaped file starts user-only"
            );
            grant_installer_access(&file).unwrap();
            assert!(
                !file_dacl_is_private_user(&file),
                "a user-only file is still unreadable by setup"
            );
            let user = user_sid().unwrap();
            assert!(file_dacl_has_sid(&file, &user), "the user lost access");
            assert!(
                file_dacl_has_sid(&file, "S-1-5-18"),
                "SYSTEM cannot read it"
            );
            assert!(
                file_dacl_has_sid(&file, "S-1-5-32-544"),
                "Administrators cannot read it"
            );
        }

        #[test]
        #[ignore = "planting an Administrators owner needs an elevated token"]
        fn secure_directory_claims_an_administrators_owner() {
            let dir = std::env::temp_dir().join(format!("prismattyc-claim-{}", std::process::id()));
            let _cleanup = RemoveDir(&dir);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let mut admins = ptr::null_mut();
            unsafe {
                if ConvertStringSidToSidW(
                    wide(std::ffi::OsStr::new("S-1-5-32-544")).as_ptr(),
                    &mut admins,
                ) == 0
                {
                    panic!("Administrators SID");
                }
            }
            let _admins = Local(admins);
            set_security(&dir, OWNER_SECURITY_INFORMATION, admins, ptr::null_mut())
                .expect("an elevated token can assign the Administrators owner");
            secure_directory(&dir).unwrap();
            assert_eq!(owner_text(&dir).unwrap(), user_sid().unwrap());
            require_private_directory(&dir).unwrap();
        }

        fn accepts_sddl(sddl: &str) -> bool {
            unsafe {
                let mut sd = ptr::null_mut();
                if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    wide(std::ffi::OsStr::new(sddl)).as_ptr(),
                    SDDL_REVISION_1,
                    &mut sd,
                    ptr::null_mut(),
                ) == 0
                {
                    return false;
                }
                let _guard = Local(sd);
                let mut owner = ptr::null_mut();
                let mut owner_defaulted = 0;
                if GetSecurityDescriptorOwner(sd, &mut owner, &mut owner_defaulted) == 0 {
                    return false;
                }
                let mut present = 0;
                let mut dacl = ptr::null_mut();
                let mut dacl_defaulted = 0;
                if GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut dacl_defaulted) == 0
                {
                    return false;
                }
                security_is_user_socket(
                    owner,
                    if present == 0 { ptr::null_mut() } else { dacl },
                    sd,
                )
            }
        }

        struct RemoveDir<'a>(&'a Path);
        impl Drop for RemoveDir<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(self.0);
            }
        }
    }
}

#[cfg(unix)]
pub use rustix::process::Signal;
#[cfg(windows)]
#[derive(Clone, Copy)]
pub enum Signal {
    TERM,
    KILL,
}
#[cfg(windows)]
pub fn terminate_process(pid: u32) -> io::Result<()> {
    use windows_sys::Win32::{Foundation::*, System::Threading::*};
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = TerminateProcess(handle, 1);
        let error = io::Error::last_os_error();
        CloseHandle(handle);
        if result == 0 {
            Err(error)
        } else {
            Ok(())
        }
    }
}
/// `CREATE_NO_WINDOW`. A GUI parent that starts a console child without this
/// flag gets a new console window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Flags for a short-lived helper. `CommandExt::creation_flags` replaces the
/// whole mask, and Windows ignores `CREATE_NO_WINDOW` when it is combined
/// with `DETACHED_PROCESS`, so this must not be applied to [`spawn_detached`].
pub fn helper_creation_flags() -> u32 {
    CREATE_NO_WINDOW
}

/// `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP`.
pub fn detach_creation_flags() -> u32 {
    0x0000_0008 | 0x0000_0200
}

/// Start `program` without allocating a console window on Windows.
pub fn hidden_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    hide_console(&mut command);
    command
}

/// Capture output without allocating a console window on Windows.
pub fn hidden_capture_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = prismattyc_process::capture_command(program);
    hide_console(&mut command);
    command
}

/// Hide a console child's window. No effect on Unix. Do not call this on a
/// command that then goes through [`detach_command`]: the later call replaces
/// these flags.
pub fn hide_console(command: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(helper_creation_flags());
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

/// Color follows stdout. Enabling stderr must not make a rejected stdout
/// look ready.
pub fn stdout_vt_ready(stdout_accepted: bool, _stderr_accepted: bool) -> bool {
    stdout_accepted
}

pub fn detach_command(command: &mut std::process::Command) {
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            rustix::process::setsid().map_err(io::Error::from)?;
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(detach_creation_flags());
    }
}

/// Stop this process's standard handles from passing to children unasked.
///
/// A Windows child inherits every inheritable handle its parent holds, not
/// only the three it is given. A command whose output a caller reads through
/// a pipe would then pass that pipe on to anything it starts, and a daemon
/// started that way keeps the caller waiting for the end of output until the
/// daemon exits. A child that asks to inherit a standard handle still gets
/// it: the standard library duplicates the handle for that child. Elsewhere
/// this does nothing; Unix descriptors above 2 are closed on exec already.
pub fn keep_std_handles_private() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            SetHandleInformation, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::System::Console::{
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: GetStdHandle has no preconditions; SetHandleInformation
            // only changes flags on a valid handle this process owns.
            unsafe {
                let handle = GetStdHandle(id);
                if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                    SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
                }
            }
        }
    }
}

/// Detach `command` and spawn it without inheriting the caller's stdio pipes.
///
/// On Windows, `Command` sets `bInheritHandles`, so a detached `pmuxd` keeps
/// every inheritable handle, including a captured stdout pipe. The parent
/// then waits forever. The log handles assigned as the child's own stdio stay
/// inheritable. A standard handle that is already inheritable is marked
/// non-inheritable for this spawn, then put back. A handle that was already
/// non-inheritable is left unchanged.
pub fn spawn_detached(command: &mut std::process::Command) -> io::Result<std::process::Child> {
    detach_command(command);
    #[cfg(windows)]
    {
        spawn_without_parent_stdio(command)
    }
    #[cfg(not(windows))]
    {
        prismattyc_process::spawn(command)
    }
}

/// Start `command` without handing it this process's own standard handles.
/// A Windows child otherwise inherits every inheritable handle, so a
/// long-lived child would keep this process's log file open after it exits.
#[cfg(windows)]
pub(crate) fn spawn_without_parent_stdio(
    command: &mut std::process::Command,
) -> io::Result<std::process::Child> {
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    // Overlapping spawns would restore the inherit bit before the other spawn.
    static SPAWN_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SPAWN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    unsafe fn standard_handle(id: u32) -> HANDLE {
        let handle = GetStdHandle(id);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            std::ptr::null_mut()
        } else {
            handle
        }
    }

    struct RestoreInherit {
        handles: [HANDLE; 3],
        original: [u32; 3],
        restore: [bool; 3],
    }
    impl Drop for RestoreInherit {
        fn drop(&mut self) {
            for (index, handle) in self.handles.iter().copied().enumerate() {
                if self.restore[index] {
                    unsafe {
                        SetHandleInformation(handle, HANDLE_FLAG_INHERIT, self.original[index]);
                    }
                }
            }
        }
    }

    unsafe {
        let handles = [
            standard_handle(STD_INPUT_HANDLE),
            standard_handle(STD_OUTPUT_HANDLE),
            standard_handle(STD_ERROR_HANDLE),
        ];
        let mut restore = RestoreInherit {
            handles,
            original: [0; 3],
            restore: [false; 3],
        };
        for (index, handle) in handles.iter().copied().enumerate() {
            if handle.is_null() {
                continue;
            }
            let mut flags = 0u32;
            if GetHandleInformation(handle, &mut flags) == 0 {
                continue;
            }
            let inherit = flags & HANDLE_FLAG_INHERIT;
            restore.original[index] = inherit;
            // Already private. Setting the bit on the way out would publish it.
            if inherit == 0 {
                continue;
            }
            if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) != 0 {
                restore.restore[index] = true;
            }
        }
        let child = prismattyc_process::spawn(command);
        drop(restore);
        child
    }
}

pub fn socket_identity(path: &Path) -> io::Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::metadata(path)?;
        Ok(format!(
            "{}:{}:{}:{}",
            m.dev(),
            m.ino(),
            m.ctime(),
            m.ctime_nsec()
        ))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::*;
        let file = fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            if GetFileInformationByHandle(file.as_raw_handle(), &mut info) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(format!(
                "{}:{}:{}:{}:{}",
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
                info.ftCreationTime.dwHighDateTime,
                info.ftCreationTime.dwLowDateTime
            ))
        }
    }
}

pub fn home_dir() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME").or({
        #[cfg(windows)]
        {
            std::env::var_os("USERPROFILE")
        }
        #[cfg(not(windows))]
        {
            None
        }
    })
}
/// Where a daemon's first pane starts. A daemon started in the folder that
/// holds its executable, or in the install folder above it, starts the pane in
/// `home`: the installer and the app start it there, and a shell left in that
/// folder keeps it in use.
pub fn first_pane_dir(
    launch: std::path::PathBuf,
    executable: &Path,
    home: Option<std::path::PathBuf>,
) -> std::path::PathBuf {
    let bin = executable.parent();
    let in_install = [bin, bin.and_then(Path::parent)]
        .into_iter()
        .flatten()
        .any(|dir| same_directory(dir, &launch));
    match home {
        Some(home) if in_install => home,
        _ => launch,
    }
}

fn same_directory(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (fs::canonicalize(left), fs::canonicalize(right)),
            (Ok(left), Ok(right)) if left == right
        )
}

pub fn config_home() -> Option<std::ffi::OsString> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .or({
            #[cfg(windows)]
            {
                std::env::var_os("APPDATA")
            }
            #[cfg(not(windows))]
            {
                None
            }
        })
}
pub fn data_home() -> Option<std::ffi::OsString> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .or({
            #[cfg(windows)]
            {
                std::env::var_os("LOCALAPPDATA")
            }
            #[cfg(not(windows))]
            {
                None
            }
        })
}
pub fn executable_name(name: &str) -> String {
    if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.into()
    }
}
/// This machine's host name, if the platform reports one.
pub fn host_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer is writable for its whole length.
        let rc = unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) };
        if rc != 0 {
            return None;
        }
        let end = buffer
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(buffer.len());
        std::str::from_utf8(&buffer[..end])
            .ok()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    }
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME")
            .ok()
            .filter(|name| !name.is_empty())
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

pub fn default_shell() -> String {
    let configured = configured_shell();
    #[cfg(windows)]
    {
        let comspec = std::env::var("COMSPEC").ok();
        choose_windows_shell(configured.as_deref(), comspec.as_deref())
    }
    #[cfg(not(windows))]
    {
        configured.unwrap_or_else(|| std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()))
    }
}

pub fn configured_shell() -> Option<String> {
    let section = crate::config::load_mux_section(&crate::config::prism_config_path()).ok()?;
    section.shell.and_then(|value| {
        let trimmed = value.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    })
}

/// Explicit configuration overrides COMSPEC; an unset setting preserves Windows defaults.
pub(crate) fn choose_windows_shell(configured: Option<&str>, comspec: Option<&str>) -> String {
    configured
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            comspec
                .filter(|value| !value.trim().is_empty())
                .unwrap_or("cmd.exe")
        })
        .to_string()
}

pub fn default_shell_command() -> Vec<String> {
    let mut command = vec![default_shell()];
    if cfg!(unix) {
        command.push("-l".into());
    }
    command
}

/// The program a new pane starts, and the place that choice came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneShell {
    pub program: String,
    pub source: &'static str,
}

/// Report the program `default_shell` would start. A non-empty `[mux] shell`
/// wins. Otherwise `windows` selects COMSPEC, or SHELL. Blank values use the
/// built-in default.
pub fn describe_pane_shell(
    windows: bool,
    configured: Option<&str>,
    comspec: Option<&str>,
    shell: Option<&str>,
) -> PaneShell {
    fn filled(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|text| !text.is_empty())
    }
    if let Some(program) = filled(configured) {
        return PaneShell {
            program: program.to_string(),
            source: "config",
        };
    }
    if windows {
        let source = if filled(comspec).is_some() {
            "COMSPEC"
        } else {
            "default"
        };
        return PaneShell {
            program: choose_windows_shell(None, comspec),
            source,
        };
    }
    match filled(shell) {
        Some(program) => PaneShell {
            program: program.to_string(),
            source: "SHELL",
        },
        None => PaneShell {
            program: "/bin/sh".to_string(),
            source: "default",
        },
    }
}

/// Doctor text for the pane shell. The hint names the opt-in config and a
/// one-pane command.
pub fn format_pane_shell_report(shell: &PaneShell, windows: bool) -> String {
    let hint = if windows {
        "hint: [mux] shell = \"powershell.exe\", or pmux new NAME -- powershell.exe"
    } else {
        "hint: [mux] shell = \"/bin/sh\", or pmux new NAME -- /bin/sh"
    };
    format!(
        "pane shell: {} (from {})\n{hint}\n",
        shell.program, shell.source
    )
}

/// A private job holding a probe and its descendants. Made by
/// [`spawn_probe`], its drop terminates them all; made by [`spawn_in_job`]
/// without kill-on-close, only [`ProbeJob::terminate`] does.
#[cfg(windows)]
pub struct ProbeJob(windows_sys::Win32::Foundation::HANDLE);
#[cfg(windows)]
impl ProbeJob {
    /// End every process still in the job.
    pub fn terminate(&self) {
        // SAFETY: the handle is this job's, open until drop.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
    }
}
#[cfg(windows)]
impl Drop for ProbeJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}
#[cfg(windows)]
pub fn spawn_probe(
    command: &mut std::process::Command,
) -> io::Result<(std::process::Child, ProbeJob)> {
    spawn_in_job(
        command,
        windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    )
}

/// Start `command` suspended in a new private job with `limit_flags`, then
/// let it run, so everything it starts is in the job from its first
/// instruction.
#[cfg(windows)]
pub fn spawn_in_job(
    command: &mut std::process::Command,
    limit_flags: u32,
) -> io::Result<(std::process::Child, ProbeJob)> {
    use std::os::windows::{io::AsRawHandle, process::CommandExt};
    use windows_sys::Win32::{
        Foundation::*,
        System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
    };
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = ProbeJob(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = limit_flags;
        if SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        command.creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW);
        let mut child = prismattyc_process::spawn(command)?;
        if AssignProcessToJobObject(job.0, child.as_raw_handle()) == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            let error = io::Error::last_os_error();
            job.terminate();
            return Err(error);
        }
        let mut entry: THREADENTRY32 = std::mem::zeroed();
        entry.dwSize = std::mem::size_of_val(&entry) as u32;
        let mut resumed = false;
        if Thread32First(snapshot, &mut entry) != 0 {
            loop {
                if entry.th32OwnerProcessID == child.id() {
                    let handle = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if !handle.is_null() {
                        resumed = ResumeThread(handle) != u32::MAX;
                        CloseHandle(handle);
                    }
                    break;
                }
                if Thread32Next(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snapshot);
        if !resumed {
            job.terminate();
            return Err(io::Error::other("could not resume version probe"));
        }
        Ok((child, job))
    }
}

/// Flush a regular file using the access rights required by the platform.
pub fn sync_file(path: &Path) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.write(true);
    options.open(path)?.sync_all()
}

/// Directory fsync is available on Unix. Windows replacements use write-through.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(path)?.sync_all()
    }
    #[cfg(windows)]
    {
        let _ = path;
        Ok(())
    }
}

pub fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::rename(source, destination)
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::*;
        let wide = |p: &Path| {
            p.as_os_str()
                .encode_wide()
                .chain(Some(0))
                .collect::<Vec<_>>()
        };
        let result = unsafe {
            MoveFileExW(
                wide(source).as_ptr(),
                wide(destination).as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod pane_shell_tests {
    use super::{describe_pane_shell, format_pane_shell_report};

    #[test]
    fn windows_shell_reports_comspec_or_the_default() {
        let from_env = describe_pane_shell(true, None, Some(r"C:\Windows\System32\cmd.exe"), None);
        assert_eq!(from_env.program, r"C:\Windows\System32\cmd.exe");
        assert_eq!(from_env.source, "COMSPEC");
        assert_eq!(
            format_pane_shell_report(&from_env, true),
            "pane shell: C:\\Windows\\System32\\cmd.exe (from COMSPEC)\nhint: [mux] shell = \"powershell.exe\", or pmux new NAME -- powershell.exe\n"
        );
        let configured = describe_pane_shell(true, Some(" powershell.exe "), Some("cmd.exe"), None);
        assert_eq!(configured.program, "powershell.exe");
        assert_eq!(configured.source, "config");
        let blank = describe_pane_shell(true, Some("  "), Some("  "), Some("/bin/zsh"));
        assert_eq!(blank.program, "cmd.exe");
        assert_eq!(blank.source, "default");
        assert_eq!(
            format_pane_shell_report(&blank, true),
            "pane shell: cmd.exe (from default)\nhint: [mux] shell = \"powershell.exe\", or pmux new NAME -- powershell.exe\n"
        );
    }

    #[test]
    fn unix_shell_reports_shell_or_the_default() {
        let from_env = describe_pane_shell(false, None, Some("cmd.exe"), Some(" /bin/zsh "));
        assert_eq!(from_env.program, "/bin/zsh");
        assert_eq!(from_env.source, "SHELL");
        assert_eq!(
            format_pane_shell_report(&from_env, false),
            "pane shell: /bin/zsh (from SHELL)\nhint: [mux] shell = \"/bin/sh\", or pmux new NAME -- /bin/sh\n"
        );
        let configured = describe_pane_shell(false, Some(" /bin/bash "), None, Some("/bin/zsh"));
        assert_eq!(configured.program, "/bin/bash");
        assert_eq!(configured.source, "config");
        let missing = describe_pane_shell(false, None, None, None);
        assert_eq!(missing.program, "/bin/sh");
        assert_eq!(missing.source, "default");
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::process::Command;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        GetHandleInformation, SetHandleInformation, HANDLE, HANDLE_FLAG_INHERIT,
    };
    use windows_sys::Win32::System::Console::{GetStdHandle, SetStdHandle, STD_OUTPUT_HANDLE};

    struct RestoreStdout(HANDLE);
    impl Drop for RestoreStdout {
        fn drop(&mut self) {
            unsafe {
                SetStdHandle(STD_OUTPUT_HANDLE, self.0);
            }
        }
    }

    struct KillChild(std::process::Child);
    impl Drop for KillChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn detached_spawn_closes_the_caller_stdout_pipe() {
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        let write_handle = writer.as_raw_handle() as HANDLE;
        assert_ne!(
            unsafe { SetHandleInformation(write_handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) },
            0,
            "make the test pipe inheritable"
        );
        let mut flags = 0u32;
        assert_ne!(
            unsafe { GetHandleInformation(write_handle, &mut flags) },
            0,
            "pipe handle flags"
        );
        assert_ne!(
            flags & HANDLE_FLAG_INHERIT,
            0,
            "the test pipe must start inheritable"
        );
        let previous = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        assert_ne!(
            unsafe { SetStdHandle(STD_OUTPUT_HANDLE, write_handle) },
            0,
            "install test stdout"
        );
        let child = {
            let _restore_stdout = RestoreStdout(previous);
            let mut command = Command::new(format!(
                r"{}\System32\ping.exe",
                std::env::var("SystemRoot").expect("SystemRoot")
            ));
            command
                .args(["-n", "30", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            KillChild(super::spawn_detached(&mut command).expect("spawn ping"))
        };
        let mut flags_after = 0u32;
        assert_ne!(
            unsafe { GetHandleInformation(write_handle, &mut flags_after) },
            0
        );
        assert_ne!(
            flags_after & HANDLE_FLAG_INHERIT,
            0,
            "parent stdout inherit bit was not restored"
        );
        drop(writer);
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 1];
            let _ = sent.send(reader.read(&mut buffer));
        });
        match received.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(0)) => {}
            Ok(other) => panic!("caller stdout pipe returned {other:?}, expected EOF"),
            Err(_) => panic!("detached child kept the caller stdout pipe open"),
        }
        drop(child);
    }

    #[test]
    fn detached_spawn_keeps_a_non_inheritable_stdout_private() {
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        let write_handle = writer.as_raw_handle() as HANDLE;
        assert_ne!(
            unsafe { SetHandleInformation(write_handle, HANDLE_FLAG_INHERIT, 0) },
            0,
            "clear inherit"
        );
        let mut flags = 0u32;
        assert_ne!(
            unsafe { GetHandleInformation(write_handle, &mut flags) },
            0,
            "pipe handle flags"
        );
        assert_eq!(
            flags & HANDLE_FLAG_INHERIT,
            0,
            "the test pipe must start non-inheritable"
        );
        let previous = unsafe { GetStdHandle(STD_OUTPUT_HANDLE) };
        assert_ne!(
            unsafe { SetStdHandle(STD_OUTPUT_HANDLE, write_handle) },
            0,
            "install test stdout"
        );
        let child = {
            let _restore_stdout = RestoreStdout(previous);
            let mut command = Command::new(format!(
                r"{}\System32\ping.exe",
                std::env::var("SystemRoot").expect("SystemRoot")
            ));
            command
                .args(["-n", "30", "127.0.0.1"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            KillChild(super::spawn_detached(&mut command).expect("spawn ping"))
        };
        let mut flags_after = 0u32;
        assert_ne!(
            unsafe { GetHandleInformation(write_handle, &mut flags_after) },
            0
        );
        assert_eq!(
            flags_after & HANDLE_FLAG_INHERIT,
            0,
            "spawn made a private stdout handle inheritable"
        );
        drop(writer);
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 1];
            let _ = sent.send(reader.read(&mut buffer));
        });
        match received.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(0)) => {}
            Ok(other) => panic!("caller stdout pipe returned {other:?}, expected EOF"),
            Err(_) => panic!("detached child kept the caller stdout pipe open"),
        }
        drop(child);
    }
}

#[cfg(test)]
mod console_flags {
    #[test]
    fn helper_hides_the_console_and_detach_stays_a_separate_mask() {
        assert_eq!(super::helper_creation_flags(), 0x0800_0000);
        assert_eq!(super::detach_creation_flags(), 0x0000_0008 | 0x0000_0200);
        assert_eq!(
            super::helper_creation_flags() & super::detach_creation_flags(),
            0
        );
    }

    #[test]
    fn stdout_vt_ready_ignores_a_stderr_that_accepted_vt() {
        assert!(!super::stdout_vt_ready(false, true));
        assert!(super::stdout_vt_ready(true, false));
        assert!(!super::stdout_vt_ready(false, false));
        assert!(super::stdout_vt_ready(true, true));
    }

    #[test]
    fn console_vt_flags_match_the_win32_values() {
        assert_eq!(super::console_vt_output_flags(), 0x0004);
        assert_eq!(super::console_vt_raw_output_flags(), 0x0004 | 0x0008);
        assert_eq!(super::console_vt_input_flags(), 0x0200);
        assert_ne!(
            super::console_vt_output_flags(),
            super::console_vt_input_flags()
        );
        assert_eq!(super::cli_console_output_mode(0), 0x0004);
        assert_eq!(super::cli_console_output_mode(0x0004 | 0x0008), 0x0004);
        assert_eq!(
            super::cli_console_output_mode(0x0001 | 0x0002 | 0x0008),
            0x0001 | 0x0002 | 0x0004
        );
        assert_eq!(
            super::raw_console_output_mode(0x0001),
            0x0001 | 0x0004 | 0x0008
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_terminals_already_accept_vt() {
        assert!(super::enter_console_vt().stdout_ready());
    }

    #[cfg(windows)]
    #[test]
    fn vt_flags_match_the_sdk() {
        use windows_sys::Win32::System::Console::{
            DISABLE_NEWLINE_AUTO_RETURN, ENABLE_VIRTUAL_TERMINAL_INPUT,
            ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        };
        assert_eq!(
            super::console_vt_output_flags(),
            ENABLE_VIRTUAL_TERMINAL_PROCESSING
        );
        assert_eq!(
            super::console_vt_raw_output_flags(),
            ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN
        );
        assert_eq!(
            super::cli_console_output_mode(DISABLE_NEWLINE_AUTO_RETURN),
            ENABLE_VIRTUAL_TERMINAL_PROCESSING
        );
        assert_eq!(
            super::console_vt_input_flags(),
            ENABLE_VIRTUAL_TERMINAL_INPUT
        );
    }

    #[test]
    fn windows_shell_is_opt_in_and_preserves_comspec() {
        for configured in [None, Some(""), Some("  ")] {
            assert_eq!(
                super::choose_windows_shell(configured, Some(r"C:\Windows\System32\cmd.exe")),
                r"C:\Windows\System32\cmd.exe"
            );
            assert_eq!(
                super::choose_windows_shell(configured, Some(r"D:\tools\custom-shell.exe")),
                r"D:\tools\custom-shell.exe"
            );
            assert_eq!(super::choose_windows_shell(configured, None), "cmd.exe");
        }
        assert_eq!(
            super::choose_windows_shell(Some(" pwsh.exe "), Some("cmd.exe")),
            "pwsh.exe"
        );
        assert_eq!(
            super::choose_windows_shell(Some("powershell.exe"), None),
            "powershell.exe"
        );
        assert_eq!(super::choose_windows_shell(None, Some("")), "cmd.exe");
        assert_eq!(super::choose_windows_shell(None, Some("  ")), "cmd.exe");
    }
}

#[cfg(test)]
mod first_pane_dir_tests {
    use super::first_pane_dir;
    use std::path::PathBuf;

    /// A fresh install layout: `<root>/Prismattyc/bin/pmuxd`, a home folder
    /// and a project folder, all real directories.
    fn layout(name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("pmux-first-pane-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install = root.join("Prismattyc");
        let bin = install.join("bin");
        let home = root.join("home");
        let project = root.join("project");
        for dir in [&bin, &home, &project] {
            std::fs::create_dir_all(dir).unwrap();
        }
        (
            bin.join(super::executable_name("pmuxd")),
            home,
            project,
            root,
        )
    }

    #[test]
    fn started_in_the_executable_folder_the_first_pane_starts_at_home() {
        let (exe, home, _, root) = layout("bin");
        let bin = exe.parent().unwrap().to_path_buf();
        assert_eq!(first_pane_dir(bin, &exe, Some(home.clone())), home);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn started_in_the_install_folder_the_first_pane_starts_at_home() {
        let (exe, home, _, root) = layout("install");
        let install = exe.parent().unwrap().parent().unwrap().to_path_buf();
        assert_eq!(first_pane_dir(install, &exe, Some(home.clone())), home);
        // The same folder spelled another way still counts.
        let spelled = exe.parent().unwrap().join("..");
        assert_eq!(first_pane_dir(spelled, &exe, Some(home.clone())), home);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn started_anywhere_else_the_first_pane_keeps_that_folder() {
        let (exe, home, project, root) = layout("project");
        assert_eq!(
            first_pane_dir(project.clone(), &exe, Some(home.clone())),
            project
        );
        // Without a home folder the launch folder is the only choice.
        let bin = exe.parent().unwrap().to_path_buf();
        assert_eq!(first_pane_dir(bin.clone(), &exe, None), bin);
        let _ = std::fs::remove_dir_all(root);
    }
}
