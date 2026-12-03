use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::merkle::{self, Hash};
use crate::{BLOCK_SIZE, CHUNK_SIZE};

/// 직전 확정 블록 해시로 조각 번호를 정하므로 제공자가 미리 고를 수 없다.
pub fn challenge_index(
    block_hash: &str,
    deal_id: &str,
    peer_id: &str,
    chunk_count: u64,
) -> Result<u64, String> {
    if chunk_count == 0 {
        return Err("조각이 없는 계약입니다.".into());
    }
    let seed = format!("ieum-storage-challenge-v1:{block_hash}:{deal_id}:{peer_id}");
    let digest = Sha256::digest(seed.as_bytes());
    let mut value = [0u8; 8];
    value.copy_from_slice(&digest[..8]);
    Ok(u64::from_be_bytes(value) % chunk_count)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChallengeResponse {
    pub index: u64,
    pub chunk_hex: String,
    pub siblings_hex: Vec<String>,
}

/// 검증자는 이 함수로 메모리에서만 확인하고 조각을 버린다(디스크에 쓰지 않는다).
pub fn verify_response(
    root: &Hash,
    size_bytes: u64,
    expected_index: u64,
    response: &ChallengeResponse,
) -> Result<(), String> {
    let chunk_count = chunk_count_for(size_bytes)?;
    if response.index != expected_index {
        return Err("요청한 조각 번호와 다릅니다.".into());
    }
    let chunk = hex::decode(&response.chunk_hex).map_err(|_| "조각 hex 형식 오류".to_string())?;
    if chunk.len() as u64 != expected_chunk_len(size_bytes, expected_index) {
        return Err("조각 길이가 맞지 않습니다.".into());
    }
    let siblings = response
        .siblings_hex
        .iter()
        .map(|value| parse_hash(value))
        .collect::<Result<Vec<_>, _>>()?;
    let leaf = merkle::leaf_hash(&chunk);
    if merkle::verify(
        root,
        &leaf,
        expected_index as usize,
        chunk_count as usize,
        &siblings,
    ) {
        Ok(())
    } else {
        Err("Merkle 증명이 맞지 않습니다.".into())
    }
}

/// 검증자 확인용 작은 증명: 4 KiB 블록 하나 + 조각 안 경로 + 파일 경로.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct BlockProof {
    pub index: u64,
    pub block: u32,
    pub block_hex: String,
    pub inner_siblings_hex: Vec<String>,
    pub outer_siblings_hex: Vec<String>,
}

/// 조각 길이에 따른 블록 수입니다. 검증자는 이 범위에서 무작위로 고른다.
pub fn block_count_for(size_bytes: u64, index: u64) -> u32 {
    expected_chunk_len(size_bytes, index).div_ceil(BLOCK_SIZE as u64) as u32
}

pub fn make_block_proof(
    chunk: &[u8],
    outer_siblings: &[Hash],
    index: u64,
    block: u32,
) -> Result<BlockProof, String> {
    let blocks = merkle::block_leaves(chunk);
    let inner = merkle::proof(&blocks, block as usize)?;
    let start = block as usize * BLOCK_SIZE;
    let end = (start + BLOCK_SIZE).min(chunk.len());
    Ok(BlockProof {
        index,
        block,
        block_hex: hex::encode(&chunk[start..end]),
        inner_siblings_hex: inner.iter().map(hex::encode).collect(),
        outer_siblings_hex: outer_siblings.iter().map(hex::encode).collect(),
    })
}

/// 검증자는 메모리에서만 확인하고 블록을 버린다.
pub fn verify_block_proof(
    root: &Hash,
    size_bytes: u64,
    index: u64,
    block: u32,
    proof: &BlockProof,
) -> Result<(), String> {
    let chunk_count = chunk_count_for(size_bytes)?;
    if index >= chunk_count || proof.index != index || proof.block != block {
        return Err("요청한 조각·블록 번호와 다릅니다.".into());
    }
    let chunk_len = expected_chunk_len(size_bytes, index);
    let block_count = block_count_for(size_bytes, index);
    if block >= block_count {
        return Err("블록 번호가 범위를 벗어났습니다.".into());
    }
    let data = hex::decode(&proof.block_hex).map_err(|_| "블록 hex 형식 오류".to_string())?;
    let expected_len = (chunk_len - u64::from(block) * BLOCK_SIZE as u64).min(BLOCK_SIZE as u64);
    if data.len() as u64 != expected_len {
        return Err("블록 길이가 맞지 않습니다.".into());
    }
    let parse = |list: &[String]| {
        list.iter()
            .map(|v| parse_hash(v))
            .collect::<Result<Vec<_>, _>>()
    };
    let inner = merkle::fold(
        &merkle::block_hash(&data),
        block as usize,
        block_count as usize,
        &parse(&proof.inner_siblings_hex)?,
    )
    .ok_or("블록 증명이 맞지 않습니다.")?;
    let leaf = merkle::leaf_from_inner(&inner);
    if merkle::verify(
        root,
        &leaf,
        index as usize,
        chunk_count as usize,
        &parse(&proof.outer_siblings_hex)?,
    ) {
        Ok(())
    } else {
        Err("Merkle 증명이 맞지 않습니다.".into())
    }
}

/// 내려받거나 넘겨받은 조각 하나가 root에 속하는지 확인한다.
pub fn verify_chunk(
    root: &Hash,
    size_bytes: u64,
    index: u64,
    chunk: &[u8],
    siblings: &[Hash],
) -> Result<(), String> {
    let chunk_count = chunk_count_for(size_bytes)?;
    if index >= chunk_count {
        return Err("조각 번호가 범위를 벗어났습니다.".into());
    }
    let expected = (size_bytes - index * CHUNK_SIZE as u64).min(CHUNK_SIZE as u64);
    if chunk.len() as u64 != expected {
        return Err("조각 길이가 맞지 않습니다.".into());
    }
    match merkle::fold(
        &merkle::leaf_hash(chunk),
        index as usize,
        chunk_count as usize,
        siblings,
    ) {
        Some(found) if &found == root => Ok(()),
        _ => Err("조각이 root와 맞지 않습니다.".into()),
    }
}

pub fn chunk_count_for(size_bytes: u64) -> Result<u64, String> {
    if size_bytes == 0 {
        return Err("빈 파일은 저장할 수 없습니다.".into());
    }
    Ok(size_bytes.div_ceil(CHUNK_SIZE as u64))
}

fn expected_chunk_len(size_bytes: u64, index: u64) -> u64 {
    let start = index * CHUNK_SIZE as u64;
    (size_bytes - start).min(CHUNK_SIZE as u64)
}

pub fn parse_hash(value: &str) -> Result<Hash, String> {
    let bytes = hex::decode(value).map_err(|_| "해시 hex 형식 오류".to_string())?;
    bytes
        .try_into()
        .map_err(|_| "해시는 32바이트여야 합니다.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_is_deterministic_and_in_range() {
        let first = challenge_index("0xabc", "deal-1", "peer-1", 7).unwrap();
        assert_eq!(
            first,
            challenge_index("0xabc", "deal-1", "peer-1", 7).unwrap()
        );
        assert!(first < 7);
        assert!(challenge_index("0xabc", "deal-1", "peer-1", 0).is_err());
    }

    #[test]
    fn different_peers_get_independent_challenges() {
        let picks: std::collections::HashSet<_> = (0..20)
            .map(|i| challenge_index("0xabc", "deal-1", &format!("peer-{i}"), 1_000).unwrap())
            .collect();
        assert!(picks.len() > 10);
    }
}
