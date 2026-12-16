//! The Anthropic key in Windows Credential Manager (a generic credential for
//! this user only). The key is read just before the brain starts and handed
//! to that one process; it is never logged, shown or written to a file.

use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::core::{HSTRING, PWSTR};

/// The saved secret for `target`, if there is one.
pub fn read(target: &str) -> Result<Option<String>, String> {
    let name = HSTRING::from(target);
    let mut cred: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: CredReadW fills `cred` with a block we free with CredFree.
    let read = unsafe { CredReadW(&name, CRED_TYPE_GENERIC, None, &mut cred) };
    if let Err(e) = read {
        if e.code() == ERROR_NOT_FOUND.to_hresult() {
            return Ok(None);
        }
        return Err(format!("Credential Manager: cannot read the key ({})", e.code()));
    }
    // SAFETY: `cred` is valid until CredFree; the blob is CredentialBlobSize bytes.
    let secret = unsafe {
        let c = &*cred;
        let bytes = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
        let s = String::from_utf8(bytes.to_vec()).ok();
        CredFree(cred as *const _);
        s
    };
    Ok(secret.filter(|s| !s.is_empty()))
}

/// Save `secret` for `target`, replacing any earlier one.
pub fn write(target: &str, secret: &str) -> Result<(), String> {
    let mut name: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    let mut user: Vec<u16> = "Freefall".encode_utf16().chain(Some(0)).collect();
    let mut blob = secret.as_bytes().to_vec();
    let cred = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(name.as_mut_ptr()),
        Comment: PWSTR::null(),
        LastWritten: FILETIME::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_mut_ptr(),
        // This user on this PC; never roams to other machines.
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: PWSTR::null(),
        UserName: PWSTR(user.as_mut_ptr()),
    };
    // SAFETY: every pointer in `cred` outlives the call.
    let saved = unsafe { CredWriteW(&cred, 0) };
    // Don't leave a copy of the key in this buffer.
    blob.iter_mut().for_each(|b| *b = 0);
    saved.map_err(|e| format!("Credential Manager: cannot save the key ({})", e.code()))
}

/// Forget the secret for `target`. Nothing saved is not an error.
pub fn delete(target: &str) -> Result<(), String> {
    let name = HSTRING::from(target);
    // SAFETY: plain call with a valid string.
    match unsafe { CredDeleteW(&name, CRED_TYPE_GENERIC, None) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
        Err(e) => Err(format!("Credential Manager: cannot remove the key ({})", e.code())),
    }
}

/// A key set as an environment variable (`OPENROUTER_API_KEY`, ...): this
/// process's environment, then the user's and the machine's variables in the
/// registry, so one set after Explorer started still counts. Used when
/// Credential Manager has none.
pub fn from_environment(name: &str) -> Option<String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW,
    };
    let usable = |v: String| {
        let v = v.trim().to_string();
        (!v.is_empty()).then_some(v)
    };
    if let Some(v) = std::env::var(name).ok().and_then(usable) {
        return Some(v);
    }
    let read = |root: HKEY, path: &str| -> Option<String> {
        let (path, value) = (HSTRING::from(path), HSTRING::from(name));
        let mut len = 0u32;
        // SAFETY: first call sizes the buffer, second fills it.
        unsafe {
            let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
            if RegGetValueW(root, &path, &value, flags, None, None, Some(&mut len)).is_err() || len < 2 {
                return None;
            }
            let mut buf = vec![0u16; len as usize / 2 + 1];
            RegGetValueW(root, &path, &value, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
                .ok()
                .ok()?;
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..n]))
        }
    };
    read(HKEY_CURRENT_USER, "Environment")
        .or_else(|| read(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"))
        .and_then(usable)
}

/// The key for a variable: Credential Manager first, then the environment.
pub fn key(name: &str) -> Option<String> {
    read(&crate::app::credential(name)).ok().flatten().or_else(|| from_environment(name))
}
