//! Encrypted passwords of `settings.xml` (`mvn --encrypt-password`):
//! `DefaultSecDispatcher` and `PBECipher` of plexus-sec-dispatcher.

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

/// The password the master password of `settings-security.xml` is encrypted with.
const MASTER: &str = "settings.security";

/// The encrypted part of `text`: a comment may surround the braces.
fn encrypted(text: &str) -> Option<&str> {
    static DECORATED: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"(?s)^.*?[^\\]?\{(.*?[^\\])\}.*$").unwrap());
    Some(DECORATED.captures(text)?.get(1)?.as_str())
}

/// `text` itself unless it is encrypted with the user's master password.
pub fn decrypt(text: &str) -> Result<String> {
    if encrypted(text).is_none() {
        return Ok(text.to_owned());
    }
    let file = super::eclipse::dirs_home().context("no home folder")?.join(".m2/settings-security.xml");
    decrypt_with(text, &file)
}

fn decrypt_with(text: &str, security: &Path) -> Result<String> {
    let Some(secret) = encrypted(text) else { return Ok(text.to_owned()) };
    if secret.starts_with('[') {
        bail!("passwords of other decryptors are not supported");
    }
    decipher(secret, &master(security)?)
}

/// The master password, following `<relocation>`.
fn master(file: &Path) -> Result<String> {
    let mut file = file.to_path_buf();
    for _ in 0..10 {
        let xml = std::fs::read_to_string(&file).with_context(|| format!("cannot read {}", file.display()))?;
        let doc = roxmltree::Document::parse(&xml)?;
        let value = |tag: &str| doc.root_element().children().find(|n| n.has_tag_name(tag))
            .and_then(|n| n.text()).map(str::trim).filter(|t| !t.is_empty());
        if let Some(relocation) = value("relocation") {
            file = url::Url::parse(relocation).ok().and_then(|u| u.to_file_path().ok()).unwrap_or_else(|| PathBuf::from(relocation));
            continue;
        }
        let master = value("master").context("settings-security.xml has no master password")?;
        return decipher(encrypted(master).unwrap_or(master), MASTER);
    }
    bail!("settings-security.xml is relocated in a circle")
}

/// Salt (8 bytes), length of the random padding (1 byte), AES-128-CBC data and
/// the padding. Key and initialization vector are SHA-256(password + salt).
fn decipher(secret: &str, password: &str) -> Result<String> {
    let bytes = base64(secret).context("not Base64")?;
    if bytes.len() < 9 {
        bail!("too short");
    }
    let (salt, rest) = bytes.split_at(8);
    let data = rest[1..].len().checked_sub(usize::from(rest[0])).map(|end| &rest[1..1 + end]).context("too short")?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(password.as_bytes());
    context.update(salt);
    let digest = context.finish();
    let (key, iv) = digest.as_ref().split_at(16);
    let plain = cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv).map_err(|e| anyhow::anyhow!("{e}"))?
        .decrypt_padded_vec_mut::<Pkcs7>(data)
        .map_err(|_| anyhow::anyhow!("the master password does not match"))?;
    Ok(String::from_utf8(plain)?)
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut buffer, mut bits) = (0u32, 0);
    for c in text.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        buffer = buffer << 6 | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Written by Maven 3.9.16.
    const SECURITY: &str = "{pfaRRt2BRJMH774ODGH6TQXsX8zaCeR3vJUz9n2O11s=}";
    const PASSWORD: &str = "{jW6BEqJTnuwHyK4KDPHbOL5hIXRgMJv4jjOIon1CUZM=}";

    #[test]
    fn passwords_encrypted_by_maven_are_decrypted() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.xml");
        std::fs::write(&real, format!("<settingsSecurity><master>{SECURITY}</master></settingsSecurity>")).unwrap();
        let file = dir.path().join("settings-security.xml");
        std::fs::write(&file, format!("<settingsSecurity><relocation>{}</relocation></settingsSecurity>", real.display())).unwrap();
        assert_eq!("p\u{e4}ss w@rd:1", decrypt_with(PASSWORD, &file).unwrap());
        assert_eq!("p\u{e4}ss w@rd:1", decrypt_with(&format!("expires soon {PASSWORD} really"), &file).unwrap());
        assert_eq!("plain", decrypt_with("plain", &file).unwrap());
        assert!(decrypt_with(PASSWORD, &dir.path().join("absent.xml")).is_err());
        assert!(decrypt_with("{AAAA}", &file).is_err());
    }
}
