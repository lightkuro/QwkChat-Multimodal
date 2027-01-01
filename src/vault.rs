//! Saved chats. `%LOCALAPPDATA%\QwkChat\vault\`:
//!
//! - `vault.json`: how the chats are protected (never a key in the clear).
//! - `chats\<id>.qcv`: one chat (XChaCha20-Poly1305; the id is bound in as associated data, so files can't be
//!   swapped around), and `<id>.qcm`: its title and date, encrypted the same way, so the list opens fast.
//! - `chats\<id>.qcs`: the sound of its replies that were read aloud, so playing one again takes no model.
//! - `voices.qcb`, `folders\<id>.qcw`: the voices kept the same two ways.
//! - `folders\<id>.qcg`: the agents that belong to one folder (sealed with its key when it's locked).
//! - `folders.qcf`: the folders, with each locked one's own key, wrapped by its password.
//!
//! A new install keeps chats **without encryption**: the same files, as plain JSON that anything running as this
//! user can read. Encryption is turned on in Settings; then one random 256-bit key encrypts every file. It is
//! kept wrapped, as chosen:
//!
//! - **Windows login** (DPAPI): opens without a prompt for this Windows account on this PC; useless if the files
//!   are copied elsewhere or read by another account. Anything running as you can open it, though.
//! - **Passphrase** (Argon2id, 64 MiB, 3 passes): asked for at every start; forget it and the chats are gone.
//! - **Windows login, or a password**: the key wrapped twice, once each way, so either opens it. (Whoever copies the
//!   files can then try passwords, which Windows' protection alone wouldn't allow.)
//! - **Both**: the passphrase-wrapped key, wrapped again by Windows: needs this account *and* the passphrase.
//!
//! A locked folder's chats (titles too) are encrypted with the folder's own key in every case, also when the rest
//! isn't encrypted. That key is wrapped by the folder's password (Argon2id). With encryption on, the wrapped key is
//! itself inside an encrypted file; without, a short password can be guessed by whoever copies the files.
//!
//! Switching encryption on or off rewrites every file. `vault.json` says so while it goes on (`mixed`), and an
//! interrupted switch ends with everything encrypted at the next start.
//!
//! A file is written beside its place (`<name>.tmp`), flushed to the disk, and only then put there. While a readable
//! file is being replaced by a sealed one, the old one keeps a second name (`<name>.old`) until it's overwritten. What
//! a crash leaves of either is put right when the vault is opened ([`Vault::recover`]).
//!
//! Plaintext only ever exists in locked memory ([`SecureBuf`]); the JSON parser's own copies are ordinary heap,
//! wiped when freed. Titles, dates and pictures are all inside the encryption; the file names are random.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine;
use chacha20poly1305::aead::{AeadInPlace, Buffer};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use serde_json::{Value, json};
use zeroize::Zeroize;

use crate::api::{Effort, Role, Thinking, ToolCall, json_str};
use crate::attach;
use crate::clip::Clip;
use crate::media::{Frame, Media};
use crate::secure::{SecureBuf, SecureText};
use crate::session::{ChatId, Compaction, Compose, Link, Message, Mode, Session};
use crate::store::{ChatStore, ChatSummary, StoreError};

const CHAT_MAGIC: &[u8; 4] = b"QCV1";
const META_MAGIC: &[u8; 4] = b"QCM1";
const AGENTS_MAGIC: &[u8; 4] = b"QCA1";
const AGENTS_FILE: &str = "agents.qca";
const VOICES_MAGIC: &[u8; 4] = b"QCB1";
const VOICES_FILE: &str = "voices.qcb";
const FOLDER_VOICES_MAGIC: &[u8; 4] = b"QCW1";
const FOLDERS_MAGIC: &[u8; 4] = b"QCF1";
const FOLDERS_FILE: &str = "folders.qcf";
const SOUNDS_MAGIC: &[u8; 4] = b"QCS1";
const FOLDER_AGENTS_MAGIC: &[u8; 4] = b"QCG1";
/// How much sound a chat keeps (the oldest goes first).
const MAX_SOUNDS: usize = 120 << 20;
/// a file sealed with a locked folder's key: magic, folder id, nonce, ciphertext
const LOCKED_MAGIC: &[u8; 4] = b"QCK1";
// (these two keep the app's first name for good: they are part of every existing vault's key, and another text here
// would make those chats unreadable)
const KEY_AAD: &[u8] = b"QwenChat vault key v1";
const DPAPI_ENTROPY: &[u8] = b"QwenChat vault v1";
const ARGON_M_KIB: u32 = 64 * 1024;
const ARGON_T: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    /// plain files
    None,
    Windows,
    Passphrase,
    Both,
}

impl Protection {
    pub fn key(self) -> &'static str {
        match self {
            Protection::None => "none",
            Protection::Windows => "windows",
            Protection::Passphrase => "passphrase",
            Protection::Both => "both",
        }
    }
    pub fn from_key(s: &str) -> Option<Protection> {
        [Protection::None, Protection::Windows, Protection::Passphrase, Protection::Both].into_iter().find(|p| p.key() == s)
    }
    pub fn needs_passphrase(self) -> bool {
        matches!(self, Protection::Passphrase | Protection::Both)
    }
    pub fn encrypts(self) -> bool {
        self != Protection::None
    }
    pub fn describe(self) -> &'static str {
        match self {
            Protection::None => "kept as plain files, without encryption",
            Protection::Windows if cfg!(unix) => "encrypted with a key that's in your keyring, which opens when you sign in",
            Protection::Windows => "encrypted with a key that only your Windows account on this PC can open",
            Protection::Passphrase => "encrypted with your passphrase",
            Protection::Both if cfg!(unix) => "encrypted with your passphrase and locked to your keyring on this PC",
            Protection::Both => "encrypted with your passphrase and locked to your Windows account on this PC",
        }
    }
}

#[derive(Debug)]
pub enum VaultError {
    WrongPassphrase,
    /// DPAPI wouldn't open it: another Windows account or PC, or Windows' keys changed
    Windows(String),
    Damaged(String),
    Io(String),
}

impl std::fmt::Display for VaultError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VaultError::WrongPassphrase => write!(f, "That passphrase is wrong."),
            VaultError::Windows(e) if cfg!(unix) => write!(f, "The keyring didn't open the key: {e}. It only opens with the keyring it was set up with."),
            VaultError::Windows(e) => write!(f, "Windows wouldn't open the key ({e}). It only opens for the Windows account that set it up, on this PC."),
            VaultError::Damaged(e) => write!(f, "The saved-chat files are damaged ({e})."),
            VaultError::Io(e) => write!(f, "Couldn't read or write the saved chats ({e})."),
        }
    }
}

// AEAD in place on locked memory
impl AsRef<[u8]> for SecureBuf {
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}
impl AsMut<[u8]> for SecureBuf {
    fn as_mut(&mut self) -> &mut [u8] {
        self.as_mut_bytes()
    }
}
impl Buffer for SecureBuf {
    fn extend_from_slice(&mut self, other: &[u8]) -> chacha20poly1305::aead::Result<()> {
        self.extend(other);
        Ok(())
    }
    fn truncate(&mut self, len: usize) {
        SecureBuf::truncate(self, len);
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("random");
    b
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn unb64(v: &Value) -> Result<Vec<u8>, VaultError> {
    base64::engine::general_purpose::STANDARD.decode(v.as_str().unwrap_or("")).map_err(|_| VaultError::Damaged("bad base64".into()))
}

pub fn vault_dir() -> PathBuf {
    crate::settings::app_dir().join("vault")
}

// ---- DPAPI ----------------------------------------------------------------------------------------------------

#[cfg(unix)]
pub fn dpapi(data: &[u8], protect: bool) -> Result<SecureBuf, String> {
    crate::linux::keyring::dpapi(data, DPAPI_ENTROPY, protect)
}

#[cfg(windows)]
pub fn dpapi(data: &[u8], protect: bool) -> Result<SecureBuf, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let entropy = CRYPT_INTEGER_BLOB { cbData: DPAPI_ENTROPY.len() as u32, pbData: DPAPI_ENTROPY.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    let ok = unsafe {
        if protect {
            CryptProtectData(&input, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        }
    };
    if ok == 0 || out.pbData.is_null() {
        return Err(format!("error {}", unsafe { windows_sys::Win32::Foundation::GetLastError() }));
    }
    let mut b = SecureBuf::with_capacity(out.cbData as usize);
    unsafe {
        let s = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        b.extend(s);
        s.zeroize();
        LocalFree(out.pbData as _);
    }
    Ok(b)
}

// ---- key wrapping ---------------------------------------------------------------------------------------------

fn kek(pass: &str, salt: &[u8], m: u32, t: u32) -> Result<SecureBuf, VaultError> {
    let params = Params::new(m, t, 1, Some(32)).map_err(|e| VaultError::Damaged(e.to_string()))?;
    let mut out = SecureBuf::with_capacity(32);
    out.extend(&[0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(pass.as_bytes(), salt, out.as_mut_bytes())
        .map_err(|e| VaultError::Damaged(e.to_string()))?;
    Ok(out)
}

fn seal(key: &[u8], aad: &[u8], data: &mut SecureBuf) -> [u8; 24] {
    let nonce = random::<24>();
    XChaCha20Poly1305::new_from_slice(key).unwrap().encrypt_in_place(XNonce::from_slice(&nonce), aad, data).expect("encrypt");
    nonce
}

fn open(key: &[u8], nonce: &[u8], aad: &[u8], data: &mut SecureBuf) -> bool {
    nonce.len() == 24 && XChaCha20Poly1305::new_from_slice(key).unwrap().decrypt_in_place(XNonce::from_slice(nonce), aad, data).is_ok()
}

/// The key wrapped by a password, into `v`'s `kdf` and `wrapped`.
fn wrap_with(v: &mut Value, key: &SecureBuf, pass: &str) -> Result<(), VaultError> {
    let salt = random::<16>();
    let k = kek(pass, &salt, ARGON_M_KIB, ARGON_T)?;
    let mut ct = key.clone();
    let nonce = seal(k.as_bytes(), KEY_AAD, &mut ct);
    v["kdf"] = json!({"alg": "argon2id", "m": ARGON_M_KIB, "t": ARGON_T, "p": 1, "salt": b64(&salt)});
    v["wrapped"] = json!({"nonce": b64(&nonce), "ct": b64(ct.as_bytes())});
    Ok(())
}

/// The key out of `v`'s `kdf` and `wrapped`.
fn unwrap_with(v: &Value, pass: &str) -> Result<SecureBuf, VaultError> {
    if pass.is_empty() || v["wrapped"].is_null() {
        return Err(VaultError::WrongPassphrase);
    }
    let kdf = &v["kdf"];
    let k = kek(pass, &unb64(&kdf["salt"])?, kdf["m"].as_u64().unwrap_or(ARGON_M_KIB as u64) as u32, kdf["t"].as_u64().unwrap_or(ARGON_T as u64) as u32)?;
    let mut ct = SecureBuf::new();
    ct.extend(&unb64(&v["wrapped"]["ct"])?);
    if !open(k.as_bytes(), &unb64(&v["wrapped"]["nonce"])?, KEY_AAD, &mut ct) {
        return Err(VaultError::WrongPassphrase);
    }
    Ok(ct)
}

/// `vault.json` for a key under a protection.
fn wrap(key: &SecureBuf, protection: Protection, pass: Option<&str>) -> Result<Value, VaultError> {
    let mut v = json!({"version": 1, "protection": protection.key()});
    match protection {
        Protection::None => {}
        Protection::Windows => {
            let blob = dpapi(key.as_bytes(), true).map_err(VaultError::Windows)?;
            v["dpapi"] = json!(b64(blob.as_bytes()));
        }
        Protection::Passphrase | Protection::Both => {
            let pass = pass.filter(|p| !p.is_empty()).ok_or(VaultError::WrongPassphrase)?;
            let salt = random::<16>();
            let k = kek(pass, &salt, ARGON_M_KIB, ARGON_T)?;
            let mut ct = key.clone();
            let nonce = seal(k.as_bytes(), KEY_AAD, &mut ct);
            v["kdf"] = json!({"alg": "argon2id", "m": ARGON_M_KIB, "t": ARGON_T, "p": 1, "salt": b64(&salt)});
            if protection == Protection::Both {
                let mut inner = SecureBuf::with_capacity(24 + ct.len());
                inner.extend(&nonce);
                inner.extend(ct.as_bytes());
                let blob = dpapi(inner.as_bytes(), true).map_err(VaultError::Windows)?;
                v["dpapi"] = json!(b64(blob.as_bytes()));
            } else {
                v["wrapped"] = json!({"nonce": b64(&nonce), "ct": b64(ct.as_bytes())});
            }
        }
    }
    Ok(v)
}

fn unwrap(v: &Value, pass: Option<&str>) -> Result<SecureBuf, VaultError> {
    let protection = Protection::from_key(v["protection"].as_str().unwrap_or("")).ok_or(VaultError::Damaged("unknown protection".into()))?;
    let key = match protection {
        // (no key: an empty one stands for it)
        Protection::None => return Ok(SecureBuf::new()),
        // (with a password as well, either opens it)
        Protection::Windows => match pass.filter(|p| !p.is_empty()) {
            Some(p) => unwrap_with(v, p)?,
            None => dpapi(&unb64(&v["dpapi"])?, false).map_err(VaultError::Windows)?,
        },
        Protection::Passphrase | Protection::Both => {
            let pass = pass.filter(|p| !p.is_empty()).ok_or(VaultError::WrongPassphrase)?;
            let kdf = &v["kdf"];
            let m = kdf["m"].as_u64().unwrap_or(ARGON_M_KIB as u64) as u32;
            let t = kdf["t"].as_u64().unwrap_or(ARGON_T as u64) as u32;
            let k = kek(pass, &unb64(&kdf["salt"])?, m, t)?;
            let (nonce, mut ct) = if protection == Protection::Both {
                let inner = dpapi(&unb64(&v["dpapi"])?, false).map_err(VaultError::Windows)?;
                if inner.len() < 24 {
                    return Err(VaultError::Damaged("short key".into()));
                }
                let mut ct = SecureBuf::with_capacity(inner.len());
                ct.extend(&inner.as_bytes()[24..]);
                (inner.as_bytes()[..24].to_vec(), ct)
            } else {
                let mut ct = SecureBuf::new();
                ct.extend(&unb64(&v["wrapped"]["ct"])?);
                (unb64(&v["wrapped"]["nonce"])?, ct)
            };
            if !open(k.as_bytes(), &nonce, KEY_AAD, &mut ct) {
                return Err(VaultError::WrongPassphrase);
            }
            ct
        }
    };
    if key.len() != 32 {
        return Err(VaultError::Damaged("wrong key size".into()));
    }
    Ok(key)
}

// ---- the vault ------------------------------------------------------------------------------------------------

/// A folder of chats.
#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    pub id: u64,
    pub name: String,
    /// the agent new chats in it start with ("" = Default)
    pub agent: String,
    /// locked: its key, wrapped by its password (null: not locked)
    lock: Value,
}

impl Folder {
    pub fn locked(&self) -> bool {
        !self.lock.is_null()
    }
}

pub struct Vault {
    dir: PathBuf,
    /// encryption was being turned on or off and that isn't finished: some files are plain, others sealed
    mixed: bool,
    /// empty when the chats aren't encrypted
    key: SecureBuf,
    pub protection: Protection,
    /// opened by Windows, or by a password as well
    pub spare: bool,
    folders: Vec<Folder>,
    /// the keys of the locked folders that are open now
    open: HashMap<u64, SecureBuf>,
}

// ---- files ----------------------------------------------------------------------------------------------------

/// Try again for half a second while another program (a virus scanner, a backup) has the file.
fn patiently<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    for _ in 0..12 {
        match f() {
            // access denied, sharing violation, lock violation
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => std::thread::sleep(Duration::from_millis(40)),
            r => return r,
        }
    }
    f()
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn io_at(path: &Path) -> impl Fn(std::io::Error) -> VaultError + '_ {
    move |e| VaultError::Io(format!("{}: {e}", file_name(path)))
}

/// A whole file. None only when there is none: one that can't be read is an error, never "nothing there".
fn read_if_there(path: &Path) -> Result<Option<Vec<u8>>, VaultError> {
    match patiently(|| std::fs::read(path)) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_at(path)(e)),
    }
}

/// A file's first bytes, the same way.
fn head_if_there(path: &Path) -> Result<Option<Vec<u8>>, VaultError> {
    use std::io::Read;
    let read = || {
        let mut b = Vec::with_capacity(12);
        std::fs::File::open(path)?.take(12).read_to_end(&mut b)?;
        Ok(b)
    };
    match patiently(read) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_at(path)(e)),
    }
}

/// `<name>.<ext>` beside a file, its own extension kept.
fn beside(path: &Path, ext: &str) -> PathBuf {
    let mut n = path.as_os_str().to_owned();
    n.push(".");
    n.push(ext);
    n.into()
}

/// Write the new contents beside a file, all the way to the disk.
fn write_beside(path: &Path, bytes: &[u8]) -> Result<PathBuf, VaultError> {
    use std::io::Write;
    let tmp = beside(path, "tmp");
    patiently(|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    })
    .map_err(io_at(path))?;
    Ok(tmp)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    let tmp = write_beside(path, bytes)?;
    patiently(|| std::fs::rename(&tmp, path)).map_err(|e| {
        shred(&tmp);
        io_at(path)(e)
    })
}

/// How many names a file has.
#[cfg(unix)]
fn names_of(f: &std::fs::File) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    f.metadata().ok().map(|m| m.nlink() as u32)
}

#[cfg(windows)]
fn names_of(f: &std::fs::File) -> Option<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    (unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } != 0).then_some(info.nNumberOfLinks)
}

/// Overwrite where it is, then delete. Best effort: an SSD may keep old blocks, and earlier versions of a file that was
/// saved again were let go without this. A second name of a file that's still in use is only taken away.
pub fn shred(path: &Path) {
    use std::io::Write;
    let over = || {
        // (not truncated first: the random bytes would land somewhere else on the disk)
        let mut f = std::fs::OpenOptions::new().write(true).open(path)?;
        if names_of(&f) != Some(1) {
            return Ok(());
        }
        let mut left = f.metadata()?.len();
        let mut junk = vec![0u8; 64 * 1024];
        while left > 0 {
            let n = left.min(junk.len() as u64) as usize;
            let _ = getrandom::fill(&mut junk[..n]);
            f.write_all(&junk[..n])?;
            left -= n as u64;
        }
        f.sync_all()
    };
    let _ = patiently(over);
    let _ = patiently(|| std::fs::remove_file(path));
}

/// Put `bytes` in place of a file that held readable text: the old one is overwritten, not just let go. At every
/// moment there's a whole file at `path`, the old one or the new one.
fn replace_plain(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    settle(path);
    let tmp = write_beside(path, bytes)?;
    let old = beside(path, "old");
    let linked = std::fs::hard_link(path, &old).is_ok();
    if !linked {
        // (a disk without hard links: for a moment there's only the .old one, which `recover` puts back)
        patiently(|| std::fs::rename(path, &old)).map_err(|e| {
            shred(&tmp);
            io_at(path)(e)
        })?;
    }
    if let Err(e) = patiently(|| std::fs::rename(&tmp, path)) {
        let _ = if linked { std::fs::remove_file(&old) } else { std::fs::rename(&old, path) };
        shred(&tmp);
        return Err(io_at(path)(e));
    }
    shred(&old);
    Ok(())
}

/// Write a readable file; one that's there is overwritten on the disk, not just let go.
pub fn write_plain(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    if path.exists() { replace_plain(path, bytes) } else { write_atomic(path, bytes) }
}

/// Put right what an interrupted [`replace_plain`] of this file left.
pub fn settle(path: &Path) {
    let old = beside(path, "old");
    if old.exists() {
        match path.try_exists() {
            Ok(true) => shred(&old),
            Ok(false) => {
                let _ = std::fs::rename(&old, path);
            }
            Err(_) => {}
        }
    }
}

/// Only one QwkChat process at a time works on how a vault is kept: a temporary chat's window, which opens it to read
/// its agents, must not meet it half encrypted. Held until dropped (on the same thread).
#[cfg(windows)]
struct Claim(windows_sys::Win32::Foundation::HANDLE);
#[cfg(unix)]
struct Claim(#[allow(dead_code)] crate::linux::Lock);

impl Claim {
    fn take(dir: &Path, wait: Duration) -> Result<Claim, VaultError> {
        #[cfg(unix)]
        if let Some(l) = crate::linux::lock(&format!("qwkchat-vault-{:016x}.lock", mark(&dir.to_string_lossy())), wait) {
            return Ok(Claim(l));
        }
        #[cfg(windows)]
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
        #[cfg(windows)]
        use windows_sys::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        #[cfg(windows)]
        let name = format!("Local\\QwkChat-Vault-{:016x}", mark(&dir.to_string_lossy().to_lowercase()));
        #[cfg(windows)]
        let name: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        #[cfg(windows)]
        unsafe {
            let m = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            if !m.is_null() {
                if matches!(WaitForSingleObject(m, wait.as_millis() as u32), WAIT_OBJECT_0 | WAIT_ABANDONED) {
                    return Ok(Claim(m));
                }
                CloseHandle(m);
            }
        }
        Err(VaultError::Io("another QwkChat window is working on them; try again in a moment".into()))
    }
}

#[cfg(windows)]
impl Drop for Claim {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn aad(magic: &[u8; 4], id: ChatId, folder: Option<u64>) -> Vec<u8> {
    let mut a = magic.to_vec();
    a.extend_from_slice(&id.0.to_le_bytes());
    if let Some(f) = folder {
        a.extend_from_slice(&f.to_le_bytes());
    }
    a
}

/// Encrypt and write a file; `folder`: with that locked folder's key.
fn write_sealed(path: &Path, key: &[u8], magic: &[u8; 4], id: ChatId, folder: Option<u64>, mut plain: SecureBuf) -> Result<(), VaultError> {
    let nonce = seal(key, &aad(magic, id, folder), &mut plain);
    let mut out = Vec::with_capacity(plain.len() + 36);
    match folder {
        Some(f) => {
            out.extend_from_slice(LOCKED_MAGIC);
            out.extend_from_slice(&f.to_le_bytes());
        }
        None => out.extend_from_slice(magic),
    }
    out.extend_from_slice(&nonce);
    out.extend_from_slice(plain.as_bytes());
    if head_if_there(path)?.is_some_and(|h| h.starts_with(b"{")) { replace_plain(path, &out) } else { write_atomic(path, &out) }
}

fn unseal(bytes: &[u8], key: &[u8], magic: &[u8; 4], id: ChatId, folder: Option<u64>) -> Result<SecureBuf, VaultError> {
    let start = if folder.is_some() { 12 } else { 4 };
    if bytes.len() < start + 24 + 16 || &bytes[..4] != if folder.is_some() { LOCKED_MAGIC } else { magic } {
        return Err(VaultError::Damaged("not a chat file".into()));
    }
    let mut data = SecureBuf::with_capacity(bytes.len());
    data.extend(&bytes[start + 24..]);
    if !open(key, &bytes[start..start + 24], &aad(magic, id, folder), &mut data) {
        return Err(VaultError::Damaged("it doesn't decrypt".into()));
    }
    Ok(data)
}

/// The locked folder whose key sealed this file, if one did.
fn locked_by(bytes: &[u8]) -> Option<u64> {
    (bytes.starts_with(LOCKED_MAGIC)).then(|| bytes.get(4..12)?.try_into().ok().map(u64::from_le_bytes)).flatten()
}

/// A text's mark, to tell whether a sound still belongs to it (FNV-1a).
pub fn mark(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

fn meta_folder(meta: &SecureBuf) -> Option<u64> {
    folder_id(&serde_json::from_slice::<Value>(meta.as_bytes()).ok()?["folder"])
}

/// A folder id as the files hold it (hex text).
fn folder_id(v: &Value) -> Option<u64> {
    u64::from_str_radix(v.as_str()?, 16).ok()
}

impl Vault {
    pub fn exists_in(dir: &Path) -> bool {
        dir.join("vault.json").is_file()
    }

    /// How an existing vault is protected (None: there is none yet, or it's unreadable).
    pub fn protection_in(dir: &Path) -> Option<Protection> {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("vault.json")).ok()?).ok()?;
        Protection::from_key(v["protection"].as_str()?)
    }

    pub fn create(dir: &Path, protection: Protection, pass: Option<&str>) -> Result<Vault, VaultError> {
        std::fs::create_dir_all(dir.join("chats")).map_err(|e| VaultError::Io(e.to_string()))?;
        let key = if protection.encrypts() { Self::new_key() } else { SecureBuf::new() };
        let mut v = Vault { dir: dir.to_path_buf(), mixed: false, key, protection, spare: false, folders: Vec::new(), open: HashMap::new() };
        v.write_head(protection, pass, false)?;
        v.load_folders()?;
        Ok(v)
    }

    fn new_key() -> SecureBuf {
        let mut key = SecureBuf::with_capacity(32);
        key.extend(&random::<32>());
        key
    }

    /// Write `vault.json`. `mixed`: some files may still be plain (or already are), see [`Self::change`].
    fn write_head(&self, protection: Protection, pass: Option<&str>, mixed: bool) -> Result<(), VaultError> {
        let mut v = wrap(&self.key, protection, pass)?;
        if mixed {
            v["mixed"] = json!(true);
        }
        write_atomic(&self.dir.join("vault.json"), serde_json::to_string_pretty(&v).unwrap().as_bytes())
    }

    /// Add or drop the `mixed` mark, leaving the rest of `vault.json` as it is (no passphrase needed).
    fn mark_mixed(&self, on: bool) -> Result<(), VaultError> {
        let path = self.dir.join("vault.json");
        let text = std::fs::read_to_string(&path).map_err(|e| VaultError::Io(e.to_string()))?;
        let mut v: Value = serde_json::from_str(&text).map_err(|e| VaultError::Damaged(e.to_string()))?;
        if on {
            v["mixed"] = json!(true);
        } else if let Some(o) = v.as_object_mut() {
            o.remove("mixed");
        }
        write_atomic(&path, serde_json::to_string_pretty(&v).unwrap().as_bytes())
    }

    fn open_head(dir: &Path, pass: Option<&str>) -> Result<Vault, VaultError> {
        let path = dir.join("vault.json");
        let text = patiently(|| std::fs::read_to_string(&path)).map_err(io_at(&path))?;
        let v: Value = serde_json::from_str(&text).map_err(|e| VaultError::Damaged(e.to_string()))?;
        let key = unwrap(&v, pass)?;
        let protection = Protection::from_key(v["protection"].as_str().unwrap_or("")).unwrap();
        let mixed = v["mixed"].as_bool() == Some(true) && protection.encrypts();
        Ok(Vault { dir: dir.to_path_buf(), mixed, key, protection, spare: protection == Protection::Windows && !v["wrapped"].is_null(), folders: Vec::new(), open: HashMap::new() })
    }

    /// The same chats for another seat (see `seats.rs`), with its locked folders closed.
    pub fn twin(&self) -> Vault {
        Vault { dir: self.dir.clone(), mixed: self.mixed, key: self.key.clone(), protection: self.protection, spare: self.spare, folders: self.folders.clone(), open: HashMap::new() }
    }

    /// …and with the folders that are open here.
    pub fn twin_open(&self) -> Vault {
        let mut v = self.twin();
        v.open = self.open.clone();
        v
    }

    /// Another seat changed the folders: read them again. (A folder whose password changed is closed.)
    pub fn folders_changed(&mut self) {
        let was = std::mem::take(&mut self.folders);
        if self.load_folders().is_err() {
            self.folders = was;
            return;
        }
        let same: Vec<u64> = self.folders.iter().filter(|f| f.locked() && was.iter().any(|w| w.id == f.id && w.lock == f.lock)).map(|f| f.id).collect();
        for (id, k) in self.open.iter_mut() {
            if !same.contains(id) {
                k.zeroize();
            }
        }
        self.open.retain(|id, _| same.contains(id));
    }

    pub fn unlock(dir: &Path, pass: Option<&str>) -> Result<Vault, VaultError> {
        let _claim = Claim::take(dir, Duration::from_secs(10))?;
        let mut vault = Self::open_head(dir, pass)?;
        let _ = std::fs::create_dir_all(dir.join("chats"));
        vault.recover();
        // (if a file can't be reached now, the mark stays and this is tried again next time)
        if vault.mixed && vault.rewrite_all(true).is_ok() && vault.mark_mixed(false).is_ok() {
            vault.mixed = false;
        }
        vault.load_folders()?;
        vault.rebuild_titles();
        Ok(vault)
    }

    /// Open a vault for a moment, for a window that isn't the saved chats' own (a temporary chat's agents). Nothing is
    /// repaired or rewritten, and a vault that's only partly encrypted is left alone.
    pub fn visit<T>(dir: &Path, f: impl FnOnce(&Vault) -> T) -> Result<T, VaultError> {
        let _claim = Claim::take(dir, Duration::from_secs(1))?;
        let mut vault = Self::open_head(dir, None)?;
        if vault.mixed {
            return Err(VaultError::Io("encryption is being turned on or off; open Saved chats to finish it".into()));
        }
        vault.load_folders()?;
        Ok(f(&vault))
    }

    /// Put right what an interrupted write left: `<name>.old` (a readable file that was being replaced) and
    /// `<name>.tmp` (new contents not yet in place). Versions up to 0.1.0 named both after the chat alone
    /// (`<id>.old`), whichever of its files they were; those are told apart by what's in them.
    fn recover(&self) {
        let mut back = Vec::new();
        for sub in ["", "chats", "folders"] {
            let Ok(rd) = std::fs::read_dir(self.dir.join(sub)) else { continue };
            let is = |p: &Path, x: &str| p.extension().is_some_and(|e| e == x);
            let mut left: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| is(p, "old") || is(p, "tmp")).collect();
            // (the .old ones first: they were whole files)
            left.sort_by_key(|p| is(p, "tmp"));
            for p in left {
                let whole = p.with_extension("");
                let main = if whole.extension().is_some() { Some(whole) } else { self.meant_for(&p, sub) };
                let Some(main) = main else { continue };
                match main.try_exists() {
                    Ok(true) => shred(&p),
                    Ok(false) if is(&p, "old") || self.opens_as(&p, &main) => {
                        if patiently(|| std::fs::rename(&p, &main)).is_ok() {
                            back.push(main);
                        }
                    }
                    // half written, so it never was a saved file (one of a locked folder can't be told: it stays)
                    Ok(false) if !matches!(head_if_there(&p), Ok(Some(h)) if locked_by(&h).is_some()) => shred(&p),
                    _ => {}
                }
            }
        }
        // a readable file put back into an encrypted vault is sealed (with `mixed`, all of them are anyway)
        if self.protection.encrypts() && !back.is_empty() {
            for (path, magic, id) in self.files().unwrap_or_default() {
                if back.contains(&path) {
                    let _ = self.rewrite(&path, magic, id, true);
                }
            }
        }
    }

    /// Which file an old-style leftover (`<id>.old`, `agents.tmp`) belongs to.
    fn meant_for(&self, left: &Path, sub: &str) -> Option<PathBuf> {
        let stem = left.file_stem()?.to_str()?;
        if sub.is_empty() {
            let name = ["vault.json", AGENTS_FILE, VOICES_FILE, FOLDERS_FILE].into_iter().find(|f| f.split('.').next() == Some(stem))?;
            return Some(self.dir.join(name));
        }
        u64::from_str_radix(stem, 16).ok()?;
        let bytes = read_if_there(left).ok()??;
        let kinds: &[(&[u8; 4], &str, &str)] = if sub == "chats" { &[(CHAT_MAGIC, "messages", "qcv"), (META_MAGIC, "title", "qcm"), (SOUNDS_MAGIC, "sounds", "qcs")] } else { &[(FOLDER_AGENTS_MAGIC, "agents", "qcg"), (FOLDER_VOICES_MAGIC, "voices", "qcw")] };
        let ext = if bytes.starts_with(b"{") {
            let v: Value = serde_json::from_slice(&bytes).ok()?;
            // ("messages" is a list in a chat, and a number beside its title)
            kinds.iter().find(|k| if k.1 == "title" { v[k.1].is_string() } else { v[k.1].is_array() })?.2
        } else {
            kinds.iter().find(|k| bytes.starts_with(k.0))?.2
        };
        Some(left.with_extension(ext))
    }

    /// Would `left` be a good file in the place of `main`?
    fn opens_as(&self, left: &Path, main: &Path) -> bool {
        let Ok(Some(bytes)) = read_if_there(left) else { return false };
        if bytes.starts_with(b"{") {
            return serde_json::from_slice::<Value>(&bytes).is_ok();
        }
        let ext = main.extension().and_then(|e| e.to_str()).unwrap_or("");
        let id = main.file_stem().and_then(|s| u64::from_str_radix(s.to_str()?, 16).ok()).unwrap_or(0);
        let magic = match ext {
            "qcv" => CHAT_MAGIC,
            "qcm" => META_MAGIC,
            "qcs" => SOUNDS_MAGIC,
            "qcg" => FOLDER_AGENTS_MAGIC,
            "qcw" => FOLDER_VOICES_MAGIC,
            "qca" => AGENTS_MAGIC,
            "qcb" => VOICES_MAGIC,
            "qcf" => FOLDERS_MAGIC,
            _ => return false,
        };
        self.unseal_any(&bytes, magic, ChatId(id)).is_ok()
    }

    /// A chat whose title file is gone gets a new one, so that it shows in the list again.
    fn rebuild_titles(&mut self) {
        for id in self.ids() {
            if matches!(self.file(id, "qcm").try_exists(), Ok(false)) {
                if let Ok(chat) = self.load(id) {
                    let _ = self.write_chat(&chat, "qcm", META_MAGIC, meta_json(&chat));
                }
            }
        }
    }

    /// Protect the chats another way. Between two kinds of encryption the chats aren't touched, only their key is
    /// wrapped anew; turning encryption on or off rewrites every file (a locked folder's stay as they are).
    pub fn change(&mut self, protection: Protection, pass: Option<&str>) -> Result<(), VaultError> {
        let _claim = Claim::take(&self.dir, Duration::from_secs(10))?;
        match (self.protection.encrypts(), protection.encrypts()) {
            (false, false) => return Ok(()),
            (true, true) => self.write_head(protection, pass, self.mixed)?,
            (false, true) => {
                self.key = Self::new_key();
                // (the key is on disk, wrapped, before the first file needs it)
                if let Err(e) = self.write_head(protection, pass, true) {
                    self.key = SecureBuf::new();
                    return Err(e);
                }
                (self.protection, self.spare, self.mixed) = (protection, false, true);
                self.rewrite_all(true).map_err(|e| VaultError::Io(format!("encryption is on, but one file isn't encrypted yet: {e} QwkChat tries again when it starts")))?;
                self.mark_mixed(false)?;
                self.mixed = false;
            }
            (true, false) => {
                // every file has to open first: without the key, one that doesn't is lost for good
                let sealed = |b: &[u8]| locked_by(b).is_none() && !b.starts_with(b"{");
                self.must_open(sealed)?;
                self.mark_mixed(true)?;
                self.mixed = true;
                let done = self.rewrite_all(false).and_then(|_| self.none_left(sealed)).and_then(|_| self.write_head(Protection::None, None, false));
                // (what counts is what vault.json says now)
                if let (Err(e), true) = (done, Self::protection_in(&self.dir) != Some(Protection::None)) {
                    // back to how it was
                    if self.rewrite_all(true).is_ok() && self.mark_mixed(false).is_ok() {
                        self.mixed = false;
                    }
                    return Err(e);
                }
                self.mixed = false;
                self.key.zeroize();
                self.key = SecureBuf::new();
            }
        }
        self.protection = protection;
        self.spare = false;
        Ok(())
    }

    /// With the Windows login: let a password open the chats too, or not anymore.
    pub fn set_spare(&mut self, pass: Option<&str>) -> Result<(), VaultError> {
        if self.protection != Protection::Windows {
            return Err(VaultError::Damaged("only with the Windows login".into()));
        }
        let _claim = Claim::take(&self.dir, Duration::from_secs(5))?;
        let mut v = wrap(&self.key, self.protection, None)?;
        if let Some(p) = pass {
            wrap_with(&mut v, &self.key, p)?;
        }
        if self.mixed {
            v["mixed"] = json!(true);
        }
        write_atomic(&self.dir.join("vault.json"), serde_json::to_string_pretty(&v).unwrap().as_bytes())?;
        self.spare = pass.is_some();
        Ok(())
    }

    fn head_in(dir: &Path) -> Option<Value> {
        serde_json::from_str(&std::fs::read_to_string(dir.join("vault.json")).ok()?).ok()
    }

    /// Is there a password that opens the chats (with or without Windows)?
    pub fn has_password(dir: &Path) -> bool {
        Self::head_in(dir).is_some_and(|v| !v["wrapped"].is_null() || v["protection"] == "both")
    }

    /// Is this the password? (The key it gives is dropped at once.)
    pub fn check_password(dir: &Path, pass: &str) -> bool {
        !pass.is_empty() && Self::head_in(dir).is_some_and(|v| v["protection"] != "none" && unwrap(&v, Some(pass)).is_ok())
    }

    /// Every file of the vault's own there could be (path, magic, id). An error when a folder can't be listed: "no
    /// files" would mean that nothing needs the key.
    fn files(&self) -> Result<Vec<(PathBuf, &'static [u8; 4], ChatId)>, VaultError> {
        let mut out = vec![(self.dir.join(AGENTS_FILE), AGENTS_MAGIC, ChatId(0)), (self.dir.join(VOICES_FILE), VOICES_MAGIC, ChatId(0)), (self.dir.join(FOLDERS_FILE), FOLDERS_MAGIC, ChatId(0))];
        for id in self.scan("chats", &["qcv", "qcm", "qcs"])? {
            out.push((self.file(ChatId(id), "qcv"), CHAT_MAGIC, ChatId(id)));
            out.push((self.file(ChatId(id), "qcm"), META_MAGIC, ChatId(id)));
            out.push((self.file(ChatId(id), "qcs"), SOUNDS_MAGIC, ChatId(id)));
        }
        for f in self.scan("folders", &["qcg", "qcw"])? {
            out.push((self.folder_file(f), FOLDER_AGENTS_MAGIC, ChatId(f)));
            out.push((self.folder_voices(f), FOLDER_VOICES_MAGIC, ChatId(f)));
        }
        Ok(out)
    }

    /// The ids that have a file with one of these extensions.
    fn scan(&self, sub: &str, exts: &[&str]) -> Result<std::collections::BTreeSet<u64>, VaultError> {
        let dir = self.dir.join(sub);
        let mut out = std::collections::BTreeSet::new();
        let rd = match patiently(|| std::fs::read_dir(&dir)) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(io_at(&dir)(e)),
        };
        for e in rd {
            let p = e.map_err(io_at(&dir))?.path();
            if p.extension().is_some_and(|x| exts.iter().any(|w| x == *w)) {
                out.extend(p.file_stem().and_then(|s| u64::from_str_radix(s.to_str()?, 16).ok()));
            }
        }
        Ok(out)
    }

    /// Does every file that `which` picks (by its contents) open? The error names the first that doesn't.
    fn must_open(&self, which: impl Fn(&[u8]) -> bool) -> Result<(), VaultError> {
        for (path, magic, id) in self.files()? {
            if head_if_there(&path)?.is_some_and(|h| which(&h)) {
                let bytes = read_if_there(&path)?.unwrap_or_default();
                if self.unseal_any(&bytes, magic, id).is_err() {
                    return Err(VaultError::Damaged(format!("{} doesn't open, so nothing was changed: without the key it would be lost for good. To go on without it, move it out of {}", file_name(&path), path.parent().unwrap_or(&self.dir).display())));
                }
            }
        }
        Ok(())
    }

    /// Before a key is dropped: is there really no file anymore that `which` picks?
    fn none_left(&self, which: impl Fn(&[u8]) -> bool) -> Result<(), VaultError> {
        for (path, _, _) in self.files()? {
            if head_if_there(&path)?.is_some_and(|h| which(&h)) {
                return Err(VaultError::Io(format!("{} still needs the key", file_name(&path))));
            }
        }
        Ok(())
    }

    /// Encrypt every plain file with the vault's key, or write every encrypted one plain. One that fails doesn't stop
    /// the others; the first error is returned.
    fn rewrite_all(&self, encrypt: bool) -> Result<(), VaultError> {
        let mut out = Ok(());
        for (path, magic, id) in self.files()? {
            out = out.and(self.rewrite(&path, magic, id, encrypt));
        }
        out
    }

    fn rewrite(&self, path: &Path, magic: &[u8; 4], id: ChatId, encrypt: bool) -> Result<(), VaultError> {
        let Some(bytes) = read_if_there(path)? else { return Ok(()) };
        if bytes.starts_with(LOCKED_MAGIC) || bytes.starts_with(b"{") != encrypt {
            return Ok(());
        }
        if encrypt {
            let mut data = SecureBuf::with_capacity(bytes.len() + 16);
            data.extend(&bytes);
            write_sealed(path, self.key.as_bytes(), magic, id, None, data)
        } else {
            write_atomic(path, unseal(&bytes, self.key.as_bytes(), magic, id, None)?.as_bytes())
        }
    }

    // ---- folders ----

    fn load_folders(&mut self) -> Result<(), VaultError> {
        let bytes = match self.read_sealed(&self.dir.join(FOLDERS_FILE), FOLDERS_MAGIC, ChatId(0)) {
            Ok(b) => b,
            Err(VaultError::Io(m)) if m == "not found" => return Ok(()),
            Err(e) => return Err(e),
        };
        let v: Value = serde_json::from_slice(bytes.as_bytes()).map_err(|e| VaultError::Damaged(e.to_string()))?;
        let id = |f: &Value| u64::from_str_radix(f["id"].as_str()?, 16).ok();
        self.folders = v["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| Some(Folder { id: id(f)?, name: f["name"].as_str().unwrap_or("Folder").to_string(), agent: f["agent"].as_str().unwrap_or("").to_string(), lock: f["lock"].clone() }))
            .collect();
        Ok(())
    }

    fn save_folders(&self) -> Result<(), VaultError> {
        let list: Vec<Value> = self.folders.iter().map(|f| json!({"id": format!("{:016x}", f.id), "name": f.name, "agent": f.agent, "lock": f.lock})).collect();
        let mut b = SecureBuf::new();
        b.extend(json!({ "folders": list }).to_string().as_bytes());
        self.write_plain_or_sealed(&self.dir.join(FOLDERS_FILE), FOLDERS_MAGIC, ChatId(0), b)
    }

    pub fn folders(&self) -> &[Folder] {
        &self.folders
    }

    pub fn folder(&self, id: u64) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id == id)
    }

    /// Can this folder's chats be read now (it isn't locked, or its password was given)?
    pub fn folder_open(&self, id: u64) -> bool {
        self.folder(id).is_none_or(|f| !f.locked() || self.open.contains_key(&id))
    }

    /// Add a folder, or change an existing one's name and agent. Returns its id.
    pub fn put_folder(&mut self, id: Option<u64>, name: &str, agent: &str) -> Result<u64, VaultError> {
        let before = self.folders.clone();
        let id = id.unwrap_or_else(|| u64::from_le_bytes(random::<8>()) | 1);
        match self.folders.iter_mut().find(|f| f.id == id) {
            Some(f) => {
                f.name = name.to_string();
                f.agent = agent.to_string();
            }
            None => self.folders.push(Folder { id, name: name.to_string(), agent: agent.to_string(), lock: Value::Null }),
        }
        self.folders.sort_by_key(|f| f.name.to_lowercase());
        self.save_folders().inspect_err(|_| self.folders = before)?;
        Ok(id)
    }

    /// Open a locked folder.
    #[cfg(test)]
    pub fn open_folder(&mut self, id: u64, pass: &str) -> Result<(), VaultError> {
        let Some(f) = self.folder(id).filter(|f| f.locked()) else { return Ok(()) };
        let key = unwrap(&f.lock, Some(pass))?;
        self.take_key(id, key)
    }

    /// A locked folder's key, from its password: slow on purpose (Argon2id), so call it off the window's thread.
    pub fn folder_key(lock: &Folder, pass: &str) -> Result<SecureBuf, VaultError> {
        unwrap(&lock.lock, Some(pass))
    }

    /// Keep an opened folder's key; chats of it that an interrupted locking left behind are sealed now.
    pub fn take_key(&mut self, id: u64, key: SecureBuf) -> Result<(), VaultError> {
        self.open.insert(id, key);
        self.rebuild_titles();
        // (one that can't be reached now is no reason to keep the folder shut: it's tried again the next time)
        let _ = self.reseal_folder(id);
        Ok(())
    }

    pub fn close_folder(&mut self, id: u64) {
        if let Some(mut k) = self.open.remove(&id) {
            k.zeroize();
        }
    }

    /// Give a folder a password (or a new one), or take it away. The folder must be open.
    pub fn set_folder_password(&mut self, id: u64, pass: Option<&str>) -> Result<(), VaultError> {
        if !self.folder_open(id) {
            return Err(VaultError::WrongPassphrase);
        }
        let before = self.folders.clone();
        let locked = self.folder(id).is_some_and(Folder::locked);
        match pass {
            Some(pass) => {
                let key = self.open.get(&id).cloned().unwrap_or_else(Self::new_key);
                let lock = wrap(&key, Protection::Passphrase, Some(pass))?;
                if let Some(f) = self.folders.iter_mut().find(|f| f.id == id) {
                    f.lock = lock;
                }
                // (the wrapped key is on disk before the first chat needs it)
                self.save_folders().inspect_err(|_| self.folders = before)?;
                self.open.insert(id, key);
                self.reseal_folder(id)
            }
            None if locked => {
                // the chats first: as long as one needs the key, the lock stays
                let ours = |b: &[u8]| locked_by(b) == Some(id);
                self.must_open(ours)?;
                let open_all = || {
                    for (path, magic, chat) in self.files()? {
                        let Some(bytes) = read_if_there(&path)?.filter(|b| ours(b)) else { continue };
                        self.write_plain_or_sealed(&path, magic, chat, self.unseal_any(&bytes, magic, chat)?)?;
                    }
                    self.none_left(ours)
                };
                if let Err(e) = open_all() {
                    let _ = self.reseal_folder(id);
                    return Err(e);
                }
                if let Some(f) = self.folders.iter_mut().find(|f| f.id == id) {
                    f.lock = Value::Null;
                }
                if let Err(e) = self.save_folders() {
                    self.folders = before;
                    let _ = self.reseal_folder(id);
                    return Err(e);
                }
                self.close_folder(id);
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Seal this folder's chats with its key where they aren't yet. One that fails doesn't stop the others; the first
    /// error is returned.
    fn reseal_folder(&self, id: u64) -> Result<(), VaultError> {
        let Some(key) = self.open.get(&id) else { return Ok(()) };
        let seal = |path: &Path, magic: &'static [u8; 4], of: ChatId| -> Result<(), VaultError> {
            match read_if_there(path)? {
                Some(bytes) if locked_by(&bytes).is_none() => write_sealed(path, key.as_bytes(), magic, of, Some(id), self.unseal_any(&bytes, magic, of)?),
                _ => Ok(()),
            }
        };
        let mut out = seal(&self.folder_file(id), FOLDER_AGENTS_MAGIC, ChatId(id)).and(seal(&self.folder_voices(id), FOLDER_VOICES_MAGIC, ChatId(id)));
        for chat in self.scan("chats", &["qcv", "qcm", "qcs"])?.into_iter().map(ChatId) {
            match self.is_in(chat, id) {
                // the chat before its title: the title's file says where the others stand
                Ok(true) => {
                    for (ext, magic) in [("qcs", SOUNDS_MAGIC), ("qcv", CHAT_MAGIC), ("qcm", META_MAGIC)] {
                        out = out.and(seal(&self.file(chat, ext), magic, chat));
                    }
                }
                Ok(false) => {}
                Err(e) => out = out.and(Err(e)),
            }
        }
        out
    }

    /// Is this chat in that folder? An error when its files can't be read (one that's damaged isn't, unless it's
    /// sealed with the folder's key).
    fn is_in(&self, chat: ChatId, folder: u64) -> Result<bool, VaultError> {
        let mut locked = None;
        for ext in ["qcm", "qcv", "qcs"] {
            locked = locked.or(head_if_there(&self.file(chat, ext))?.and_then(|h| locked_by(&h)));
        }
        if locked.is_some() {
            return Ok(locked == Some(folder));
        }
        if let Some(meta) = read_if_there(&self.file(chat, "qcm"))?.and_then(|b| self.unseal_any(&b, META_MAGIC, chat).ok()) {
            return Ok(meta_folder(&meta) == Some(folder));
        }
        let whole = read_if_there(&self.file(chat, "qcv"))?.and_then(|b| self.unseal_any(&b, CHAT_MAGIC, chat).ok());
        Ok(whole.and_then(|b| chat_from_json(b.as_bytes()).ok()).is_some_and(|s| s.folder == folder))
    }

    /// Delete a folder. An open one's chats stay, outside any folder; a locked one's go with it (nothing can read
    /// them anymore). If one of them can't be read or moved, the folder stays too.
    pub fn delete_folder(&mut self, id: u64) -> Result<(), VaultError> {
        let chats = self.scan("chats", &["qcv", "qcm", "qcs"])?;
        let mut inside = Vec::new();
        for c in chats.into_iter().map(ChatId) {
            if self.is_in(c, id)? {
                inside.push(c);
            }
        }
        let open = self.folder_open(id);
        for c in inside {
            if open && self.file(c, "qcv").try_exists().map_err(io_at(&self.file(c, "qcv")))? {
                self.move_chat(c, 0)?;
            } else {
                let _ = self.delete(c);
            }
        }
        if open {
            // (its own agents and voices go with it: the window has moved them out)
            for c in self.scan("chats", &["qcv", "qcm", "qcs"])?.into_iter().map(ChatId) {
                if self.is_in(c, id)? {
                    return Err(VaultError::Io(format!("{} is still in the folder", file_name(&self.file(c, "qcv")))));
                }
            }
        }
        for path in [self.folder_file(id), self.folder_voices(id)] {
            if path.exists() {
                shred(&path);
            }
        }
        self.close_folder(id);
        self.folders.retain(|f| f.id != id);
        self.save_folders()
    }

    fn folder_file(&self, id: u64) -> PathBuf {
        self.dir.join("folders").join(format!("{id:016x}.qcg"))
    }

    fn folder_voices(&self, id: u64) -> PathBuf {
        self.dir.join("folders").join(format!("{id:016x}.qcw"))
    }

    /// The agents that belong to a folder, as [`Self::load_agents`] gives the vault's (None: it has none, or it's
    /// locked).
    pub fn load_folder_agents(&self, id: u64) -> Result<Option<SecureBuf>, VaultError> {
        if !self.folder_open(id) {
            return Ok(None);
        }
        self.read_kept(&self.folder_file(id), FOLDER_AGENTS_MAGIC, id)
    }

    fn read_kept(&self, path: &Path, magic: &'static [u8; 4], id: u64) -> Result<Option<SecureBuf>, VaultError> {
        match self.read_sealed(path, magic, ChatId(id)) {
            Ok(b) => Ok(Some(b)),
            Err(VaultError::Io(m)) if m == "not found" => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The voices kept with the saved chats (`folder` 0), or in a folder that's open; as JSON.
    pub fn load_voices(&self, folder: u64) -> Result<Option<SecureBuf>, VaultError> {
        match folder {
            0 => self.read_kept(&self.dir.join(VOICES_FILE), VOICES_MAGIC, 0),
            f if self.folder_open(f) => self.read_kept(&self.folder_voices(f), FOLDER_VOICES_MAGIC, f),
            _ => Err(VaultError::WrongPassphrase),
        }
    }

    pub fn save_voices(&self, folder: u64, json: Option<SecureBuf>) -> Result<(), VaultError> {
        if folder != 0 {
            return self.save_in_folder(folder, &self.folder_voices(folder), FOLDER_VOICES_MAGIC, json);
        }
        let path = self.dir.join(VOICES_FILE);
        match json {
            Some(j) => self.write_plain_or_sealed(&path, VOICES_MAGIC, ChatId(0), j),
            None => {
                if path.exists() {
                    shred(&path);
                }
                Ok(())
            }
        }
    }

    /// Keep a folder's agents (None: it has none anymore), with its key when it's a locked one.
    pub fn save_folder_agents(&self, id: u64, json: Option<SecureBuf>) -> Result<(), VaultError> {
        self.save_in_folder(id, &self.folder_file(id), FOLDER_AGENTS_MAGIC, json)
    }

    fn save_in_folder(&self, id: u64, path: &Path, magic: &'static [u8; 4], json: Option<SecureBuf>) -> Result<(), VaultError> {
        let Some(f) = self.folder(id) else { return Err(VaultError::Io("that folder is gone".into())) };
        let Some(json) = json else {
            if path.exists() {
                shred(path);
            }
            return Ok(());
        };
        std::fs::create_dir_all(self.dir.join("folders")).map_err(|e| VaultError::Io(e.to_string()))?;
        if f.locked() {
            let key = self.open.get(&id).ok_or(VaultError::WrongPassphrase)?;
            return write_sealed(path, key.as_bytes(), magic, ChatId(id), Some(id), json);
        }
        self.write_plain_or_sealed(path, magic, ChatId(id), json)
    }

    /// Keep the sound of a chat's replies that were read aloud.
    pub fn save_sounds(&self, chat: &Session) -> Result<(), VaultError> {
        let path = self.file(chat.id, "qcs");
        if !self.file(chat.id, "qcv").exists() {
            return Ok(());
        }
        let mut list: Vec<usize> = chat.messages.iter().enumerate().filter(|(_, m)| m.is_reading()).map(|(i, _)| i).collect();
        let size = |i: usize| chat.messages[i].clip.as_ref().map_or(0, |c| c.wav.len());
        let mut total: usize = list.iter().map(|i| size(*i)).sum();
        while total > MAX_SOUNDS && list.len() > 1 {
            total -= size(list.remove(0));
        }
        if list.is_empty() {
            if path.exists() {
                shred(&path);
            }
            return Ok(());
        }
        let mut b = SecureBuf::with_capacity(total * 4 / 3 + list.len() * 256 + 64);
        b.extend(b"{\"sounds\":[");
        for (n, i) in list.into_iter().enumerate() {
            let m = &chat.messages[i];
            if n > 0 {
                b.push(b',');
            }
            b.extend(format!("{{\"at\":{i},\"text\":\"{:016x}\",\"by\":", mark(m.content.as_str())).as_bytes());
            json_str(&mut b, &m.heard);
            b.extend(b",\"wav\":\"");
            attach::base64_into(m.clip.as_ref().unwrap().wav.as_bytes(), &mut b);
            b.extend(b"\"}");
        }
        b.extend(b"]}");
        self.write_chat(chat, "qcs", SOUNDS_MAGIC, b)
    }

    /// Put the sounds back on a chat that was just loaded. What doesn't fit its message (anymore) is left out.
    pub fn load_sounds(&self, chat: &mut Session) {
        let Ok(bytes) = self.read_sealed(&self.file(chat.id, "qcs"), SOUNDS_MAGIC, chat.id) else { return };
        let v: Value = serde_json::from_slice(bytes.as_bytes()).unwrap_or(Value::Null);
        for s in v["sounds"].as_array().into_iter().flatten() {
            let Some(m) = s["at"].as_u64().and_then(|i| chat.messages.get_mut(i as usize)) else { continue };
            if m.clip.is_some() || m.role != Role::Assistant || s["text"].as_str() != Some(format!("{:016x}", mark(m.content.as_str())).as_str()) {
                continue;
            }
            let Ok(mut raw) = unb64(&s["wav"]) else { continue };
            let mut wav = SecureBuf::with_capacity(raw.len());
            wav.extend(&raw);
            raw.zeroize();
            if let Ok(c) = Clip::from_wav(wav) {
                m.clip = Some(c);
                m.heard = s["by"].as_str().unwrap_or("?").to_string();
            }
        }
    }

    /// Give a chat a title of its own ("": back to its first message).
    pub fn rename_chat(&mut self, id: ChatId, name: &str) -> Result<(), VaultError> {
        let mut chat = self.load(id).map_err(|e| VaultError::Io(format!("{e:?}")))?;
        chat.name = name.to_string();
        self.save(&chat).map_err(|e| VaultError::Io(format!("{e:?}")))
    }

    /// Put a chat in a folder (0: in none).
    pub fn move_chat(&mut self, id: ChatId, folder: u64) -> Result<(), VaultError> {
        if !self.folder_open(folder) {
            return Err(VaultError::WrongPassphrase);
        }
        let io = |e: StoreError| match e {
            StoreError::Io(m) => VaultError::Io(m),
            StoreError::NotFound => VaultError::Io("not found".into()),
        };
        let mut chat = self.load(id).map_err(io)?;
        // (sounds that can't be reached now would be dropped by saving the chat without them)
        read_if_there(&self.file(id, "qcs"))?;
        self.load_sounds(&mut chat);
        chat.folder = folder;
        self.save(&chat).map_err(io)?;
        self.save_sounds(&chat)
    }

    /// How many chats a locked folder that isn't open holds.
    pub fn locked_count(&self, id: u64) -> usize {
        self.ids().into_iter().filter(|c| head_if_there(&self.file(*c, "qcm")).ok().flatten().and_then(|b| locked_by(&b)) == Some(id)).count()
    }

    /// Forgotten passphrase: delete the key and every chat.
    pub fn reset(dir: &Path) {
        let _claim = Claim::take(dir, Duration::from_secs(5));
        if let Ok(rd) = std::fs::read_dir(dir.join("chats")) {
            for e in rd.flatten() {
                shred(&e.path());
            }
        }
        if let Ok(rd) = std::fs::read_dir(dir.join("folders")) {
            for e in rd.flatten() {
                shred(&e.path());
            }
        }
        shred(&dir.join(AGENTS_FILE));
        if dir.join(VOICES_FILE).exists() {
            shred(&dir.join(VOICES_FILE));
        }
        shred(&dir.join(FOLDERS_FILE));
        shred(&dir.join("vault.json"));
    }

    /// The agents kept in the vault, as the JSON [`crate::agents`] writes (None: there are none yet).
    pub fn load_agents(&self) -> Result<Option<SecureBuf>, VaultError> {
        match self.read_sealed(&self.dir.join(AGENTS_FILE), AGENTS_MAGIC, ChatId(0)) {
            Ok(b) => Ok(Some(b)),
            Err(VaultError::Io(m)) if m == "not found" => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn save_agents(&self, json: SecureBuf) -> Result<(), VaultError> {
        self.write_plain_or_sealed(&self.dir.join(AGENTS_FILE), AGENTS_MAGIC, ChatId(0), json)
    }

    fn file(&self, id: ChatId, ext: &str) -> PathBuf {
        self.dir.join("chats").join(format!("{:016x}.{ext}", id.0))
    }

    /// The vault's own files: sealed with its key, or plain without encryption.
    fn write_plain_or_sealed(&self, path: &Path, magic: &[u8; 4], id: ChatId, plain: SecureBuf) -> Result<(), VaultError> {
        if self.protection.encrypts() { write_sealed(path, self.key.as_bytes(), magic, id, None, plain) } else { write_atomic(path, plain.as_bytes()) }
    }

    /// A chat's file: with its folder's key when that's a locked one.
    fn write_chat(&self, chat: &Session, ext: &str, magic: &[u8; 4], plain: SecureBuf) -> Result<(), VaultError> {
        let path = self.file(chat.id, ext);
        match self.folder(chat.folder).filter(|f| f.locked()) {
            Some(f) => {
                let key = self.open.get(&f.id).ok_or(VaultError::WrongPassphrase)?;
                write_sealed(&path, key.as_bytes(), magic, chat.id, Some(f.id), plain)
            }
            None => self.write_plain_or_sealed(&path, magic, chat.id, plain),
        }
    }

    fn read_sealed(&self, path: &Path, magic: &[u8; 4], id: ChatId) -> Result<SecureBuf, VaultError> {
        let bytes = read_if_there(path)?.ok_or_else(|| VaultError::Io("not found".into()))?;
        self.unseal_any(&bytes, magic, id)
    }

    /// A file's plain text, whichever way it's kept.
    fn unseal_any(&self, bytes: &[u8], magic: &[u8; 4], id: ChatId) -> Result<SecureBuf, VaultError> {
        if let Some(f) = locked_by(bytes) {
            return unseal(bytes, self.open.get(&f).ok_or(VaultError::WrongPassphrase)?.as_bytes(), magic, id, Some(f));
        }
        if !self.protection.encrypts() || (self.mixed && bytes.starts_with(b"{")) {
            // (an encrypted vault takes no plain files: nobody can slip a chat in)
            if !bytes.starts_with(b"{") {
                return Err(VaultError::Damaged("not a chat file".into()));
            }
            let mut b = SecureBuf::with_capacity(bytes.len());
            b.extend(bytes);
            return Ok(b);
        }
        unseal(bytes, self.key.as_bytes(), magic, id, None)
    }

    /// The chats there are, for showing them.
    fn ids(&self) -> Vec<ChatId> {
        self.scan("chats", &["qcv"]).unwrap_or_default().into_iter().map(ChatId).collect()
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        self.key.zeroize();
        for k in self.open.values_mut() {
            k.zeroize();
        }
    }
}

// ---- chats as JSON (written straight into locked memory) ------------------------------------------------------

fn effort_label(t: Thinking) -> &'static str {
    t.effort.label()
}

pub fn chat_json(s: &Session) -> SecureBuf {
    let mut b = SecureBuf::with_capacity(4096 + s.messages.iter().map(|m| m.content.len() + m.reasoning.len() + m.images.iter().map(|p| p.data.len() * 4 / 3 + 64).sum::<usize>() + m.clip.as_ref().map_or(0, |c| c.wav.len() * 4 / 3) + m.media.iter().map(crate::media::Media::size).sum::<usize>() + 512).sum::<usize>());
    b.extend(format!("{{\"v\":1,\"id\":{},\"created\":{},\"updated\":{},\"search\":{}", s.id.0, s.created, s.updated, s.search).as_bytes());
    b.extend(format!(",\"thinking\":{{\"effort\":\"{}\",\"cap\":{}}}", effort_label(s.thinking), s.thinking.budget_tokens.unwrap_or(0)).as_bytes());
    if s.create {
        b.extend(b",\"create\":true");
    }
    if let Some(on) = s.knows_voice {
        b.extend(format!(",\"knows_voice\":{on}").as_bytes());
    }
    if s.talk {
        b.extend(b",\"talk\":true");
    }
    if let Some(p) = s.perm {
        b.extend(format!(",\"permissions\":\"{}\"", p.kept().key()).as_bytes());
    }
    if !s.dirs.is_empty() {
        b.extend(b",\"dirs\":");
        let _ = serde_json::to_writer(&mut b, &s.dirs.iter().map(|d| d.to_string_lossy()).collect::<Vec<_>>());
    }
    for (key, id) in [("voice", &s.voice), ("voice_model", &s.voice_model)] {
        if !id.is_empty() {
            b.extend(format!(",\"{key}\":").as_bytes());
            json_str(&mut b, id);
        }
    }
    if !s.cast.is_empty() {
        let list: Vec<Value> = s.cast.iter().map(|x| json!({ "agent": x.agent, "name": x.name, "part": x.part, "model": x.model, "effort": x.effort.map(|e| e.label()), "voice": x.voice, "voice_model": x.voice_model, "style": x.style })).collect();
        b.extend(b",\"cast\":");
        let _ = serde_json::to_writer(&mut b, &list);
    }
    if s.folder != 0 {
        b.extend(format!(",\"folder\":\"{:016x}\"", s.folder).as_bytes());
    }
    if s.compose != Compose::Chat {
        b.extend(format!(",\"compose\":\"{}\"", s.compose.key()).as_bytes());
    }
    if !s.name.is_empty() {
        b.extend(b",\"name\":");
        json_str(&mut b, &s.name);
    }
    b.extend(b",\"system\":");
    json_str(&mut b, s.system_prompt.as_str());
    b.extend(b",\"model\":");
    json_str(&mut b, &s.model);
    b.extend(b",\"agent\":");
    json_str(&mut b, &s.agent);
    b.extend(b",\"compactions\":[");
    for (i, c) in s.compactions.iter().enumerate() {
        if i > 0 {
            b.push(b',');
        }
        b.extend(format!("{{\"at\":{},\"summary\":", c.at).as_bytes());
        json_str(&mut b, c.summary.as_str());
        b.push(b'}');
    }
    b.push(b']');
    b.extend(b",\"messages\":[");
    for (i, m) in s.messages.iter().enumerate() {
        if i > 0 {
            b.push(b',');
        }
        b.extend(b"{\"role\":\"");
        b.extend(m.role.as_str().as_bytes());
        b.extend(b"\",\"content\":");
        json_str(&mut b, m.content.as_str());
        b.extend(b",\"reasoning\":");
        json_str(&mut b, m.reasoning.as_str());
        if let Some(n) = &m.note {
            b.extend(b",\"note\":");
            json_str(&mut b, n);
        }
        if let Some(st) = &m.stats {
            b.extend(b",\"stats\":");
            json_str(&mut b, st);
        }
        if let Some(t) = m.think_secs {
            b.extend(format!(",\"think_secs\":{t}").as_bytes());
        }
        if let Some(x) = &m.aside {
            b.extend(b",\"aside\":");
            json_str(&mut b, x);
        }
        if let Some((id, name)) = &m.speaker {
            b.extend(b",\"by\":");
            json_str(&mut b, id);
            b.extend(b",\"speaker\":");
            json_str(&mut b, name);
        }
        // (a reply read aloud: in the sounds file)
        if let Some(c) = m.clip.as_ref().filter(|_| !m.is_reading()) {
            b.extend(b",\"clip\":\"");
            attach::base64_into(c.wav.as_bytes(), &mut b);
            b.push(b'"');
        }
        if !m.tool_name.is_empty() {
            b.extend(b",\"tool\":");
            json_str(&mut b, &m.tool_name);
        }
        if let Some(c) = &m.made {
            b.extend(b",\"made\":");
            json_str(&mut b, c.as_str());
        }
        if !m.images.is_empty() {
            b.extend(b",\"images\":[");
            for (j, p) in m.images.iter().enumerate() {
                if j > 0 {
                    b.push(b',');
                }
                b.extend(format!("{{\"mime\":\"{}\",\"data\":\"", p.mime).as_bytes());
                attach::base64_into(p.data.as_bytes(), &mut b);
                b.extend(b"\"}");
            }
            b.push(b']');
        }
        if !m.media.is_empty() {
            b.extend(b",\"media\":[");
            for (j, x) in m.media.iter().enumerate() {
                if j > 0 {
                    b.push(b',');
                }
                b.extend(format!("{{\"secs\":{:.2},\"name\":", x.secs).as_bytes());
                json_str(&mut b, &x.name);
                if let Some(w) = &x.sound {
                    b.extend(b",\"sound\":\"");
                    attach::base64_into(w.as_bytes(), &mut b);
                    b.push(b'"');
                }
                b.extend(b",\"frames\":[");
                for (k, f) in x.frames.iter().enumerate() {
                    if k > 0 {
                        b.push(b',');
                    }
                    b.extend(format!("{{\"at\":{:.2},\"data\":\"", f.at).as_bytes());
                    attach::base64_into(f.picture.data.as_bytes(), &mut b);
                    b.extend(b"\"}");
                }
                b.extend(b"]}");
            }
            b.push(b']');
        }
        if !m.files.is_empty() {
            b.extend(b",\"files\":[");
            for (j, x) in m.files.iter().enumerate() {
                b.extend(if j > 0 { b",{\"name\":" } else { b"{\"name\":".as_slice() });
                json_str(&mut b, &x.name);
                b.extend(b",\"text\":");
                json_str(&mut b, x.text.as_str());
                b.push(b'}');
            }
            b.push(b']');
        }
        if let Some(u) = &m.undo {
            b.extend(format!(",\"undo\":{{\"mark\":\"{:016x}\",\"path\":", u.mark).as_bytes());
            json_str(&mut b, &u.path.to_string_lossy());
            if let Some(x) = &u.before {
                b.extend(b",\"before\":\"");
                attach::base64_into(x.as_bytes(), &mut b);
                b.push(b'"');
            }
            b.push(b'}');
        }
        if !m.tool_calls.is_empty() {
            b.extend(b",\"tool_calls\":[");
            for (j, c) in m.tool_calls.iter().enumerate() {
                if j > 0 {
                    b.push(b',');
                }
                b.extend(b"{\"id\":");
                json_str(&mut b, &c.id);
                b.extend(b",\"name\":");
                json_str(&mut b, &c.name);
                b.extend(b",\"args\":");
                json_str(&mut b, c.args.as_str());
                b.push(b'}');
            }
            b.push(b']');
        }
        if let Some(id) = &m.tool_call_id {
            b.extend(b",\"tool_call_id\":");
            json_str(&mut b, id);
        }
        if !m.links.is_empty() {
            b.extend(b",\"links\":[");
            for (j, l) in m.links.iter().enumerate() {
                if j > 0 {
                    b.push(b',');
                }
                b.extend(b"{\"title\":");
                json_str(&mut b, &l.title);
                b.extend(b",\"url\":");
                json_str(&mut b, &l.url);
                b.push(b'}');
            }
            b.push(b']');
        }
        b.push(b'}');
    }
    b.extend(b"]}");
    b
}

fn text(v: &Value) -> SecureText {
    SecureText::from_str(v.as_str().unwrap_or(""))
}

pub fn chat_from_json(bytes: &[u8]) -> Result<Session, VaultError> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| VaultError::Damaged(e.to_string()))?;
    let mut s = Session::new(Mode::Saved);
    s.id = ChatId(v["id"].as_u64().ok_or(VaultError::Damaged("no id".into()))?);
    s.created = v["created"].as_u64().unwrap_or(0);
    s.updated = v["updated"].as_u64().unwrap_or(s.created);
    s.search = v["search"].as_bool().unwrap_or(false);
    s.create = v["create"].as_bool().unwrap_or(false);
    s.knows_voice = v["knows_voice"].as_bool();
    s.talk = v["talk"].as_bool().unwrap_or(false);
    s.perm = v["permissions"].as_str().and_then(crate::files::Perm::from_key).map(crate::files::Perm::kept);
    s.dirs = v["dirs"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).map(PathBuf::from).collect();
    s.voice = v["voice"].as_str().unwrap_or("").to_string();
    s.voice_model = v["voice_model"].as_str().unwrap_or("").to_string();
    let t = |x: &Value| x.as_str().unwrap_or("").to_string();
    s.cast = v["cast"].as_array().into_iter().flatten().take(2).map(|x| crate::session::Actor {
        agent: t(&x["agent"]),
        name: t(&x["name"]),
        part: t(&x["part"]),
        model: t(&x["model"]),
        effort: x["effort"].as_str().and_then(crate::api::Effort::from_label),
        voice: t(&x["voice"]),
        voice_model: t(&x["voice_model"]),
        style: t(&x["style"]),
    }).collect();
    s.compose = Compose::from_key(v["compose"].as_str().unwrap_or(""));
    s.folder = folder_id(&v["folder"]).unwrap_or(0);
    s.thinking = Thinking {
        effort: Effort::from_label(v["thinking"]["effort"].as_str().unwrap_or("")).unwrap_or_default(),
        budget_tokens: v["thinking"]["cap"].as_u64().map(|n| n as u32).filter(|&n| n > 0),
    };
    s.system_prompt = text(&v["system"]);
    s.model = v["model"].as_str().unwrap_or("").to_string();
    s.agent = v["agent"].as_str().unwrap_or("").to_string();
    s.name = v["name"].as_str().unwrap_or("").to_string();
    for c in v["compactions"].as_array().into_iter().flatten() {
        s.compactions.push(Compaction { at: c["at"].as_u64().unwrap_or(0) as usize, summary: text(&c["summary"]) });
    }
    // chats saved before compactions kept their messages: the summary stood for everything before them
    if s.compactions.is_empty() && v["summary"].as_str().is_some_and(|t| !t.is_empty()) {
        s.compactions.push(Compaction { at: 0, summary: text(&v["summary"]) });
    }
    for m in v["messages"].as_array().into_iter().flatten() {
        let role = match m["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            Some("tool") => Role::Tool,
            Some("system") => Role::System,
            _ => continue,
        };
        let mut msg = Message::new(role, "");
        msg.content = text(&m["content"]);
        msg.reasoning = text(&m["reasoning"]);
        msg.note = m["note"].as_str().map(str::to_string);
        msg.stats = m["stats"].as_str().map(str::to_string);
        msg.think_secs = m["think_secs"].as_u64();
        msg.aside = m["aside"].as_str().map(str::to_string);
        msg.tool_name = m["tool"].as_str().unwrap_or("").to_string();
        msg.made = m["made"].as_str().map(SecureText::from_str);
        if m["clip"].is_string() {
            if let Ok(bytes) = unb64(&m["clip"]) {
                let mut raw = SecureBuf::with_capacity(bytes.len());
                raw.extend(&bytes);
                drop(bytes);
                msg.clip = Clip::from_wav(raw).ok();
            }
        }
        for p in m["images"].as_array().into_iter().flatten() {
            if let Ok(bytes) = unb64(&p["data"]) {
                let mut raw = SecureBuf::with_capacity(bytes.len());
                raw.extend(&bytes);
                drop(bytes);
                if let Ok(pic) = attach::from_bytes_as(raw.as_bytes(), p["mime"].as_str() == Some("image/png")) {
                    msg.images.push(pic);
                }
            }
        }
        for x in m["media"].as_array().into_iter().flatten() {
            let locked = |v: &Value| {
                let bytes = unb64(v).ok()?;
                let mut raw = SecureBuf::with_capacity(bytes.len());
                raw.extend(&bytes);
                Some(raw)
            };
            let sound = locked(&x["sound"]).and_then(|w| Clip::from_wav(w).ok()).map(|c| c.wav).filter(|w| !w.is_empty());
            let frames: Vec<Frame> = x["frames"].as_array().into_iter().flatten().filter_map(|f| Some(Frame { at: f["at"].as_f64()?, picture: attach::from_bytes(locked(&f["data"])?.as_bytes()).ok()? })).collect();
            if sound.is_some() || !frames.is_empty() {
                msg.media.push(Media { name: x["name"].as_str().unwrap_or("").to_string(), secs: x["secs"].as_f64().unwrap_or(0.0), sound, frames });
            }
        }
        for c in m["tool_calls"].as_array().into_iter().flatten() {
            msg.tool_calls.push(ToolCall { id: c["id"].as_str().unwrap_or("").into(), name: c["name"].as_str().unwrap_or("").into(), args: text(&c["args"]) });
        }
        for x in m["files"].as_array().into_iter().flatten() {
            msg.files.push(crate::files::TextFile { name: x["name"].as_str().unwrap_or("").to_string(), text: text(&x["text"]) });
        }
        let u = &m["undo"];
        if let (Some(path), Some(mark)) = (u["path"].as_str(), u["mark"].as_str().and_then(|x| u64::from_str_radix(x, 16).ok())) {
            let before = u["before"].is_string().then(|| unb64(&u["before"]).ok()).flatten().map(|b| {
                let mut k = SecureBuf::with_capacity(b.len());
                k.extend(&b);
                k
            });
            // (a copy that can't be read isn't "there was no file": then it can't be undone)
            if before.is_some() || !u["before"].is_string() {
                msg.undo = Some(crate::files::Undo { path: path.into(), before, mark });
            }
        }
        msg.tool_call_id = m["tool_call_id"].as_str().map(str::to_string);
        msg.speaker = m["speaker"].as_str().map(|n| (m["by"].as_str().unwrap_or("").to_string(), n.to_string()));
        for l in m["links"].as_array().into_iter().flatten() {
            msg.links.push(Link { title: l["title"].as_str().unwrap_or("").into(), url: l["url"].as_str().unwrap_or("").into() });
        }
        s.messages.push(msg);
    }
    Ok(s)
}

fn meta_json(s: &Session) -> SecureBuf {
    let mut b = SecureBuf::with_capacity(256);
    b.extend(format!("{{\"updated\":{},\"messages\":{},\"kind\":\"{}\",\"folder\":\"{:016x}\",\"title\":", s.updated, s.messages.len(), s.compose.key(), s.folder).as_bytes());
    json_str(&mut b, &s.title());
    b.push(b'}');
    b
}

impl ChatStore for Vault {
    /// Newest first. Chats in a locked folder that isn't open are left out.
    fn list(&self) -> Vec<ChatSummary> {
        let mut out: Vec<ChatSummary> = self
            .ids()
            .into_iter()
            .filter_map(|id| {
                let meta = self.read_sealed(&self.file(id, "qcm"), META_MAGIC, id).ok()?;
                let v: Value = serde_json::from_slice(meta.as_bytes()).ok()?;
                Some(ChatSummary {
                    id,
                    title: v["title"].as_str().unwrap_or("").to_string(),
                    mode: Mode::Saved,
                    messages: v["messages"].as_u64().unwrap_or(0) as usize,
                    updated: v["updated"].as_u64().unwrap_or(0),
                    // (a folder that's gone, e.g. from a restored copy: the chat shows outside)
                    folder: folder_id(&v["folder"]).filter(|f| self.folder(*f).is_some()).unwrap_or(0),
                    kind: Compose::from_key(v["kind"].as_str().unwrap_or("")),
                })
            })
            .collect();
        out.sort_by(|a, b| b.updated.cmp(&a.updated).then(b.id.cmp(&a.id)));
        out
    }

    fn load(&self, id: ChatId) -> Result<Session, StoreError> {
        let plain = self.read_sealed(&self.file(id, "qcv"), CHAT_MAGIC, id).map_err(|e| match e {
            VaultError::Io(m) if m == "not found" => StoreError::NotFound,
            e => StoreError::Io(e.to_string()),
        })?;
        let s = chat_from_json(plain.as_bytes()).map_err(|e| StoreError::Io(e.to_string()))?;
        if s.id != id {
            return Err(StoreError::Io("a chat file holds another chat".into()));
        }
        Ok(s)
    }

    fn save(&mut self, chat: &Session) -> Result<(), StoreError> {
        if chat.is_empty() {
            return Ok(());
        }
        let io = |e: VaultError| StoreError::Io(e.to_string());
        self.write_chat(chat, "qcv", CHAT_MAGIC, chat_json(chat)).map_err(io)?;
        self.write_chat(chat, "qcm", META_MAGIC, meta_json(chat)).map_err(io)
    }

    fn delete(&mut self, id: ChatId) -> Result<(), StoreError> {
        let (chat, meta) = (self.file(id, "qcv"), self.file(id, "qcm"));
        if !chat.exists() && !meta.exists() {
            return Err(StoreError::NotFound);
        }
        let sounds = self.file(id, "qcs");
        if sounds.exists() {
            shred(&sounds);
        }
        shred(&chat);
        shred(&meta);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("qwenchat-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn sample() -> Session {
        let mut s = Session::new(Mode::Saved);
        s.push_user("What is in this picture? secret-canary-7731");
        s.messages[0].images.push(crate::attach::tests::tiny_picture());
        s.messages[0].media = vec![crate::media::tests::video(2.0), crate::media::said(crate::media::tests::tone(1.0, &[]).as_bytes())];
        let i = s.begin_reply();
        s.messages[i].content.push_str("A red dot.");
        s.messages[i].reasoning.push_str("tiny image");
        s.messages[i].think_secs = Some(3);
        s.messages[i].tool_calls.push(ToolCall { id: "c1".into(), name: "web_search".into(), args: SecureText::from_str("{\"query\":\"q\"}") });
        let mut t = Message::new(Role::Tool, "[1] x");
        t.tool_call_id = Some("c1".into());
        t.links.push(Link { title: "X".into(), url: "https://x.example".into() });
        t.made = Some(SecureText::from_str("/image secret-canary-prompt"));
        let mut wav = SecureBuf::new();
        wav.extend(b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\xc0\x5d\0\0\x80\xbb\0\0\x02\0\x10\0data\x08\0\0\0\x01\0\x02\0\x03\0\x04\0");
        t.clip = Some(Clip::from_wav(wav).unwrap());
        s.messages.push(t);
        s.create = true;
        s.knows_voice = Some(false);
        s.perm = Some(crate::files::Perm::All);
        s.dirs = vec!["/work/my notes".into()];
        s.messages[0].files = vec![crate::files::TextFile { name: "a \"b\".md".into(), text: SecureText::from_str("secret-canary-file") }];
        s.messages[2].undo = Some(crate::files::Undo { path: "/work/my notes/x.md".into(), before: Some({ let mut k = SecureBuf::with_capacity(4); k.extend(b"old\n"); k }), mark: 0x12 });
        s.compose = Compose::Picture;
        s.thinking = Thinking { effort: Effort::High, budget_tokens: Some(500) };
        s.search = true;
        s.compactions.push(Compaction { at: 1, summary: SecureText::from_str("earlier: hello") });
        s.model = "llama:gemma4-12b".into();
        s.agent = "a1".into();
        s
    }

    #[test]
    fn each_protection_round_trips_and_leaks_nothing() {
        for (name, prot, pass) in [("win", Protection::Windows, None), ("pass", Protection::Passphrase, Some("correct horse")), ("both", Protection::Both, Some("correct horse"))] {
            let dir = temp_dir(name);
            let mut v = Vault::create(&dir, prot, pass).unwrap();
            let s = sample();
            v.save(&s).unwrap();
            drop(v);
            // nothing readable on disk
            for e in std::fs::read_dir(dir.join("chats")).unwrap().flatten() {
                let bytes = std::fs::read(e.path()).unwrap();
                assert!(!bytes.windows(b"secret-canary".len()).any(|w| w == b"secret-canary"), "{name}: plaintext on disk");
                assert!(!bytes.windows(4).any(|w| w == b"What"), "{name}: title on disk");
            }
            let vj = std::fs::read_to_string(dir.join("vault.json")).unwrap();
            assert_eq!(Vault::protection_in(&dir), Some(prot));
            if prot.needs_passphrase() {
                assert!(matches!(Vault::unlock(&dir, Some("wrong")), Err(VaultError::WrongPassphrase)), "{name}");
                assert!(matches!(Vault::unlock(&dir, None), Err(VaultError::WrongPassphrase)), "{name}");
                assert!(!vj.contains("correct horse"));
            }
            let v = Vault::unlock(&dir, pass).unwrap();
            let list = v.list();
            assert_eq!(list.len(), 1);
            assert!(list[0].title.starts_with("What is in this picture?"));
            let back = v.load(s.id).unwrap();
            assert_eq!(back.messages.len(), 3);
            assert_eq!(back.messages[0].images.len(), 1);
            assert_eq!((back.messages[0].media.len(), back.messages[0].media[0].name.as_str(), back.messages[0].media[0].secs), (2, "walk.mp4", 2.0));
            assert_eq!(back.messages[0].media[0].frames.iter().map(|f| f.at).collect::<Vec<_>>(), [0.0, 1.0]);
            assert!(back.messages[0].media[1].frames.is_empty() && back.messages[0].media[1].sound.as_ref().unwrap().as_bytes() == s.messages[0].media[1].sound.as_ref().unwrap().as_bytes());
            assert_eq!(back.messages[0].images[0].data.as_bytes(), s.messages[0].images[0].data.as_bytes());
            assert_eq!(back.messages[1].call_subject().as_deref(), Some("q"));
            assert_eq!(back.messages[2].made.as_ref().unwrap().as_str(), "/image secret-canary-prompt");
            // ("Allow all" ends with the chat being closed)
            assert_eq!((back.perm, back.dirs.as_slice()), (Some(crate::files::Perm::Ask), s.dirs.as_slice()));
            assert_eq!((back.messages[0].files[0].name.as_str(), back.messages[0].files[0].text.as_str()), ("a \"b\".md", "secret-canary-file"));
            let u = back.messages[2].undo.as_ref().unwrap();
            assert_eq!((u.path.as_path(), u.before.as_ref().unwrap().as_bytes(), u.mark), (std::path::Path::new("/work/my notes/x.md"), b"old\n".as_slice(), 0x12));
            assert_eq!(back.messages[2].clip.as_ref().unwrap().wav.as_bytes(), s.messages[2].clip.as_ref().unwrap().wav.as_bytes());
            assert!(back.create && back.compose == Compose::Picture);
            assert_eq!(back.messages[2].links[0].url, "https://x.example");
            assert_eq!(back.messages[1].think_secs, Some(3));
            assert_eq!(back.thinking, s.thinking);
            assert!(back.search);
            assert_eq!((back.summary(), back.compactions[0].at), ("earlier: hello", 1));
            assert_eq!((back.model.as_str(), back.agent.as_str()), ("llama:gemma4-12b", "a1"));
            // agents: none yet, then sealed like the chats
            assert!(v.load_agents().unwrap().is_none());
            let mut a = SecureBuf::with_capacity(64);
            a.extend(b"{\"agents\":[{\"name\":\"agent-canary-5521\"}]}");
            v.save_agents(a).unwrap();
            let raw = std::fs::read(dir.join(AGENTS_FILE)).unwrap();
            assert!(!raw.windows(12).any(|w| w == b"agent-canary"), "{name}: agent on disk");
            assert!(String::from_utf8_lossy(v.load_agents().unwrap().unwrap().as_bytes()).contains("agent-canary-5521"));
            Vault::reset(&dir);
            assert!(!dir.join(AGENTS_FILE).exists());
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn chats_from_before_kept_messages_load() {
        let s = chat_from_json(br#"{"v":1,"id":7,"summary":"they said hi","messages":[{"role":"user","content":"next"}]}"#).unwrap();
        assert_eq!((s.summary(), s.context_start(), s.in_context().len()), ("they said hi", 0, 1));
    }

    #[test]
    fn tampering_and_swapping_are_caught_and_change_and_delete_work() {
        let dir = temp_dir("tamper");
        let mut v = Vault::create(&dir, Protection::Passphrase, Some("pw one")).unwrap();
        let a = sample();
        let mut b = sample();
        b.messages[0].content = SecureText::from_str("second chat");
        v.save(&a).unwrap();
        v.save(&b).unwrap();
        // a swapped file doesn't open as the other chat
        let (fa, fb) = (v.file(a.id, "qcv"), v.file(b.id, "qcv"));
        std::fs::copy(&fb, &fa).unwrap();
        assert!(v.load(a.id).is_err());
        // a flipped byte doesn't open
        let mut bytes = std::fs::read(&fb).unwrap();
        let n = bytes.len() - 5;
        bytes[n] ^= 1;
        std::fs::write(&fb, &bytes).unwrap();
        assert!(v.load(b.id).is_err());
        // new protection, same chats
        v.save(&a).unwrap();
        v.change(Protection::Windows, None).unwrap();
        drop(v);
        let mut v = Vault::unlock(&dir, None).unwrap();
        assert_eq!(v.load(a.id).unwrap().messages.len(), 3);
        v.delete(a.id).unwrap();
        assert!(matches!(v.load(a.id), Err(StoreError::NotFound)));
        drop(v);
        Vault::reset(&dir);
        assert!(!Vault::exists_in(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn on_disk(dir: &Path, what: &[u8]) -> bool {
        let files = std::fs::read_dir(dir.join("chats")).unwrap().flatten().map(|e| e.path()).chain([dir.join(AGENTS_FILE), dir.join(FOLDERS_FILE)]);
        files.filter_map(|p| std::fs::read(p).ok()).any(|b| b.windows(what.len()).any(|w| w == what))
    }

    #[test]
    fn encryption_can_be_turned_on_and_off() {
        let dir = temp_dir("plain");
        let mut v = Vault::create(&dir, Protection::None, None).unwrap();
        let s = sample();
        v.save(&s).unwrap();
        let mut a = SecureBuf::new();
        a.extend(b"{\"agents\":[]}");
        v.save_agents(a).unwrap();
        v.put_folder(None, "folder-canary", "").unwrap();
        assert!(on_disk(&dir, b"secret-canary") && on_disk(&dir, b"folder-canary"));
        assert_eq!(Vault::protection_in(&dir), Some(Protection::None));
        drop(v);
        // on
        let mut v = Vault::unlock(&dir, None).unwrap();
        v.change(Protection::Passphrase, Some("correct horse")).unwrap();
        assert!(!on_disk(&dir, b"secret-canary") && !on_disk(&dir, b"folder-canary") && !on_disk(&dir, b"What"));
        assert!(!std::fs::read_dir(dir.join("chats")).unwrap().flatten().any(|e| e.path().extension().is_some_and(|x| x == "old" || x == "tmp")));
        drop(v);
        assert!(Vault::unlock(&dir, None).is_err());
        let v = Vault::unlock(&dir, Some("correct horse")).unwrap();
        assert_eq!((v.load(s.id).unwrap().messages.len(), v.folders().len()), (3, 1));
        // a plain file slipped into an encrypted vault isn't taken
        let path = v.file(s.id, "qcv");
        let sealed = std::fs::read(&path).unwrap();
        std::fs::write(&path, chat_json(&s).as_bytes()).unwrap();
        assert!(v.load(s.id).is_err());
        // but a switch that broke off (the mark is there) is finished at the next start
        v.mark_mixed(true).unwrap();
        drop(v);
        let mut v = Vault::unlock(&dir, Some("correct horse")).unwrap();
        assert!(v.load(s.id).is_ok() && !on_disk(&dir, b"secret-canary"));
        assert!(!std::fs::read_to_string(dir.join("vault.json")).unwrap().contains("mixed"));
        std::fs::write(&path, sealed).unwrap();
        // off
        v.change(Protection::None, None).unwrap();
        assert!(on_disk(&dir, b"secret-canary"));
        drop(v);
        assert_eq!(Vault::unlock(&dir, None).unwrap().list().len(), 1);
        Vault::reset(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sounds_and_folder_agents_follow_their_folder() {
        let dir = temp_dir("sounds");
        let mut v = Vault::create(&dir, Protection::None, None).unwrap();
        let f = v.put_folder(None, "Diary", "").unwrap();
        let mut s = Session::new(Mode::Saved);
        s.push_user("hi");
        let i = s.begin_reply();
        s.messages[i].content.push_str("Hello there.");
        s.messages[i].clip = Some(Clip { wav: crate::clip::from_pcm(&[1, 0, 2, 0], 1, 24_000) });
        s.messages[i].heard = "voice-canary-77".into();
        s.folder = f;
        v.save(&s).unwrap();
        v.save_sounds(&s).unwrap();
        let back = |v: &Vault| {
            let mut c = v.load(s.id).unwrap();
            assert!(c.messages[1].clip.is_none(), "the chat's own file holds no sound");
            v.load_sounds(&mut c);
            (c.messages[1].heard.clone(), c.messages[1].clip.as_ref().map(|c| c.wav.len()))
        };
        assert_eq!(back(&v), ("voice-canary-77".to_string(), Some(48)));
        let agents = || {
            let mut a = SecureBuf::new();
            a.extend(b"{\"agents\":[{\"id\":\"x\",\"name\":\"agent-canary-88\"}]}");
            a
        };
        v.save_folder_agents(f, Some(agents())).unwrap();
        let on_disk = |what: &[u8]| ["chats", "folders"].iter().any(|d| std::fs::read_dir(dir.join(d)).unwrap().flatten().any(|e| std::fs::read(e.path()).unwrap().windows(what.len()).any(|w| w == what)));
        assert!(on_disk(b"voice-canary-77") && on_disk(b"agent-canary-88"), "plain files");
        // a password seals both
        v.set_folder_password(f, Some("1234")).unwrap();
        assert!(!on_disk(b"voice-canary-77") && !on_disk(b"agent-canary-88"));
        assert_eq!(back(&v).1, Some(48));
        assert!(v.load_folder_agents(f).unwrap().is_some());
        // locked: neither can be read, or written
        v.close_folder(f);
        assert!(v.load_folder_agents(f).unwrap().is_none() && v.save_folder_agents(f, Some(agents())).is_err());
        v.open_folder(f, "1234").unwrap();
        v.save_folder_agents(f, Some(agents())).unwrap();
        assert!(!on_disk(b"agent-canary-88"));
        // out of the folder: its sound isn't sealed anymore; without the password the agents aren't either
        v.move_chat(s.id, 0).unwrap();
        assert!(on_disk(b"voice-canary-77") && !on_disk(b"agent-canary-88"));
        v.set_folder_password(f, None).unwrap();
        assert!(on_disk(b"agent-canary-88"));
        // turning encryption on covers both
        v.change(Protection::Passphrase, Some("correct horse")).unwrap();
        assert!(!on_disk(b"voice-canary-77") && !on_disk(b"agent-canary-88"));
        assert_eq!(back(&v).1, Some(48));
        // a changed reply loses its sound; deleting takes the files along
        let mut c = v.load(s.id).unwrap();
        c.messages[1].content.push_str(" More.");
        v.save(&c).unwrap();
        assert_eq!(back(&v).1, None);
        v.delete(s.id).unwrap();
        v.delete_folder(f).unwrap();
        assert!(["chats", "folders"].iter().all(|d| std::fs::read_dir(dir.join(d)).unwrap().next().is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_or_a_password() {
        let dir = std::env::temp_dir().join(format!("qwkchat-either-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut v = Vault::create(&dir, Protection::Windows, None).unwrap();
        assert!(!v.spare && !Vault::has_password(&dir) && !Vault::check_password(&dir, "a long password"));
        let key = v.key.clone();
        v.set_spare(Some("a long password")).unwrap();
        assert!(v.spare && Vault::has_password(&dir));
        // each opens it alone, and a wrong one doesn't
        assert_eq!(Vault::unlock(&dir, None).unwrap().key.as_bytes(), key.as_bytes());
        let w = Vault::unlock(&dir, Some("a long password")).unwrap();
        assert!(w.key.as_bytes() == key.as_bytes() && w.spare && w.protection == Protection::Windows);
        assert!(matches!(Vault::unlock(&dir, Some("another one")), Err(VaultError::WrongPassphrase)));
        assert!(Vault::check_password(&dir, "a long password") && !Vault::check_password(&dir, "another one"));
        // elsewhere, where Windows can't open it, the password still does
        let path = dir.join("vault.json");
        let mut j: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        j["dpapi"] = json!("AAAA");
        std::fs::write(&path, j.to_string()).unwrap();
        assert!(matches!(Vault::unlock(&dir, None), Err(VaultError::Windows(_))) && Vault::unlock(&dir, Some("a long password")).is_ok());
        // and it can go again
        v.set_spare(None).unwrap();
        assert!(!Vault::has_password(&dir) && Vault::unlock(&dir, None).is_ok() && Vault::unlock(&dir, Some("a long password")).is_err());
        assert!(!std::fs::read_to_string(&path).unwrap().contains("wrapped"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_folders() {
        for (name, prot) in [("fold-plain", Protection::None), ("fold-win", Protection::Windows)] {
            let dir = temp_dir(name);
            let mut v = Vault::create(&dir, prot, None).unwrap();
            let mut s = sample();
            let f = v.put_folder(None, "Diary", "a1").unwrap();
            s.folder = f;
            v.save(&s).unwrap();
            let mut other = sample();
            other.messages[0].content = SecureText::from_str("outside");
            other.compose = Compose::Chat;
            v.save(&other).unwrap();
            assert_eq!(v.list().iter().filter(|c| c.folder == f && c.kind == Compose::Picture).count(), 1);
            // locking it seals what's in it, titles too
            v.set_folder_password(f, Some("1234")).unwrap();
            assert!(!on_disk(&dir, b"secret-canary-7731"), "{name}");
            assert!(v.folder_open(f) && v.load(s.id).is_ok());
            v.close_folder(f);
            assert!(!v.folder_open(f) && v.load(s.id).is_err());
            assert_eq!((v.list().len(), v.locked_count(f)), (1, 1));
            assert!(v.save(&s).is_err() && v.move_chat(other.id, f).is_err(), "nothing goes into a closed folder");
            drop(v);
            let mut v = Vault::unlock(&dir, None).unwrap();
            assert!(v.folder(f).unwrap().locked() && !v.folder_open(f));
            assert!(matches!(v.open_folder(f, "12345"), Err(VaultError::WrongPassphrase)));
            v.open_folder(f, "1234").unwrap();
            assert_eq!(v.list().len(), 2);
            // turning encryption on or off leaves it alone
            v.change(if prot == Protection::None { Protection::Windows } else { Protection::None }, None).unwrap();
            assert!(v.load(s.id).is_ok() && !on_disk(&dir, b"secret-canary-7731"));
            v.change(prot, None).unwrap();
            // in, out, and a new password
            v.move_chat(other.id, f).unwrap();
            assert_eq!(locked_by(&std::fs::read(v.file(other.id, "qcv")).unwrap()), Some(f));
            v.move_chat(other.id, 0).unwrap();
            assert_eq!(locked_by(&std::fs::read(v.file(other.id, "qcm")).unwrap()), None);
            v.set_folder_password(f, Some("a much longer password than before")).unwrap();
            v.close_folder(f);
            assert!(v.open_folder(f, "1234").is_err());
            v.open_folder(f, "a much longer password than before").unwrap();
            // a swapped file doesn't open as another chat
            std::fs::copy(v.file(s.id, "qcv"), v.file(other.id, "qcv")).unwrap();
            assert!(v.load(other.id).is_err());
            v.save(&other).unwrap();
            // the password taken away
            v.set_folder_password(f, None).unwrap();
            v.close_folder(f);
            assert!(v.load(s.id).is_ok() && !v.folder(f).unwrap().locked());
            // an open folder's chats survive it; a closed one's don't
            v.delete_folder(f).unwrap();
            assert_eq!((v.list().len(), v.load(s.id).unwrap().folder), (2, 0));
            let g = v.put_folder(None, "Gone", "").unwrap();
            v.move_chat(s.id, g).unwrap();
            v.set_folder_password(g, Some("pass")).unwrap();
            v.close_folder(g);
            v.delete_folder(g).unwrap();
            assert_eq!((v.list().len(), v.folders().len()), (1, 0));
            assert!(matches!(v.load(s.id), Err(StoreError::NotFound)));
            Vault::reset(&dir);
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }

    fn chat_in(v: &mut Vault, folder: u64) -> Session {
        let mut s = Session::new(Mode::Saved);
        s.push_user("canary-text hello");
        s.folder = folder;
        v.save(&s).unwrap();
        s
    }

    /// Another program has the file open and shares it with nobody. (On Linux nothing can hold a file like that.)
    #[cfg(windows)]
    fn hold(p: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(p).unwrap()
    }

    fn mixed_mark(dir: &Path) -> bool {
        std::fs::read_to_string(dir.join("vault.json")).unwrap().contains("mixed")
    }

    #[cfg(windows)]
    #[test]
    fn a_busy_file_never_loses_its_key() {
        for ext in ["qcv", "qcm"] {
            // off: nothing changes, and it works once the file is free
            let dir = temp_dir(&format!("busy-off-{ext}"));
            let mut v = Vault::create(&dir, Protection::Windows, None).unwrap();
            let s = chat_in(&mut v, 0);
            let held = hold(&v.file(s.id, ext));
            assert!(v.change(Protection::None, None).is_err());
            assert!(v.protection == Protection::Windows && !on_disk(&dir, b"canary") && !mixed_mark(&dir));
            drop(held);
            drop(v);
            let mut v = Vault::unlock(&dir, None).unwrap();
            assert!(v.load(s.id).is_ok());
            v.change(Protection::None, None).unwrap();
            assert!(v.load(s.id).is_ok() && v.list().len() == 1);
            // on: it's said, everything still opens, and the next start finishes it
            let held = hold(&v.file(s.id, ext));
            assert!(v.change(Protection::Windows, None).is_err());
            assert!(mixed_mark(&dir));
            drop(held);
            assert!(v.load(s.id).is_ok() && v.list().len() == 1);
            // (another password or protection in between keeps the mark)
            v.set_spare(Some("a long password")).unwrap();
            v.change(Protection::Windows, None).unwrap();
            assert!(mixed_mark(&dir) && on_disk(&dir, b"canary"));
            drop(v);
            let v = Vault::unlock(&dir, None).unwrap();
            assert!(v.load(s.id).is_ok() && !on_disk(&dir, b"canary") && !mixed_mark(&dir));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_damaged_file_keeps_the_key() {
        let dir = temp_dir("damaged-off");
        let mut v = Vault::create(&dir, Protection::Windows, None).unwrap();
        let (a, b) = (chat_in(&mut v, 0), chat_in(&mut v, 0));
        let path = v.file(b.id, "qcv");
        std::fs::write(&path, b"QCV1 not really").unwrap();
        let e = v.change(Protection::None, None).unwrap_err().to_string();
        assert!(e.contains(&file_name(&path)), "{e}");
        assert!(v.protection == Protection::Windows && v.load(a.id).is_ok() && !on_disk(&dir, b"canary"));
        std::fs::remove_file(&path).unwrap();
        v.change(Protection::None, None).unwrap();
        assert!(v.load(a.id).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_folders_key_stays_while_a_chat_needs_it() {
        for ext in ["qcv", "qcm"] {
            let dir = temp_dir(&format!("busy-folder-{ext}"));
            let mut v = Vault::create(&dir, Protection::None, None).unwrap();
            let f = v.put_folder(None, "F", "").unwrap();
            let s = chat_in(&mut v, f);
            v.set_folder_password(f, Some("1234")).unwrap();
            let held = hold(&v.file(s.id, ext));
            assert!(v.set_folder_password(f, None).is_err() && v.delete_folder(f).is_err());
            drop(held);
            assert!(v.folder(f).unwrap().locked() && v.load(s.id).is_ok() && !on_disk(&dir, b"canary"));
            // one that doesn't open keeps it as well
            let sealed = std::fs::read(v.file(s.id, "qcv")).unwrap();
            std::fs::write(v.file(s.id, "qcv"), &sealed[..sealed.len() - 1]).unwrap();
            assert!(v.set_folder_password(f, None).is_err() && v.delete_folder(f).is_err() && v.folder(f).unwrap().locked());
            std::fs::write(v.file(s.id, "qcv"), &sealed).unwrap();
            // a chat without its title isn't forgotten when the folder goes
            std::fs::remove_file(v.file(s.id, "qcm")).unwrap();
            v.delete_folder(f).unwrap();
            assert!(v.load(s.id).unwrap().folder == 0 && v.list().len() == 1);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn an_interrupted_replacement_is_put_right() {
        // (`shared`: the names versions up to 0.1.0 gave the leftovers)
        for shared in [true, false] {
            for mixed in [true, false] {
                for ext in ["qcv", "qcm", "qcs"] {
                    let dir = temp_dir(&format!("crash-{shared}-{mixed}-{ext}"));
                    let mut v = Vault::create(&dir, Protection::None, None).unwrap();
                    let s = chat_in(&mut v, 0);
                    std::fs::write(v.file(s.id, "qcs"), b"{\"sounds\":[]}").unwrap();
                    v.key = Vault::new_key();
                    v.protection = Protection::Windows;
                    v.write_head(Protection::Windows, None, mixed).unwrap();
                    let p = v.file(s.id, ext);
                    if !mixed {
                        // everything else was done; an old version then took the mark away
                        v.rewrite_all(true).unwrap();
                        std::fs::write(&p, v.read_sealed(&p, match ext { "qcv" => CHAT_MAGIC, "qcm" => META_MAGIC, _ => SOUNDS_MAGIC }, s.id).unwrap().as_bytes()).unwrap();
                    }
                    let (old, tmp) = if shared { (p.with_extension("old"), p.with_extension("tmp")) } else { (beside(&p, "old"), beside(&p, "tmp")) };
                    std::fs::write(&tmp, b"sealed").unwrap();
                    std::fs::rename(&p, &old).unwrap();
                    drop(v);
                    let v = Vault::unlock(&dir, None).unwrap();
                    let what = format!("shared={shared} mixed={mixed} {ext}");
                    assert!(v.load(s.id).is_ok() && v.list().len() == 1 && p.exists(), "{what}");
                    assert!(!old.exists() && !on_disk(&dir, b"canary") && !mixed_mark(&dir), "{what}");
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
        // the folders' list, by its old name
        let dir = temp_dir("crash-folders");
        let mut v = Vault::create(&dir, Protection::None, None).unwrap();
        v.put_folder(None, "F", "").unwrap();
        std::fs::rename(dir.join(FOLDERS_FILE), dir.join("folders.old")).unwrap();
        drop(v);
        assert_eq!(Vault::unlock(&dir, None).unwrap().folders().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_name_isnt_overwritten() {
        // stopped after the second name was made: both are the same file
        let dir = temp_dir("linked");
        let mut v = Vault::create(&dir, Protection::None, None).unwrap();
        let s = chat_in(&mut v, 0);
        let p = v.file(s.id, "qcv");
        std::fs::hard_link(&p, beside(&p, "old")).unwrap();
        drop(v);
        let v = Vault::unlock(&dir, None).unwrap();
        assert!(v.load(s.id).is_ok() && !beside(&p, "old").exists());
        // and a finished write that wasn't put in place is taken, a broken one isn't
        std::fs::rename(&p, beside(&p, "tmp")).unwrap();
        drop(v);
        let v = Vault::unlock(&dir, None).unwrap();
        assert!(v.load(s.id).is_ok());
        std::fs::write(v.dir.join("chats").join("00000000000000aa.qcv.tmp"), b"{\"half").unwrap();
        drop(v);
        let v = Vault::unlock(&dir, None).unwrap();
        assert_eq!((v.list().len(), std::fs::read_dir(dir.join("chats")).unwrap().count()), (1, 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_visitor_leaves_a_half_done_vault_alone() {
        let dir = temp_dir("visit");
        let mut v = Vault::create(&dir, Protection::Windows, None).unwrap();
        let s = chat_in(&mut v, 0);
        assert!(Vault::visit(&dir, |v| v.load(s.id).is_ok()).unwrap());
        // the saved chats' window is turning encryption off
        v.mark_mixed(true).unwrap();
        v.rewrite_all(false).unwrap();
        assert!(Vault::visit(&dir, |_| ()).is_err());
        assert!(on_disk(&dir, b"canary"), "nothing was sealed again");
        v.write_head(Protection::None, None, false).unwrap();
        drop(v);
        assert!(Vault::unlock(&dir, None).unwrap().load(s.id).is_ok());
        // and while it works, others wait (a mutex belongs to its thread)
        let claim = Claim::take(&dir, Duration::from_secs(1)).unwrap();
        let d = dir.clone();
        assert!(std::thread::spawn(move || Vault::visit(&d, |_| ()).is_err()).join().unwrap());
        drop(claim);
        assert!(Vault::visit(&dir, |_| ()).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shredding_writes_over_the_file_itself() {
        let dir = temp_dir("shred");
        std::fs::create_dir_all(&dir).unwrap();
        let (p, q) = (dir.join("a"), dir.join("b"));
        std::fs::write(&p, vec![7u8; 200_000]).unwrap();
        // (a handle from before sees what became of the file's own blocks)
        #[cfg(windows)]
        let mut f = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new().read(true).share_mode(7).open(&p).unwrap()
        };
        #[cfg(unix)]
        let mut f = std::fs::File::open(&p).unwrap();
        shred(&p);
        let mut now = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut now).unwrap();
        assert!(now.len() == 200_000 && now.iter().filter(|b| **b == 7).count() < 5_000);
        drop(f);
        assert!(!p.exists());
        // a file with another name stays as it is there
        std::fs::write(&p, b"keep me").unwrap();
        std::fs::hard_link(&p, &q).unwrap();
        shred(&p);
        assert!(!p.exists() && std::fs::read(&q).unwrap() == b"keep me");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
