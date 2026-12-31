//! Keeping a key for this user, as Windows' DPAPI does there: a random key is in the desktop's keyring (GNOME Keyring,
//! KWallet), which opens at sign-in, and what's given here is encrypted with it.
//!
//! Unlike QwkTray's settings, chats have no fallback for a desktop without a keyring: a key in a file beside them would
//! protect nothing, so that's an error, and a passphrase is the way there.

use std::collections::HashMap;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zeroize::Zeroize;

use crate::secure::SecureBuf;

const NAME: &str = "org.freedesktop.secrets";
const ROOT: &str = "/org/freedesktop/secrets";
const NONCE: usize = 24;
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn proxy<'a>(c: &Connection, path: &'a str, interface: &'a str) -> zbus::Result<Proxy<'a>> {
    Proxy::new(c, NAME, path, interface)
}

fn failed(why: &str) -> zbus::Error {
    zbus::Error::Failure(why.into())
}

/// Let the desktop ask its question (to unlock the keyring, say), and wait for the answer.
fn prompt(c: &Connection, path: &ObjectPath) -> zbus::Result<()> {
    if path.as_str() == "/" {
        return Ok(());
    }
    let p = proxy(c, path.as_str(), "org.freedesktop.Secret.Prompt")?;
    let mut done = p.receive_signal("Completed")?;
    p.call_method("Prompt", &(""))?;
    let m = done.next().ok_or_else(|| failed("no answer"))?;
    let (dismissed, _): (bool, OwnedValue) = m.body().deserialize()?;
    if dismissed { Err(failed("the keyring wasn't unlocked")) } else { Ok(()) }
}

/// The key in the keyring. `make`: put one there if there's none.
fn key(make: bool) -> zbus::Result<SecureBuf> {
    let c = Connection::session()?;
    let service = proxy(&c, ROOT, "org.freedesktop.Secret.Service")?;
    let (_, session): (OwnedValue, OwnedObjectPath) = service.call("OpenSession", &("plain", Value::from("")))?;
    let attributes = HashMap::from([("application", "qwkchat"), ("purpose", "saved chats")]);
    let (open, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = service.call("SearchItems", &(&attributes,))?;
    let item = match (open.into_iter().next(), locked.into_iter().next()) {
        (Some(i), _) => Some(i),
        (None, Some(i)) => {
            let (_, p): (Vec<OwnedObjectPath>, OwnedObjectPath) = service.call("Unlock", &(vec![&i],))?;
            prompt(&c, &p)?;
            Some(i)
        }
        _ => None,
    };
    let mut out = SecureBuf::with_capacity(32);
    if let Some(i) = item {
        let (mut secret,): (Secret,) = proxy(&c, i.as_str(), "org.freedesktop.Secret.Item")?.call_method("GetSecret", &(&session,))?.body().deserialize()?;
        out.extend(&secret.2);
        secret.2.zeroize();
        return if out.len() == 32 { Ok(out) } else { Err(failed("the key in the keyring is damaged")) };
    }
    if !make {
        return Err(failed("its key isn't in the keyring any more"));
    }
    let mut new = [0u8; 32];
    getrandom::fill(&mut new).map_err(|_| failed("no random numbers"))?;
    out.extend(&new);
    let home: OwnedObjectPath = service.call("ReadAlias", &("default",))?;
    let (home, p) = if home.as_str() == "/" {
        // (none was ever made, as on a fresh account without a password at sign-in: the desktop asks for one)
        return Err(failed("there's no keyring yet: open Passwords and Keys once, and make one called Login"));
    } else {
        let (_, p): (Vec<OwnedObjectPath>, OwnedObjectPath) = service.call("Unlock", &(vec![&home],))?;
        (home, p)
    };
    prompt(&c, &p)?;
    let about: HashMap<&str, Value> =
        HashMap::from([("org.freedesktop.Secret.Item.Label", Value::from("QwkChat saved chats")), ("org.freedesktop.Secret.Item.Attributes", Value::from(attributes))]);
    let secret = (&session, Vec::<u8>::new(), new.to_vec(), "application/octet-stream");
    let r: zbus::Result<(OwnedObjectPath, OwnedObjectPath)> = proxy(&c, home.as_str(), "org.freedesktop.Secret.Collection")?.call("CreateItem", &(about, secret, true));
    new.zeroize();
    prompt(&c, &r?.1)?;
    Ok(out)
}

/// The tests have a key of their own, and leave the user's keyring alone.
#[cfg(test)]
fn usual_key(_make: bool) -> Result<SecureBuf, String> {
    let mut k = SecureBuf::with_capacity(32);
    k.extend(&[7u8; 32]);
    Ok(k)
}

#[cfg(not(test))]
fn usual_key(make: bool) -> Result<SecureBuf, String> {
    key(make).map_err(|e| match e {
        zbus::Error::Failure(why) => why,
        // (no such service, or no session at all)
        zbus::Error::MethodError(..) | zbus::Error::InputOutput(_) | zbus::Error::Address(_) => "this desktop has no keyring that answers".into(),
        e => e.to_string(),
    })
}

/// Encrypt (`protect`) or decrypt for this user. `what` goes in as well: the same has to be given to open it.
pub fn dpapi(data: &[u8], what: &[u8], protect: bool) -> Result<SecureBuf, String> {
    let bad = || "it isn't what this keyring's key made".to_string();
    let (nonce, body) = if protect { (&[][..], data) } else { data.split_at_checked(NONCE).ok_or_else(bad)? };
    let key = usual_key(protect)?;
    let c = XChaCha20Poly1305::new_from_slice(key.as_bytes()).map_err(|_| bad())?;
    let mut out = SecureBuf::with_capacity(data.len() + NONCE + 16);
    let mut made = if protect {
        let mut n = [0u8; NONCE];
        getrandom::fill(&mut n).map_err(|e| e.to_string())?;
        out.extend(&n);
        c.encrypt(XNonce::from_slice(&n), Payload { msg: body, aad: what }).map_err(|_| bad())?
    } else {
        c.decrypt(XNonce::from_slice(nonce), Payload { msg: body, aad: what }).map_err(|_| bad())?
    };
    out.extend(&made);
    made.zeroize();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_what_it_made() {
        let a = dpapi(b"a key", b"vault", true).unwrap();
        assert_ne!(a.as_bytes(), dpapi(b"a key", b"vault", true).unwrap().as_bytes(), "different each time");
        assert_eq!(dpapi(a.as_bytes(), b"vault", false).unwrap().as_bytes(), b"a key");
        assert!(dpapi(a.as_bytes(), b"else", false).is_err() && dpapi(b"short", b"vault", false).is_err());
    }

    /// With the real keyring: `cargo test the_real_keyring -- --ignored` in a session that has one.
    #[test]
    #[ignore = "uses the user's keyring"]
    fn the_real_keyring() {
        let (a, b) = (key(true).unwrap(), key(false).unwrap());
        assert!(a.len() == 32 && a.as_bytes() == b.as_bytes());
    }
}
