use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::CHUNK_SIZE;
use crate::challenge::{ChallengeResponse, chunk_count_for};
use crate::merkle::{self, Hash};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub root_hex: String,
    pub size_bytes: u64,
    pub chunk_count: u64,
}

/// 제공자 PC의 조각 보관소. `<dir>/<root>/manifest.json, leaves.bin, chunks/<번호>`
pub struct ChunkStore {
    dir: PathBuf,
    capacity_bytes: u64,
}

impl ChunkStore {
    pub fn open(dir: impl Into<PathBuf>, capacity_bytes: u64) -> Result<Self, String> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| format!("보관 폴더 생성 실패: {e}"))?;
        Ok(Self {
            dir,
            capacity_bytes,
        })
    }

    pub fn used_bytes(&self) -> Result<u64, String> {
        let mut total = 0;
        for manifest in self.list()? {
            total += manifest.size_bytes;
        }
        Ok(total)
    }

    pub fn list(&self) -> Result<Vec<Manifest>, String> {
        let mut manifests = Vec::new();
        let entries = fs::read_dir(&self.dir).map_err(|e| format!("보관 폴더 읽기 실패: {e}"))?;
        for entry in entries.flatten() {
            let path = entry.path().join("manifest.json");
            if path.is_file() {
                manifests.push(read_manifest(&path)?);
            }
        }
        manifests.sort_by(|a, b| a.root_hex.cmp(&b.root_hex));
        Ok(manifests)
    }

    /// 파일 전체를 조각으로 나눠 보관한다. 이미 암호화된 파일을 넣는 것이 전제다.
    pub fn import(&self, source: &Path) -> Result<Manifest, String> {
        let size_bytes = fs::metadata(source)
            .map_err(|e| format!("파일 정보 읽기 실패: {e}"))?
            .len();
        let chunk_count = chunk_count_for(size_bytes)?;
        if self.used_bytes()? + size_bytes > self.capacity_bytes {
            return Err("제공 용량을 넘습니다.".into());
        }

        let staging = self.dir.join(format!(".import-{}", std::process::id()));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(staging.join("chunks")).map_err(|e| format!("임시 폴더 실패: {e}"))?;
        let result = self.write_chunks(source, &staging, size_bytes, chunk_count);
        let manifest = match result {
            Ok(manifest) => manifest,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        };

        let target = self.dir.join(&manifest.root_hex);
        if target.exists() {
            let _ = fs::remove_dir_all(&staging);
            return Ok(manifest);
        }
        fs::rename(&staging, &target).map_err(|e| format!("보관 확정 실패: {e}"))?;
        Ok(manifest)
    }

    fn write_chunks(
        &self,
        source: &Path,
        staging: &Path,
        size_bytes: u64,
        chunk_count: u64,
    ) -> Result<Manifest, String> {
        let mut input = File::open(source).map_err(|e| format!("파일 열기 실패: {e}"))?;
        let mut leaves = Vec::with_capacity(chunk_count as usize);
        let mut buffer = vec![0u8; CHUNK_SIZE];
        for index in 0..chunk_count {
            let length = read_full(&mut input, &mut buffer)?;
            if length == 0 {
                return Err("읽는 중 파일 크기가 바뀌었습니다.".into());
            }
            let chunk = &buffer[..length];
            leaves.push(merkle::leaf_hash(chunk));
            write_file(&staging.join("chunks").join(index.to_string()), chunk)?;
        }
        if read_full(&mut input, &mut buffer)? != 0 {
            return Err("읽는 중 파일 크기가 바뀌었습니다.".into());
        }
        let manifest = Manifest {
            root_hex: hex::encode(merkle::root(&leaves)?),
            size_bytes,
            chunk_count,
        };
        write_file(&staging.join("leaves.bin"), &leaves.concat())?;
        let json = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        write_file(&staging.join("manifest.json"), &json)?;
        Ok(manifest)
    }

    pub fn manifest(&self, root_hex: &str) -> Result<Manifest, String> {
        read_manifest(&self.file_dir(root_hex)?.join("manifest.json"))
    }

    /// 검증자의 확인 질문에 조각과 형제 해시로 답한다.
    pub fn respond(&self, root_hex: &str, index: u64) -> Result<ChallengeResponse, String> {
        let manifest = self.manifest(root_hex)?;
        if index >= manifest.chunk_count {
            return Err("조각 번호가 범위를 벗어났습니다.".into());
        }
        let leaves = self.leaves(root_hex)?;
        let chunk = self.chunk(root_hex, index)?;
        let siblings = merkle::proof(&leaves, index as usize)?;
        Ok(ChallengeResponse {
            index,
            chunk_hex: hex::encode(chunk),
            siblings_hex: siblings.iter().map(hex::encode).collect(),
        })
    }

    /// 검증자의 확인 질문에 블록 하나와 경로로 답한다(약 5 KiB).
    pub fn respond_block(
        &self,
        root_hex: &str,
        index: u64,
        block: u32,
    ) -> Result<crate::challenge::BlockProof, String> {
        let manifest = self.manifest(root_hex)?;
        if index >= manifest.chunk_count
            || block >= crate::challenge::block_count_for(manifest.size_bytes, index)
        {
            return Err("조각·블록 번호가 범위를 벗어났습니다.".into());
        }
        let leaves = self.leaves(root_hex)?;
        let chunk = self.chunk(root_hex, index)?;
        let outer = merkle::proof(&leaves, index as usize)?;
        crate::challenge::make_block_proof(&chunk, &outer, index, block)
    }

    /// 보관 중인 조각이 손상되지 않았는지 전부 다시 계산해 본다.
    pub fn self_check(&self, root_hex: &str) -> Result<(), String> {
        let manifest = self.manifest(root_hex)?;
        let mut leaves = Vec::with_capacity(manifest.chunk_count as usize);
        for index in 0..manifest.chunk_count {
            leaves.push(merkle::leaf_hash(&self.chunk(root_hex, index)?));
        }
        if hex::encode(merkle::root(&leaves)?) == manifest.root_hex {
            Ok(())
        } else {
            Err("보관 조각이 손상됐습니다.".into())
        }
    }

    pub fn export(&self, root_hex: &str, target: &Path) -> Result<(), String> {
        let manifest = self.manifest(root_hex)?;
        let mut output = File::create(target).map_err(|e| format!("출력 파일 실패: {e}"))?;
        for index in 0..manifest.chunk_count {
            output
                .write_all(&self.chunk(root_hex, index)?)
                .map_err(|e| format!("쓰기 실패: {e}"))?;
        }
        Ok(())
    }

    fn chunk(&self, root_hex: &str, index: u64) -> Result<Vec<u8>, String> {
        let path = self
            .file_dir(root_hex)?
            .join("chunks")
            .join(index.to_string());
        fs::read(path).map_err(|e| format!("조각 {index} 읽기 실패: {e}"))
    }

    fn leaves(&self, root_hex: &str) -> Result<Vec<Hash>, String> {
        let bytes = fs::read(self.file_dir(root_hex)?.join("leaves.bin"))
            .map_err(|e| format!("잎 해시 읽기 실패: {e}"))?;
        let (hashes, rest) = bytes.as_chunks::<32>();
        if !rest.is_empty() {
            return Err("잎 해시 파일이 손상됐습니다.".into());
        }
        Ok(hashes.to_vec())
    }

    // root 값을 경로로 쓰므로 64자리 hex만 허용해 폴더 밖 접근(../)을 막는다.
    fn file_dir(&self, root_hex: &str) -> Result<PathBuf, String> {
        if root_hex.len() != 64 || !root_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("root는 64자리 hex여야 합니다.".into());
        }
        Ok(self.dir.join(root_hex.to_ascii_lowercase()))
    }
}

fn read_manifest(path: &Path) -> Result<Manifest, String> {
    let bytes = fs::read(path).map_err(|e| format!("manifest 읽기 실패: {e}"))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("manifest 형식 오류: {e}"))
}

fn read_full(input: &mut File, buffer: &mut [u8]) -> Result<usize, String> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = input
            .read(&mut buffer[filled..])
            .map_err(|e| format!("파일 읽기 실패: {e}"))?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = File::create(path).map_err(|e| format!("쓰기 실패: {e}"))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("쓰기 실패: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::challenge::{challenge_index, parse_hash, verify_response};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ieum-storage-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_file(dir: &Path, size: usize) -> PathBuf {
        let path = dir.join("sample.bin");
        let data: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        fs::write(&path, data).unwrap();
        path
    }

    #[test]
    fn import_challenge_verify_and_export_roundtrip() {
        let dir = temp_dir("roundtrip");
        let source = sample_file(&dir, CHUNK_SIZE * 3 + 1234);
        let store = ChunkStore::open(dir.join("store"), 100 * CHUNK_SIZE as u64).unwrap();
        let manifest = store.import(&source).unwrap();
        assert_eq!(manifest.chunk_count, 4);

        let root = parse_hash(&manifest.root_hex).unwrap();
        for peer in ["peer-a", "peer-b", "peer-c"] {
            let index = challenge_index("0xblock", "deal-1", peer, manifest.chunk_count).unwrap();
            let response = store.respond(&manifest.root_hex, index).unwrap();
            verify_response(&root, manifest.size_bytes, index, &response).unwrap();
        }

        // 작은 증명: 마지막 조각(1234바이트)의 블록 0과 가득 찬 조각의 마지막 블록.
        for (index, block) in [(3u64, 0u32), (0, 255), (1, 7)] {
            let proof = store
                .respond_block(&manifest.root_hex, index, block)
                .unwrap();
            assert!(proof.block_hex.len() <= 2 * crate::BLOCK_SIZE);
            crate::challenge::verify_block_proof(&root, manifest.size_bytes, index, block, &proof)
                .unwrap();
            let mut bad = proof.clone();
            bad.block_hex.replace_range(
                0..2,
                if &bad.block_hex[..2] == "ff" {
                    "00"
                } else {
                    "ff"
                },
            );
            assert!(
                crate::challenge::verify_block_proof(
                    &root,
                    manifest.size_bytes,
                    index,
                    block,
                    &bad
                )
                .is_err()
            );
            assert!(
                crate::challenge::verify_block_proof(
                    &root,
                    manifest.size_bytes,
                    index,
                    block + 1,
                    &proof
                )
                .is_err()
            );
        }
        assert!(store.respond_block(&manifest.root_hex, 3, 1).is_err());

        store.self_check(&manifest.root_hex).unwrap();
        let restored = dir.join("restored.bin");
        store.export(&manifest.root_hex, &restored).unwrap();
        assert_eq!(fs::read(&source).unwrap(), fs::read(&restored).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tampered_chunk_fails_verification_and_self_check() {
        let dir = temp_dir("tamper");
        let source = sample_file(&dir, CHUNK_SIZE * 2 + 10);
        let store = ChunkStore::open(dir.join("store"), 100 * CHUNK_SIZE as u64).unwrap();
        let manifest = store.import(&source).unwrap();
        let root = parse_hash(&manifest.root_hex).unwrap();

        let mut response = store.respond(&manifest.root_hex, 1).unwrap();
        response.chunk_hex.replace_range(0..2, "ff");
        assert!(verify_response(&root, manifest.size_bytes, 1, &response).is_err());

        let chunk_path = dir
            .join("store")
            .join(&manifest.root_hex)
            .join("chunks")
            .join("0");
        fs::write(&chunk_path, b"broken").unwrap();
        assert!(store.self_check(&manifest.root_hex).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wrong_index_or_truncated_chunk_is_rejected() {
        let dir = temp_dir("index");
        let source = sample_file(&dir, CHUNK_SIZE + 5);
        let store = ChunkStore::open(dir.join("store"), 100 * CHUNK_SIZE as u64).unwrap();
        let manifest = store.import(&source).unwrap();
        let root = parse_hash(&manifest.root_hex).unwrap();

        let response = store.respond(&manifest.root_hex, 0).unwrap();
        assert!(verify_response(&root, manifest.size_bytes, 1, &response).is_err());
        let mut short = response.clone();
        short.chunk_hex.truncate(short.chunk_hex.len() - 2);
        assert!(verify_response(&root, manifest.size_bytes, 0, &short).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn capacity_empty_file_and_path_traversal_are_rejected() {
        let dir = temp_dir("limits");
        let store = ChunkStore::open(dir.join("store"), CHUNK_SIZE as u64).unwrap();
        let big = sample_file(&dir, CHUNK_SIZE + 1);
        assert!(store.import(&big).is_err());

        let empty = dir.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert!(store.import(&empty).is_err());

        assert!(store.manifest("../../etc").is_err());
        assert!(store.respond(&"g".repeat(64), 0).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
