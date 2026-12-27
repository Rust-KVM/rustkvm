use anyhow::{Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

const KEY_TYPES: &[&str] = &[
    "ssh-rsa",
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

/// Checks an `authorized_keys` text. Every line has to be a usable key: sshd
/// skips a bad line silently, so accepting it would report a key as saved
/// that never works.
pub fn validate_ssh_keys(keys: &str) -> Result<()> {
    let mut found = false;
    for (index, line) in keys.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        validate_key(line).map_err(|e| anyhow!("SSH key on line {}: {e}", index + 1))?;
        found = true;
    }
    if !found {
        bail!("no SSH public key found");
    }
    Ok(())
}

fn validate_key(line: &str) -> Result<()> {
    let mut fields = line.split_whitespace();
    let key_type = fields.next().unwrap_or_default();
    if !KEY_TYPES.contains(&key_type) {
        bail!("unsupported key type: {key_type}");
    }
    let Some(blob) = fields.next() else { bail!("the key itself is missing after {key_type}") };
    let Ok(blob) = STANDARD.decode(blob) else { bail!("the key is not valid base64") };

    // The blob is a list of length-prefixed fields, the first one repeating
    // the type; a key cut short while copying ends inside a field.
    let mut rest = blob.as_slice();
    let mut count = 0;
    while !rest.is_empty() {
        let field = rest
            .split_first_chunk::<4>()
            .and_then(|(len, tail)| tail.split_at_checked(u32::from_be_bytes(*len) as usize));
        let Some((field, tail)) = field else { bail!("the key is incomplete") };
        if count == 0 && field != key_type.as_bytes() {
            bail!("the key does not match its type {key_type}");
        }
        count += 1;
        rest = tail;
    }
    if count < 2 {
        bail!("the key is incomplete");
    }
    Ok(())
}
