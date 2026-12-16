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
