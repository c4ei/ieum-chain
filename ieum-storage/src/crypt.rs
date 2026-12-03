//! 올리기 전 사용자 PC에서 파일을 암호화한다. 제공자·검증자는 내용을 볼 수 없다.
//!
//! 형식: `IEUMENC1`(8) ‖ salt(16) ‖ 원본 크기 u64(8) ‖ 메타 길이 u32(4) ‖ 메타 암호문 ‖ 구간 암호문들.
//! 키 = HKDF-SHA256(지갑에서 만든 마스터 키, salt). 구간은 64 KiB씩 AES-256-GCM, 앞 32바이트를 AAD로 묶는다.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use sha2::Sha256;

pub const MAGIC: &[u8; 8] = b"IEUMENC1";
pub const SEGMENT: usize = 64 * 1024;
const TAG: usize = 16;
const HEADER: usize = 32;
const MAX_META: usize = 4096;
const META_NONCE: u32 = 0xffff_ffff;

pub type MasterKey = [u8; 32];

fn cipher(master: &MasterKey, salt: &[u8]) -> Aes256Gcm {
    let mut key = [0u8; 32];
    Hkdf::<Sha256>::new(Some(salt), master)
        .expand(b"ieum-storage-file-v1", &mut key)
        .expect("32바이트 키는 HKDF 출력 범위 안입니다.");
    Aes256Gcm::new(&key.into())
}

fn nonce(prefix: u32, index: u64) -> [u8; 12] {
    let mut value = [0u8; 12];
    value[..4].copy_from_slice(&prefix.to_be_bytes());
    value[4..].copy_from_slice(&index.to_be_bytes());
    value
}

pub fn encrypted_size(plain_size: u64, meta_len: usize) -> u64 {
    let segments = plain_size.div_ceil(SEGMENT as u64);
    HEADER as u64 + 4 + (meta_len + TAG) as u64 + plain_size + segments * TAG as u64
}

/// `name`은 원래 파일 이름으로, 복원할 때 되살린다(암호문 안에만 있다).
pub fn encrypt_file(
    master: &MasterKey,
    source: &Path,
    target: &Path,
    name: &str,
) -> Result<u64, String> {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    encrypt_with_salt(master, &salt, source, target, name)
}

fn encrypt_with_salt(
    master: &MasterKey,
    salt: &[u8; 16],
    source: &Path,
    target: &Path,
    name: &str,
) -> Result<u64, String> {
    let plain_size = std::fs::metadata(source)
        .map_err(|e| format!("파일 정보 읽기 실패: {e}"))?
        .len();
    let meta =
        serde_json::to_vec(&serde_json::json!({ "name": name })).map_err(|e| e.to_string())?;
    if meta.len() > MAX_META {
        return Err("파일 이름이 너무 깁니다.".into());
    }
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(MAGIC);
    header[8..24].copy_from_slice(salt);
    header[24..].copy_from_slice(&plain_size.to_be_bytes());
    let cipher = cipher(master, salt);
    let seal = |prefix: u32, index: u64, plain: &[u8]| {
        cipher
            .encrypt(
                Nonce::from_slice(&nonce(prefix, index)),
                Payload {
                    msg: plain,
                    aad: &header,
                },
            )
            .map_err(|_| "암호화 실패".to_string())
    };

    let mut input = BufReader::new(File::open(source).map_err(|e| format!("파일 열기 실패: {e}"))?);
    let mut output =
        BufWriter::new(File::create(target).map_err(|e| format!("임시 파일 실패: {e}"))?);
    let write = |output: &mut BufWriter<File>, bytes: &[u8]| {
        output
            .write_all(bytes)
            .map_err(|e| format!("쓰기 실패: {e}"))
    };
    write(&mut output, &header)?;
    write(&mut output, &((meta.len() + TAG) as u32).to_be_bytes())?;
    write(&mut output, &seal(META_NONCE, 0, &meta)?)?;
    let mut buffer = vec![0u8; SEGMENT];
    let mut remaining = plain_size;
    let mut index = 0u64;
    while remaining > 0 {
        let length = remaining.min(SEGMENT as u64) as usize;
        input
            .read_exact(&mut buffer[..length])
            .map_err(|_| "읽는 중 파일 크기가 바뀌었습니다.".to_string())?;
        write(&mut output, &seal(0, index, &buffer[..length])?)?;
        remaining -= length as u64;
        index += 1;
    }
    output.flush().map_err(|e| format!("쓰기 실패: {e}"))?;
    output
        .get_ref()
        .sync_all()
        .map_err(|e| format!("쓰기 실패: {e}"))?;
    Ok(encrypted_size(plain_size, meta.len()))
}

/// 복호화해 `target`에 쓰고 원래 파일 이름을 돌려준다. 키가 틀리거나 한 바이트라도 바뀌면 실패한다.
pub fn decrypt_file(master: &MasterKey, source: &Path, target: &Path) -> Result<String, String> {
    let total = std::fs::metadata(source)
        .map_err(|e| format!("파일 정보 읽기 실패: {e}"))?
        .len();
    let mut input = BufReader::new(File::open(source).map_err(|e| format!("파일 열기 실패: {e}"))?);
    let mut header = [0u8; HEADER];
    input
        .read_exact(&mut header)
        .map_err(|_| "암호 파일 형식이 아닙니다.".to_string())?;
    if &header[..8] != MAGIC {
        return Err("암호 파일 형식이 아닙니다.".into());
    }
    let plain_size = u64::from_be_bytes(header[24..].try_into().expect("8바이트"));
    let cipher = cipher(master, &header[8..24]);
    let open = |prefix: u32, index: u64, sealed: &[u8]| {
        cipher
            .decrypt(
                Nonce::from_slice(&nonce(prefix, index)),
                Payload {
                    msg: sealed,
                    aad: &header,
                },
            )
            .map_err(|_| "복호화 실패: 키가 다르거나 파일이 손상됐습니다.".to_string())
    };
    let mut length = [0u8; 4];
    input
        .read_exact(&mut length)
        .map_err(|_| "암호 파일이 잘렸습니다.".to_string())?;
    let meta_len = u32::from_be_bytes(length) as usize;
    if !(TAG..=MAX_META + TAG).contains(&meta_len) {
        return Err("암호 파일 형식 오류".into());
    }
    if encrypted_size(plain_size, meta_len - TAG) != total {
        return Err("암호 파일 크기가 맞지 않습니다.".into());
    }
    let mut sealed = vec![0u8; meta_len];
    input
        .read_exact(&mut sealed)
        .map_err(|_| "암호 파일이 잘렸습니다.".to_string())?;
    let meta: serde_json::Value =
        serde_json::from_slice(&open(META_NONCE, 0, &sealed)?).map_err(|e| e.to_string())?;
    let name = meta["name"].as_str().unwrap_or("restored.bin").to_string();

    let mut output =
        BufWriter::new(File::create(target).map_err(|e| format!("출력 파일 실패: {e}"))?);
    let mut buffer = vec![0u8; SEGMENT + TAG];
    let mut remaining = plain_size;
    let mut index = 0u64;
    while remaining > 0 {
        let length = remaining.min(SEGMENT as u64) as usize + TAG;
        input
            .read_exact(&mut buffer[..length])
            .map_err(|_| "암호 파일이 잘렸습니다.".to_string())?;
        output
            .write_all(&open(0, index, &buffer[..length])?)
            .map_err(|e| format!("쓰기 실패: {e}"))?;
        remaining -= (length - TAG) as u64;
        index += 1;
    }
    output.flush().map_err(|e| format!("쓰기 실패: {e}"))?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ieum-crypt-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn roundtrip_keeps_name_and_bytes_and_wrong_key_fails() {
        let dir = temp_dir("roundtrip");
        for size in [0usize, 1, SEGMENT, SEGMENT * 3 + 7] {
            let source = dir.join("plain.bin");
            let data: Vec<u8> = (0..size).map(|i| (i * 7 % 253) as u8).collect();
            std::fs::write(&source, &data).unwrap();
            let sealed = dir.join("sealed.bin");
            let master = [9u8; 32];
            let written = encrypt_file(&master, &source, &sealed, "사진 1.jpg").unwrap();
            assert_eq!(written, std::fs::metadata(&sealed).unwrap().len());
            let restored = dir.join("restored.bin");
            assert_eq!(
                decrypt_file(&master, &sealed, &restored).unwrap(),
                "사진 1.jpg"
            );
            assert_eq!(std::fs::read(&restored).unwrap(), data);
            assert!(decrypt_file(&[8u8; 32], &sealed, &restored).is_err());
        }
    }

    #[test]
    fn salt_makes_ciphertext_differ_and_tamper_is_detected() {
        let dir = temp_dir("tamper");
        let source = dir.join("plain.bin");
        std::fs::write(&source, vec![1u8; SEGMENT + 5]).unwrap();
        let master = [3u8; 32];
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        encrypt_with_salt(&master, &[1; 16], &source, &a, "x").unwrap();
        encrypt_with_salt(&master, &[2; 16], &source, &b, "x").unwrap();
        assert_ne!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());

        let mut bytes = std::fs::read(&a).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&a, &bytes).unwrap();
        assert!(decrypt_file(&master, &a, &dir.join("out.bin")).is_err());
        bytes.truncate(last);
        std::fs::write(&a, &bytes).unwrap();
        assert!(decrypt_file(&master, &a, &dir.join("out.bin")).is_err());
    }
}
