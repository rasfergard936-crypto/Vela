use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};

use crate::error::EngineError;

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub fn decrypt_aes128_cbc(
    key: &[u8; 16],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> Result<Vec<u8>, EngineError> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(16) {
        return Err(EngineError::Decryption(format!(
            "invalid AES-128 ciphertext length: {}",
            ciphertext.len()
        )));
    }

    let mut buf = ciphertext.to_vec();
    let plaintext = Aes128CbcDec::new(key.into(), iv.into())
        .decrypt_padded_mut::<Pkcs7>(&mut buf)
        .map_err(|_| EngineError::Decryption("PKCS#7 unpadding failed".to_string()))?;

    Ok(plaintext.to_vec())
}
