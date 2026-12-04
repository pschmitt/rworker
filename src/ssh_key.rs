//! SSH public keys a client may hand to a worker.

use base64::{Engine, engine::general_purpose::STANDARD};

/// An `ssh-ed25519` or `ssh-rsa` key on a single line, with a well-formed key blob.
pub(crate) fn valid_extra_public_key(key: &str) -> bool {
    if key.len() > 4096 || key.contains(['\r', '\n', '\0']) {
        return false;
    }
    let mut fields = key.split_ascii_whitespace();
    let Some(kind @ ("ssh-ed25519" | "ssh-rsa")) = fields.next() else {
        return false;
    };
    let Some(mut data) = fields.next().and_then(|s| STANDARD.decode(s).ok()) else {
        return false;
    };
    fn part(data: &mut Vec<u8>) -> Option<Vec<u8>> {
        let length = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        if length > data.len().checked_sub(4)? {
            return None;
        }
        data.drain(..4);
        Some(data.drain(..length).collect())
    }
    if part(&mut data).as_deref() != Some(kind.as_bytes()) {
        return false;
    }
    let valid = match kind {
        "ssh-ed25519" => part(&mut data).is_some_and(|key| key.len() == 32),
        "ssh-rsa" => {
            part(&mut data).is_some_and(|e| !e.is_empty())
                && part(&mut data).is_some_and(|n| !n.is_empty())
        }
        _ => false,
    };
    valid && data.is_empty()
}
