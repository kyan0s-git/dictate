use dictate_core::{DictateError, Result};
use dictate_crypto::Key;
use serde::{de::DeserializeOwned, Serialize};

const ZSTD_LEVEL: i32 = 9;

pub fn seal_postcard<T: Serialize>(key: &Key, value: &T, aad: &[u8]) -> Result<Vec<u8>> {
    let raw =
        postcard::to_allocvec(value).map_err(|e| DictateError::Internal(format!("encode: {e}")))?;
    seal_bytes(key, &raw, aad)
}

pub fn open_postcard<T: DeserializeOwned>(key: &Key, sealed: &[u8], aad: &[u8]) -> Result<T> {
    let raw = open_bytes(key, sealed, aad)?;
    postcard::from_bytes(&raw).map_err(|e| DictateError::Storage(format!("decode: {e}")))
}

pub fn seal_bytes(key: &Key, raw: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let z = zstd::bulk::compress(raw, ZSTD_LEVEL)
        .map_err(|e| DictateError::Internal(format!("zstd: {e}")))?;
    key.seal_blob(&z, aad)
}

pub fn open_bytes(key: &Key, sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    let z = key.open_blob(sealed, aad)?;
    zstd::stream::decode_all(&z[..]).map_err(|e| DictateError::Storage(format!("zstd: {e}")))
}
