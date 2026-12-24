use std::{
    fs::OpenOptions,
    io::Read,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
use subtle::ConstantTimeEq;

const TOKEN_BYTES: usize = 64;
const PREFIX: &str = "Bearer ";

/// Operator-provisioned 32-byte random token, as lowercase hex. No Debug or
/// serialization implementation; the wire value is always marked sensitive.
#[derive(Clone)]
pub struct CandidateCredential(HeaderValue);

impl CandidateCredential {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        // Never include the configured path, contents or OS error in diagnostics.
        let invalid = || anyhow::anyhow!("candidate runner credential is missing or invalid");
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| invalid())?;
        let metadata = file.metadata().map_err(|_| invalid())?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(invalid());
        }
        let mut bytes = Vec::new();
        file.take((TOKEN_BYTES + 2) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        if bytes.len() != TOKEN_BYTES
            || !bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(invalid());
        }
        let mut value = PREFIX.as_bytes().to_vec();
        value.extend_from_slice(bytes);
        let mut value = HeaderValue::from_bytes(&value).map_err(|_| invalid())?;
        value.set_sensitive(true);
        Ok(Self(value))
    }

    pub fn authorization(&self) -> HeaderValue {
        self.0.clone()
    }

    pub(super) fn authorizes(&self, headers: &HeaderMap) -> bool {
        let all = headers.get_all(AUTHORIZATION);
        let mut values = all.iter();
        let Some(value) = values.next() else {
            return false;
        };
        values.next().is_none() && bool::from(self.0.as_bytes().ct_eq(value.as_bytes()))
    }
}
