//! The Windows side of sign-in: keeping a copied cookie database private, and the
//! saved account.
//!
//! The account is one file, encrypted with the user's DPAPI key. Credential Manager
//! would be the natural home, but it caps an item at 2560 bytes and a YouTube
//! session is larger.

use super::{SESSION_FILE, Session, remove_if_present};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    ops::Deref,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{FALSE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
        DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION,
        SetFileSecurityW, TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_SHARE_READ, FILE_SHARE_WRITE,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

/// Another program that asks DPAPI to decrypt every blob it finds gets nothing
/// from this one unless it also knows this value.
const ENTROPY: &[u8] = b"yt-music-gpui account-session v1";
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const UNFINISHED_PREFIX: &str = ".account-session-";

/// Replaces the file atomically, so a crash leaves the old session or the new one.
pub(super) fn write_session_file(path: &Path, value: &[u8]) -> Result<()> {
    let directory = path.parent().context("Missing data directory")?;
    fs::create_dir_all(directory).context("Could not create the music data directory")?;
    let _pinned = open_directory(directory)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_file() && !is_link(&metadata),
            "{} is not a regular file. Remove it and sign in again.",
            path.display()
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Could not check the saved account file"),
    }
    let protected = protect(value).context("Windows could not encrypt the account")?;
    // tempfile passes both paths directly to Win32 when it replaces the file.
    // Canonicalizing the directory gives both paths the extended-length prefix.
    let directory = directory
        .canonicalize()
        .context("Could not resolve the music data directory")?;
    let path = directory.join(path.file_name().context("Missing account file name")?);
    let mut file = tempfile::Builder::new()
        .prefix(UNFINISHED_PREFIX)
        .tempfile_in(&directory)
        .context("Could not create the saved account file")?;
    file.write_all(&protected)?;
    file.as_file().sync_all()?;
    file.persist(path)
        .context("Could not save the account file")?;
    Ok(())
}

/// None when there is no saved account, or none this Windows user can decrypt,
/// as after copying the file from another computer.
pub(super) fn read_session_file(path: &Path) -> Result<Option<Session>> {
    let directory = path.parent().context("Missing data directory")?;
    if !directory.exists() {
        return Ok(None);
    }
    let _pinned = open_directory(directory)?;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        file => file.context("Could not open the saved account file")?,
    };
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && !is_link(&metadata),
        "{} is not a regular file. Remove it and sign in again.",
        path.display()
    );
    if metadata.len() > MAX_FILE_BYTES {
        return Ok(None);
    }
    let mut protected = Vec::new();
    file.take(MAX_FILE_BYTES).read_to_end(&mut protected)?;
    Ok(unprotect(&protected)
        .ok()
        .and_then(|value| Session::from_saved(&value).ok()))
}

/// Removes the saved account and anything a save interrupted by a crash left behind.
pub(super) fn remove_session_files(directory: &Path) -> io::Result<()> {
    remove_if_present(&directory.join(SESSION_FILE))?;
    let entries = match fs::read_dir(directory) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(UNFINISHED_PREFIX)
        {
            remove_if_present(&entry.path())?;
        }
    }
    Ok(())
}

/// Opens the app's own folder without following a link planted in its place.
/// Windows refuses to rename or delete the folder while the handle is open, so
/// paths inside it keep meaning the folder that was checked.
fn open_directory(directory: &Path) -> Result<File> {
    let handle = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(directory)
        .context("Could not open the music data directory")?;
    let metadata = handle.metadata()?;
    ensure!(
        metadata.is_dir() && !is_link(&metadata),
        "{} is a link to another folder, so the account can't be kept there. Replace it with a normal folder and sign in again.",
        directory.display()
    );
    Ok(handle)
}

/// Junctions and symbolic links are both reparse points.
fn is_link(metadata: &fs::Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Leaves this Windows user as the only one with access to an empty folder and to
/// whatever is created in it, even where the folders above it are shared.
pub(super) fn restrict_to_user(directory: &Path) -> io::Result<()> {
    let user = current_user()?;
    let rules = wide(format!("D:P(A;OICI;FA;;;{user})").as_ref());
    let mut descriptor = null_mut();
    let parsed = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rules.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    };
    if parsed == FALSE {
        return Err(io::Error::last_os_error());
    }
    let restricted = match unsafe {
        SetFileSecurityW(
            wide(directory.as_os_str()).as_ptr(),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
    } {
        FALSE => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    unsafe { LocalFree(descriptor) };
    restricted
}

/// The security identifier of the user this process runs as, like `S-1-5-21-...`.
fn current_user() -> io::Result<String> {
    let mut token = null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // A TOKEN_USER followed by the identifier it points to, which is at most 68 bytes.
    let mut user = [0_usize; 32];
    let mut length = 0;
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut length,
        )
    };
    if read == FALSE {
        return Err(io::Error::last_os_error());
    }
    let sid = unsafe { (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid };
    let mut text = null_mut();
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    let length = (0..)
        .take_while(|&at| unsafe { *text.add(at) } != 0)
        .count();
    let user = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    unsafe { LocalFree(text.cast()) };
    Ok(user)
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

/// Memory DPAPI allocated, wiped before it is freed because it can hold the session.
struct DpapiOutput(CRYPT_INTEGER_BLOB);

impl Deref for DpapiOutput {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        if self.0.pbData.is_null() {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.0.pbData, self.0.cbData as usize) }
    }
}

impl Drop for DpapiOutput {
    fn drop(&mut self) {
        if self.0.pbData.is_null() {
            return;
        }
        for offset in 0..self.0.cbData as usize {
            // A plain write to memory about to be freed could be optimized away.
            unsafe { self.0.pbData.add(offset).write_volatile(0) };
        }
        unsafe { LocalFree(self.0.pbData.cast()) };
    }
}

fn blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into().map_err(io::Error::other)?,
        // DPAPI takes its inputs through a mutable pointer but only reads them.
        pbData: bytes.as_ptr().cast_mut(),
    })
}

fn protect(value: &[u8]) -> io::Result<DpapiOutput> {
    let mut output = DpapiOutput(CRYPT_INTEGER_BLOB::default());
    let protected = unsafe {
        CryptProtectData(
            &blob(value)?,
            null(),
            &blob(ENTROPY)?,
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.0,
        )
    };
    if protected == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(output)
}

fn unprotect(protected: &[u8]) -> io::Result<DpapiOutput> {
    let mut output = DpapiOutput(CRYPT_INTEGER_BLOB::default());
    let unprotected = unsafe {
        CryptUnprotectData(
            &blob(protected)?,
            null_mut(),
            &blob(ENTROPY)?,
            null(),
            null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output.0,
        )
    };
    if unprotected == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::tests::session;
    use std::process::Command;

    fn saved(cookie: &str) -> Vec<u8> {
        session(cookie).saved_value().unwrap()
    }

    #[test]
    fn a_large_session_survives_a_restart_encrypted_and_signing_out_leaves_nothing() {
        let parent = tempfile::tempdir().unwrap();
        let directory = parent.path().join("yt-music-gpui");
        let path = directory.join(SESSION_FILE);
        assert!(read_session_file(&path).unwrap().is_none());
        // Larger than a Credential Manager item, and than secret-tool's limit on Linux.
        let padding = "synthetic".repeat(2000);
        for name in ["first", "rotated"] {
            let cookie = format!("SAPISID={name}; PADDING={padding}");
            write_session_file(&path, &saved(&cookie)).unwrap();
            let restored = read_session_file(&path).unwrap().unwrap();
            assert_eq!(restored.cookie, cookie);
        }
        let stored = fs::read(&path).unwrap();
        for plain in ["SAPISID", "synthetic", "yt-music-session-v1"] {
            assert!(
                !stored
                    .windows(plain.len())
                    .any(|part| part == plain.as_bytes()),
                "{plain} is readable in the file"
            );
        }
        fs::write(directory.join(".account-session-crashed"), &stored).unwrap();
        remove_session_files(&directory).unwrap();
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 0);
        remove_session_files(&directory).unwrap();
    }

    #[test]
    fn damaged_or_foreign_files_mean_signed_out() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(SESSION_FILE);
        write_session_file(&path, &saved("SAPISID=synthetic")).unwrap();
        let stored = fs::read(&path).unwrap();
        let mut flipped = stored.clone();
        *flipped.last_mut().unwrap() ^= 1;
        let foreign = protect(b"another program's data").unwrap().to_vec();
        for contents in [
            Vec::new(),
            saved("SAPISID=planted"),
            stored[..stored.len() / 2].to_vec(),
            flipped,
            foreign,
            vec![0; MAX_FILE_BYTES as usize + 1],
        ] {
            fs::write(&path, &contents).unwrap();
            assert!(read_session_file(&path).unwrap().is_none());
        }
        // Signing in again replaces the damaged file.
        write_session_file(&path, &saved("SAPISID=again")).unwrap();
        assert!(read_session_file(&path).unwrap().is_some());
    }

    #[test]
    fn a_copied_cookie_database_is_open_to_this_user_only() {
        let directory = tempfile::tempdir().unwrap();
        restrict_to_user(directory.path()).unwrap();
        let copy = directory.path().join("Cookies");
        fs::write(&copy, "synthetic").unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"synthetic");
        for path in [directory.path(), &copy] {
            let listed = Command::new("icacls").arg(path).output().unwrap();
            let listed = String::from_utf8_lossy(&listed.stdout);
            // One line for each user or group with access, then a blank line and a summary.
            let access: Vec<_> = listed.lines().take_while(|line| !line.is_empty()).collect();
            assert_eq!(access.len(), 1, "{listed}");
            assert!(access[0].ends_with("(F)"), "{listed}");
        }
    }

    #[test]
    fn a_linked_data_folder_is_never_read_or_written() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        write_session_file(&elsewhere.join(SESSION_FILE), &saved("SAPISID=planted")).unwrap();
        let before = fs::read(elsewhere.join(SESSION_FILE)).unwrap();
        // Unlike a symbolic link, a junction needs no privilege to create.
        let link = directory.path().join("yt-music-gpui");
        let created = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &elsewhere])
            .output()
            .unwrap();
        assert!(created.status.success());
        let path = link.join(SESSION_FILE);
        assert!(read_session_file(&path).is_err());
        assert!(write_session_file(&path, &saved("SAPISID=new")).is_err());
        assert_eq!(fs::read(elsewhere.join(SESSION_FILE)).unwrap(), before);
    }
}
