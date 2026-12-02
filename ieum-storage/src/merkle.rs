use sha2::{Digest, Sha256};

use crate::BLOCK_SIZE;

pub type Hash = [u8; 32];

// 잎과 내부 노드 접두어를 달리해 잎 해시를 내부 노드로 속이는 공격을 막는다.
const LEAF_PREFIX: u8 = 0x00;
const NODE_PREFIX: u8 = 0x01;
const BLOCK_PREFIX: u8 = 0x02;

/// 조각 잎 = H(0x00 ‖ 조각 안 4 KiB 블록들의 Merkle root).
/// 확인할 때 1 MiB 조각 대신 블록 하나(약 5 KiB 증명)만 보내면 된다.
pub fn leaf_hash(chunk: &[u8]) -> Hash {
    leaf_from_inner(&inner_root(chunk))
}

pub fn leaf_from_inner(inner: &Hash) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update([LEAF_PREFIX]);
    hasher.update(inner);
    hasher.finalize().into()
}

pub fn block_hash(block: &[u8]) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update([BLOCK_PREFIX]);
    hasher.update(block);
    hasher.finalize().into()
}

pub fn block_leaves(chunk: &[u8]) -> Vec<Hash> {
    if chunk.is_empty() {
        return vec![block_hash(&[])];
    }
    chunk.chunks(BLOCK_SIZE).map(block_hash).collect()
}

fn inner_root(chunk: &[u8]) -> Hash {
    root(&block_leaves(chunk)).expect("블록이 하나 이상 있다")
}

fn node_hash(left: &Hash, right: &Hash) -> Hash {
    let mut hasher = Sha256::new();
    hasher.update([NODE_PREFIX]);
    hasher.update(left);
    hasher.update(right);
    hasher.finalize().into()
}

/// 짝이 없는 마지막 노드는 복제하지 않고 그대로 올린다.
fn next_level(level: &[Hash]) -> Vec<Hash> {
    level
        .chunks(2)
        .map(|pair| match pair {
            [left, right] => node_hash(left, right),
            [single] => *single,
            _ => unreachable!(),
        })
        .collect()
}

pub fn root(leaves: &[Hash]) -> Result<Hash, String> {
    if leaves.is_empty() {
        return Err("조각이 없습니다.".into());
    }
    let mut level = leaves.to_vec();
    while level.len() > 1 {
        level = next_level(&level);
    }
    Ok(level[0])
}

/// 형제 해시만 담는다. 좌우와 생략 위치는 index와 잎 개수로 다시 계산한다.
pub fn proof(leaves: &[Hash], index: usize) -> Result<Vec<Hash>, String> {
    if index >= leaves.len() {
        return Err("조각 번호가 범위를 벗어났습니다.".into());
    }
    let mut siblings = Vec::new();
    let mut level = leaves.to_vec();
    let mut position = index;
    while level.len() > 1 {
        let sibling = position ^ 1;
        if sibling < level.len() {
            siblings.push(level[sibling]);
        }
        level = next_level(&level);
        position /= 2;
    }
    Ok(siblings)
}

pub fn verify(
    expected_root: &Hash,
    leaf: &Hash,
    index: usize,
    leaf_count: usize,
    siblings: &[Hash],
) -> bool {
    fold(leaf, index, leaf_count, siblings).is_some_and(|root| root == *expected_root)
}

/// 잎과 형제 해시로 root를 다시 계산한다. 형제 수가 맞지 않으면 None.
pub fn fold(leaf: &Hash, index: usize, leaf_count: usize, siblings: &[Hash]) -> Option<Hash> {
    if index >= leaf_count {
        return None;
    }
    let mut current = *leaf;
    let mut position = index;
    let mut width = leaf_count;
    let mut used = 0;
    while width > 1 {
        let sibling = position ^ 1;
        if sibling < width {
            let hash = siblings.get(used)?;
            current = if position.is_multiple_of(2) {
                node_hash(&current, hash)
            } else {
                node_hash(hash, &current)
            };
            used += 1;
        }
        position /= 2;
        width = width.div_ceil(2);
    }
    (used == siblings.len()).then_some(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaves(count: usize) -> Vec<Hash> {
        (0..count).map(|i| leaf_hash(&[i as u8; 7])).collect()
    }

    #[test]
    fn every_proof_verifies_for_odd_and_even_sizes() {
        for count in 1..=17 {
            let leaves = leaves(count);
            let root = root(&leaves).unwrap();
            for index in 0..count {
                let siblings = proof(&leaves, index).unwrap();
                assert!(verify(&root, &leaves[index], index, count, &siblings));
            }
        }
    }

    #[test]
    fn rejects_wrong_leaf_index_or_extra_sibling() {
        let leaves = leaves(5);
        let root = root(&leaves).unwrap();
        let siblings = proof(&leaves, 2).unwrap();
        assert!(!verify(&root, &leaves[3], 2, 5, &siblings));
        assert!(!verify(&root, &leaves[2], 3, 5, &siblings));
        assert!(!verify(&root, &leaves[2], 5, 5, &siblings));
        let mut extra = siblings.clone();
        extra.push([0; 32]);
        assert!(!verify(&root, &leaves[2], 2, 5, &extra));
    }

    #[test]
    fn empty_tree_is_rejected() {
        assert!(root(&[]).is_err());
    }
}
