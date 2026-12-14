use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use vela_engine::crypto::decrypt_aes128_cbc;

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

fn encrypt_test_data(key: &[u8; 16], iv: &[u8; 16], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; plaintext.len() + 16];
    buf[..plaintext.len()].copy_from_slice(plaintext);
    let ct = Aes128CbcEnc::new(key.into(), iv.into())
        .encrypt_padded_mut::<Pkcs7>(&mut buf, plaintext.len())
        .map_err(|e| e.to_string())?;
    Ok(ct.to_vec())
}

#[test]
fn decrypts_aes128_cbc_round_trip_for_various_sizes() {
    let key = [0x42u8; 16];
    let iv = [0x11u8; 16];

    for len in [0usize, 1, 15, 16, 17, 31, 32, 1024] {
        let plaintext: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let ciphertext = encrypt_test_data(&key, &iv, &plaintext).unwrap();
        let decrypted = decrypt_aes128_cbc(&key, &iv, &ciphertext).unwrap();
        assert_eq!(decrypted, plaintext, "mismatch at len={len}");
    }
}

#[test]
fn rejects_corrupted_or_truncated_ciphertext_without_panicking() {
    let key = [0x42u8; 16];
    let iv = [0x11u8; 16];

    assert!(decrypt_aes128_cbc(&key, &iv, &[]).is_err());
    assert!(decrypt_aes128_cbc(&key, &iv, &[0u8; 15]).is_err());

    let mut ct = encrypt_test_data(&key, &iv, b"hello vela world").unwrap();
    // Corrupt last byte so PKCS#7 unpadding fails
    if let Some(last) = ct.last_mut() {
        *last ^= 0xFF;
    }
    assert!(decrypt_aes128_cbc(&key, &iv, &ct).is_err());
}
