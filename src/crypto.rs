//! AES-GCM + raw deflate, byte-compatible with `seal()`/`unseal()` in docs/index.html.

use std::io::{Read, Write};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit};
use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde_json::Value;

pub fn b64u(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

pub struct SecretBox(Aes256Gcm);

impl SecretBox {
    pub fn new(key: &[u8; 32]) -> Self {
        Self(Aes256Gcm::new_from_slice(key).expect("32-byte key"))
    }

    pub fn seal(&self, value: &Value, aad: &str) -> String {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(value.to_string().as_bytes()).expect("in-memory write");
        let packed = enc.finish().expect("in-memory write");
        let iv: [u8; 12] = rand::random();
        let ct = self
            .0
            .encrypt(&iv.into(), Payload { msg: &packed, aad: aad.as_bytes() })
            .expect("AES-GCM encryption");
        let mut out = iv.to_vec();
        out.extend_from_slice(&ct);
        b64u(&out)
    }

    pub fn unseal(&self, text: &str, aad: &str) -> Result<Value> {
        let raw = URL_SAFE_NO_PAD.decode(text.trim().trim_end_matches('='))?;
        if raw.len() < 12 + 16 {
            return Err(anyhow!("message too short"));
        }
        let iv: [u8; 12] = raw[..12].try_into().unwrap();
        let packed = self
            .0
            .decrypt(&iv.into(), Payload { msg: &raw[12..], aad: aad.as_bytes() })
            .map_err(|_| anyhow!("decryption failed"))?;
        let mut json = String::new();
        DeflateDecoder::new(&packed[..]).read_to_string(&mut json).context("inflate")?;
        Ok(serde_json::from_str(&json)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let b = SecretBox::new(&[7; 32]);
        let v = serde_json::json!({"type": "offer", "sdp": "v=0"});
        let s = b.seal(&v, "to-desktop");
        assert_eq!(b.unseal(&s, "to-desktop").unwrap(), v);
        assert!(b.unseal(&s, "to-phone").is_err());
    }
}
