//! 파일 저장 시장(프로토콜 v8, S2a): 제공자 등록부, deal 예치, 종료 후 환불.
//! 메인 노드는 파일을 보관하지 않고 이 장부만 기록합니다. 증명·정산은 S2b에서 붙입니다.

use crate::model::Address;
use crate::node_emission::{HALVING_SECONDS, IEUM, REWARD_ACTIVATION_UNIX, REWARD_EPOCH_SECONDS};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const STORAGE_PROTOCOL_VERSION: u32 = 8;
pub const GIB: u64 = 1 << 30;
pub const CHUNK_SIZE: u64 = 1 << 20;
pub const REPLICAS: usize = 3;
/// 첫해 담보입니다. 노드 보상과 같이 1년마다 절반이 되고 최소 담보 아래로는 내려가지 않습니다.
pub const STORAGE_BASE_BOND: u128 = 100 * IEUM;
pub const STORAGE_MIN_BOND: u128 = IEUM;
pub const MIN_CAPACITY_GIB: u64 = 100;
pub const MAX_CAPACITY_GIB: u64 = 1 << 20;
pub const MAX_DEAL_BYTES: u64 = 64 * GIB;
pub const MAX_DEAL_DAYS: u32 = 3_650;
/// replica 하나, 1 GiB, 하루 가격입니다(약 1 GiB·30일당 0.01 IEUM).
pub const PRICE_PER_GIB_DAY: u128 = IEUM / 3_000;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageProvider {
    pub capacity_gib: u64,
    /// IPv4 /24, IPv6 /48 등을 해시한 16자리 hex입니다. 원문 IP는 체인에 남기지 않습니다.
    pub network_group: String,
    #[serde(with = "crate::model::decimal_u128")]
    pub bond: u128,
    pub used_bytes: u64,
    pub registered_at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageDeal {
    pub owner: Address,
    pub merkle_root: String,
    pub size_bytes: u64,
    pub chunk_count: u64,
    pub replicas: Vec<Address>,
    pub start_at: u64,
    pub end_at: u64,
    #[serde(with = "crate::model::decimal_u128")]
    pub price_per_gib_day: u128,
    #[serde(with = "crate::model::decimal_u128")]
    pub escrow: u128,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageState {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<Address, StorageProvider>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deals: BTreeMap<String, StorageDeal>,
}

pub fn required_bond(timestamp: u64) -> u128 {
    let halvings = timestamp.saturating_sub(REWARD_ACTIVATION_UNIX) / HALVING_SECONDS;
    (STORAGE_BASE_BOND >> halvings.min(127)).max(STORAGE_MIN_BOND)
}

fn gib_ceil(bytes: u64) -> u64 {
    bytes.div_ceil(GIB)
}

pub fn deal_price(size_bytes: u64, days: u32) -> Option<u128> {
    u128::from(gib_ceil(size_bytes))
        .checked_mul(u128::from(days))?
        .checked_mul(PRICE_PER_GIB_DAY)?
        .checked_mul(REPLICAS as u128)
}

pub fn deal_id(owner: &str, merkle_root: &str, nonce: u64) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ieum-storage-deal-v1:");
    hasher.update(owner.as_bytes());
    hasher.update(merkle_root.as_bytes());
    hasher.update(nonce.to_be_bytes());
    hex::encode(hasher.finalize())
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn validate_group(group: &str) -> Result<(), String> {
    if is_hex(group, 16) {
        Ok(())
    } else {
        Err("network_group은 소문자 hex 16자리(대역 해시)여야 합니다.".into())
    }
}

pub fn validate_address(address: &str) -> Result<(), String> {
    match address.strip_prefix("0x") {
        Some(rest) if is_hex(rest, 40) => Ok(()),
        _ => Err("제공자 주소는 소문자 0x 주소여야 합니다.".into()),
    }
}

impl StorageState {
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty() && self.deals.is_empty()
    }

    /// 담보와 예치금 합계입니다. 총발행량 확인에 더합니다.
    pub fn total_locked(&self) -> u128 {
        let bonds = self
            .providers
            .values()
            .fold(0u128, |s, p| s.saturating_add(p.bond));
        self.deals
            .values()
            .fold(bonds, |s, d| s.saturating_add(d.escrow))
    }

    pub fn register(
        &mut self,
        provider: &str,
        bond: u128,
        capacity_gib: u64,
        network_group: &str,
        timestamp: u64,
    ) -> Result<(), String> {
        validate_group(network_group)?;
        if !(MIN_CAPACITY_GIB..=MAX_CAPACITY_GIB).contains(&capacity_gib) {
            return Err(format!(
                "제공 용량은 {MIN_CAPACITY_GIB} GiB 이상이어야 합니다."
            ));
        }
        if bond < required_bond(timestamp) {
            return Err("저장 제공자 담보가 부족합니다.".into());
        }
        if self.providers.contains_key(provider) {
            return Err("이미 등록된 저장 제공자입니다.".into());
        }
        self.providers.insert(
            provider.to_string(),
            StorageProvider {
                capacity_gib,
                network_group: network_group.to_string(),
                bond,
                used_bytes: 0,
                registered_at: timestamp,
            },
        );
        Ok(())
    }

    /// 보관 중인 deal이 없을 때만 나갈 수 있습니다. 돌려줄 담보를 반환합니다.
    pub fn exit(&mut self, provider: &str) -> Result<u128, String> {
        let entry = self
            .providers
            .get(provider)
            .ok_or("등록된 저장 제공자가 아닙니다.")?;
        if entry.used_bytes != 0 {
            return Err("보관 중인 deal이 끝난 뒤에 나갈 수 있습니다.".into());
        }
        Ok(self.providers.remove(provider).map(|p| p.bond).unwrap_or(0))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_deal(
        &mut self,
        owner: &str,
        nonce: u64,
        escrow: u128,
        merkle_root: &str,
        size_bytes: u64,
        days: u32,
        replicas: &[Address],
        timestamp: u64,
    ) -> Result<String, String> {
        if !is_hex(merkle_root, 64) {
            return Err("merkle_root는 소문자 hex 64자리여야 합니다.".into());
        }
        if size_bytes == 0 || size_bytes > MAX_DEAL_BYTES {
            return Err("deal 크기는 1바이트~64 GiB여야 합니다.".into());
        }
        if days == 0 || days > MAX_DEAL_DAYS {
            return Err("deal 기간은 1~3650일이어야 합니다.".into());
        }
        if replicas.len() != REPLICAS {
            return Err("replica는 정확히 3곳이어야 합니다.".into());
        }
        if deal_price(size_bytes, days) != Some(escrow) {
            return Err("deal 예치금이 가격(크기×기간×3)과 다릅니다.".into());
        }
        let mut seen = BTreeSet::new();
        let mut groups = BTreeSet::new();
        for replica in replicas {
            if replica == owner {
                return Err("자기 파일의 제공자가 될 수 없습니다.".into());
            }
            if !seen.insert(replica.as_str()) {
                return Err("replica 주소가 겹칩니다.".into());
            }
            let p = self
                .providers
                .get(replica)
                .ok_or("등록되지 않은 제공자가 있습니다.")?;
            if !groups.insert(p.network_group.as_str()) {
                return Err("replica는 서로 다른 network_group이어야 합니다.".into());
            }
            let free = (p.capacity_gib * GIB).saturating_sub(p.used_bytes);
            if free < size_bytes {
                return Err("제공자 남은 용량이 부족합니다.".into());
            }
        }
        let id = deal_id(owner, merkle_root, nonce);
        if self.deals.contains_key(&id) {
            return Err("이미 있는 deal입니다.".into());
        }
        for replica in replicas {
            if let Some(p) = self.providers.get_mut(replica) {
                p.used_bytes += size_bytes;
            }
        }
        self.deals.insert(
            id.clone(),
            StorageDeal {
                owner: owner.to_string(),
                merkle_root: merkle_root.to_string(),
                size_bytes,
                chunk_count: size_bytes.div_ceil(CHUNK_SIZE),
                replicas: replicas.to_vec(),
                start_at: timestamp,
                end_at: timestamp + u64::from(days) * REWARD_EPOCH_SECONDS,
                price_per_gib_day: PRICE_PER_GIB_DAY,
                escrow,
            },
        );
        Ok(id)
    }

    /// 기간이 끝난 deal의 남은 예치금을 주인에게 돌려줄 금액으로 반환합니다.
    pub fn refund(&mut self, owner: &str, deal_id: &str, timestamp: u64) -> Result<u128, String> {
        let deal = self.deals.get(deal_id).ok_or("없는 deal입니다.")?;
        if deal.owner != owner {
            return Err("deal 주인만 환불받을 수 있습니다.".into());
        }
        if timestamp < deal.end_at {
            return Err("deal 기간이 끝난 뒤에 환불받을 수 있습니다.".into());
        }
        let deal = self.deals.remove(deal_id).ok_or("없는 deal입니다.")?;
        for replica in &deal.replicas {
            if let Some(p) = self.providers.get_mut(replica) {
                p.used_bytes = p.used_bytes.saturating_sub(deal.size_bytes);
            }
        }
        Ok(deal.escrow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = REWARD_EPOCH_SECONDS;
    fn addr(c: char) -> String {
        format!("0x{}", c.to_string().repeat(40))
    }
    fn group(c: char) -> String {
        c.to_string().repeat(16)
    }

    #[test]
    fn bond_halves_yearly_with_floor() {
        let t0 = REWARD_ACTIVATION_UNIX;
        assert_eq!(required_bond(0), STORAGE_BASE_BOND);
        assert_eq!(required_bond(t0 + 10), 100 * IEUM);
        assert_eq!(required_bond(t0 + HALVING_SECONDS), 50 * IEUM);
        assert_eq!(required_bond(t0 + 2 * HALVING_SECONDS), 25 * IEUM);
        assert_eq!(required_bond(t0 + 40 * HALVING_SECONDS), STORAGE_MIN_BOND);
    }

    #[test]
    fn deal_lifecycle_reserves_and_refunds() {
        let mut s = StorageState::default();
        let t = REWARD_ACTIVATION_UNIX;
        for c in ['a', 'b', 'c'] {
            s.register(&addr(c), 100 * IEUM, 100, &group(c), t).unwrap();
        }
        assert!(
            s.register(&addr('a'), 100 * IEUM, 100, &group('a'), t)
                .is_err()
        );
        assert!(
            s.register(&addr('d'), 99 * IEUM, 100, &group('d'), t)
                .is_err()
        );
        let reps = vec![addr('a'), addr('b'), addr('c')];
        let root = "0".repeat(64);
        let price = deal_price(GIB + 1, 30).unwrap();
        assert_eq!(price, 2 * 30 * PRICE_PER_GIB_DAY * 3);
        assert!(
            s.open_deal(&addr('e'), 0, price - 1, &root, GIB + 1, 30, &reps, t)
                .is_err()
        );
        let id = s
            .open_deal(&addr('e'), 0, price, &root, GIB + 1, 30, &reps, t)
            .unwrap();
        assert_eq!(s.providers[&addr('a')].used_bytes, GIB + 1);
        assert_eq!(s.total_locked(), 300 * IEUM + price);
        assert!(s.exit(&addr('a')).is_err());
        assert!(s.refund(&addr('e'), &id, t + 29 * DAY).is_err());
        assert!(s.refund(&addr('a'), &id, t + 30 * DAY).is_err());
        assert_eq!(s.refund(&addr('e'), &id, t + 30 * DAY).unwrap(), price);
        assert_eq!(s.exit(&addr('a')).unwrap(), 100 * IEUM);
        assert_eq!(s.total_locked(), 200 * IEUM);
    }

    #[test]
    fn deal_rejects_bad_replicas() {
        let mut s = StorageState::default();
        let t = REWARD_ACTIVATION_UNIX;
        s.register(&addr('a'), 100 * IEUM, 100, &group('a'), t)
            .unwrap();
        s.register(&addr('b'), 100 * IEUM, 100, &group('a'), t)
            .unwrap();
        s.register(&addr('c'), 100 * IEUM, 100, &group('c'), t)
            .unwrap();
        s.register(&addr('d'), 100 * IEUM, 100, &group('d'), t)
            .unwrap();
        let root = "1".repeat(64);
        let price = deal_price(10, 1).unwrap();
        let open = |s: &mut StorageState, owner: char, reps: [char; 3]| {
            let reps: Vec<_> = reps.iter().map(|c| addr(*c)).collect();
            s.open_deal(&addr(owner), 0, price, &root, 10, 1, &reps, t)
        };
        assert!(open(&mut s, 'e', ['a', 'b', 'c']).is_err(), "같은 대역");
        assert!(open(&mut s, 'e', ['a', 'a', 'c']).is_err(), "주소 중복");
        assert!(open(&mut s, 'a', ['a', 'c', 'd']).is_err(), "자기 자신");
        assert!(open(&mut s, 'e', ['a', 'c', 'f']).is_err(), "미등록");
        assert!(open(&mut s, 'e', ['a', 'c', 'd']).is_ok());
        assert!(
            s.open_deal(
                &addr('e'),
                1,
                deal_price(MAX_DEAL_BYTES, 1).unwrap(),
                &root,
                MAX_DEAL_BYTES,
                1,
                &[addr('a'), addr('c'), addr('d')],
                t
            )
            .is_ok()
        );
        assert!(StorageState::default().is_empty());
    }
}
