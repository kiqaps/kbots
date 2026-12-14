use std::path::Path;

use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::error::{CoreError, Result};

const NONCE_LEN: usize = 12;
const KEY_LEN: usize = 32;

/// AEAD secret cipher backed by ChaCha20-Poly1305 using a 32-byte master key.
#[derive(Clone)]
pub struct SecretCipher {
    key: [u8; KEY_LEN],
}

impl std::fmt::Debug for SecretCipher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretCipher")
            .field("key", &"<redacted>")
            .finish()
    }
}

impl SecretCipher {
    pub fn from_bytes(key: [u8; KEY_LEN]) -> Self {
        Self { key }
    }

    pub fn generate() -> Self {
        let mut key = [0u8; KEY_LEN];
        rand::rngs::OsRng.fill_bytes(&mut key);
        Self { key }
    }

    pub fn from_encoded_str(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        if trimmed.len() == KEY_LEN * 2
            && let Ok(bytes) = hex::decode(trimmed)
            && bytes.len() == KEY_LEN
        {
            let mut key = [0u8; KEY_LEN];
            key.copy_from_slice(&bytes);
            return Ok(Self { key });
        }
        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed)
            && bytes.len() == KEY_LEN
        {
            let mut key = [0u8; KEY_LEN];
            key.copy_from_slice(&bytes);
            return Ok(Self { key });
        }
        Err(CoreError::Crypto(
            "invalid KBOTS_MASTER_KEY: expected 64 hex chars or 32-byte base64".to_string(),
        ))
    }

    /// Loads `KBOTS_MASTER_KEY` from env if set; otherwise loads or generates `<data_dir>/master.key`
    /// with `0600` permissions on Unix. Fails loudly if an existing key file is corrupted.
    pub fn load_or_create(data_dir: &Path) -> Result<Self> {
        if let Ok(env_key) = std::env::var("KBOTS_MASTER_KEY")
            && !env_key.trim().is_empty()
        {
            return Self::from_encoded_str(&env_key);
        }

        let key_path = data_dir.join("master.key");
        if key_path.exists() {
            let content = std::fs::read_to_string(&key_path).map_err(|e| {
                CoreError::Crypto(format!(
                    "failed to read master key '{}': {e}",
                    key_path.display()
                ))
            })?;
            return Self::from_encoded_str(&content);
        }

        std::fs::create_dir_all(data_dir).map_err(|e| {
            CoreError::Crypto(format!(
                "failed to create data dir '{}': {e}",
                data_dir.display()
            ))
        })?;

        let cipher = Self::generate();
        let encoded = hex::encode(cipher.key);
        write_key_file(&key_path, &encoded)?;
        Ok(cipher)
    }

    pub fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let aead = ChaCha20Poly1305::new(Key::from_slice(&self.key));
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rand::rngs::OsRng.fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = aead
            .encrypt(nonce, plaintext)
            .map_err(|_| CoreError::Crypto("AEAD encryption failed".to_string()))?;
        let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub fn decrypt(&self, blob: &[u8]) -> Result<Vec<u8>> {
        if blob.len() <= NONCE_LEN {
            return Err(CoreError::Crypto("ciphertext blob too short".to_string()));
        }
        let aead = ChaCha20Poly1305::new(Key::from_slice(&self.key));
        let nonce = Nonce::from_slice(&blob[..NONCE_LEN]);
        aead.decrypt(nonce, &blob[NONCE_LEN..]).map_err(|_| {
            CoreError::Crypto("AEAD decryption failed (invalid key or tampered data)".to_string())
        })
    }

    pub fn encrypt_str(&self, s: &str) -> Result<Vec<u8>> {
        self.encrypt(s.as_bytes())
    }

    pub fn decrypt_str(&self, blob: &[u8]) -> Result<String> {
        let bytes = self.decrypt(blob)?;
        String::from_utf8(bytes)
            .map_err(|e| CoreError::Crypto(format!("decrypted secret is not valid UTF-8: {e}")))
    }

    pub fn encrypt_json(&self, val: &serde_json::Value) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(val)
            .map_err(|e| CoreError::Crypto(format!("serialize failed: {e}")))?;
        self.encrypt(&bytes)
    }

    pub fn decrypt_json(&self, blob: &[u8]) -> Result<serde_json::Value> {
        let bytes = self.decrypt(blob)?;
        serde_json::from_slice(&bytes)
            .map_err(|e| CoreError::Crypto(format!("deserialize secret JSON failed: {e}")))
    }
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn generate_random_token(prefix: &str, bytes_len: usize) -> String {
    let mut raw = vec![0u8; bytes_len];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    format!("{prefix}{}", hex::encode(raw))
}

fn write_key_file(path: &Path, encoded: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| {
                CoreError::Crypto(format!(
                    "failed to create key file '{}': {e}",
                    path.display()
                ))
            })?;
        f.write_all(encoded.as_bytes())
            .map_err(|e| CoreError::Crypto(format!("failed to write key file: {e}")))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, encoded)
            .map_err(|e| CoreError::Crypto(format!("failed to write key file: {e}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aead_roundtrip_and_tamper_detection() {
        let cipher = SecretCipher::generate();
        let blob = cipher.encrypt_str("super-secret-token").unwrap();
        let plain = cipher.decrypt_str(&blob).unwrap();
        assert_eq!(plain, "super-secret-token");

        // Tamper detection
        let mut tampered = blob.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        assert!(cipher.decrypt_str(&tampered).is_err());

        // Wrong key detection
        let other = SecretCipher::generate();
        assert!(other.decrypt_str(&blob).is_err());
    }

    #[test]
    fn master_key_file_creation_reload_and_corruption_error() {
        let dir = tempfile::tempdir().unwrap();
        let c1 = SecretCipher::load_or_create(dir.path()).unwrap();
        let blob = c1.encrypt_str("hello").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::metadata(dir.path().join("master.key"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(perms, 0o600);
        }

        let c2 = SecretCipher::load_or_create(dir.path()).unwrap();
        assert_eq!(c2.decrypt_str(&blob).unwrap(), "hello");

        // Corrupted key file must produce a clear error
        std::fs::write(dir.path().join("master.key"), "not-a-valid-key").unwrap();
        assert!(SecretCipher::load_or_create(dir.path()).is_err());
    }
}
