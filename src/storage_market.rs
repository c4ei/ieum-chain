//! 파일 저장 시장(프로토콜 v8, S2a): 제공자 등록부, deal 예치, 종료 후 환불.
//! 메인 노드는 파일을 보관하지 않고 이 장부만 기록합니다. 증명·정산은 S2b에서 붙입니다.

use crate::model::Address;
use crate::node_emission::{HALVING_SECONDS, IEUM, REWARD_ACTIVATION_UNIX, REWARD_EPOCH_SECONDS};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};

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
/// 하루 보관 확인에 필요한 서로 다른 검증자 수입니다.
pub const STORAGE_MIN_ATTESTERS: usize = 3;
/// 마지막 날 정산이 들어올 시간을 남기고 환불합니다.
pub const REFUND_GRACE_SECONDS: u64 = 2 * REWARD_EPOCH_SECONDS;
pub const MAX_ATTESTATIONS: usize = 10_000;
/// 이 일수 연속으로 확인을 통과하지 못한 replica는 담보를 깎고 다른 제공자로 옮깁니다.
pub const MAX_MISSED_DAYS: u64 = 3;
/// 연속 실패 한 번에 깎는 담보 비율(10%)입니다. 깎은 몫은 파일 주인에게 보상합니다.
pub const STORAGE_SLASH_BPS: u128 = 1_000;

/// 검증자가 제공자에게 무작위 조각을 받아 Merkle 증명을 확인한 결과입니다.
/// 조각 번호는 검증자가 확인 시점에 무작위로 고르므로 제공자가 미리 알 수 없습니다.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StorageProofAttestation {
    pub deal_id: String,
    pub provider: Address,
    pub epoch: u64,
    pub chunk_index: u64,
    pub passed: bool,
    pub validator_id: String,
    pub signature_hex: String,
}

impl StorageProofAttestation {
    pub fn bytes_to_sign(&self) -> Vec<u8> {
        format!(
            "ieum-storage-proof-v1:{}:{}:{}:{}:{}:{}",
            self.deal_id,
            self.provider,
            self.epoch,
            self.chunk_index,
            self.passed,
            self.validator_id
        )
        .into_bytes()
    }

    pub fn verify(&self) -> Result<(), String> {
        crate::wallet::verify_signature(
            &self.validator_id,
            &self.bytes_to_sign(),
            &self.signature_hex,
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoragePayment {
    pub deal_id: String,
    pub provider: Address,
    #[serde(with = "crate::model::decimal_u128")]
    pub amount: u128,
}

/// 하루 정산 이벤트 ID입니다. replica가 많으면 같은 날을 여러 묶음(part)으로 나눕니다.
pub fn settlement_event_id(epoch: u64, part: u32) -> String {
    if part == 0 {
        format!("ieum-storage-settle-v1-{epoch}")
    } else {
        format!("ieum-storage-settle-v1-{epoch}-{part}")
    }
}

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
    /// replica별 맡은 날(epoch)입니다. 교체된 제공자는 이 날부터 다시 3일 여유를 받습니다.
    #[serde(default)]
    pub assigned_epochs: Vec<u64>,
    /// replica별 마지막으로 하루 몫을 받은 날입니다(0 = 아직 없음). 같은 날 두 번 받지 않게 합니다.
    #[serde(default)]
    pub last_paid: Vec<u64>,
}

impl StorageDeal {
    fn slot(&self, provider: &str) -> Option<usize> {
        self.replicas.iter().position(|r| r == provider)
    }
    pub fn paid_on(&self, index: usize) -> u64 {
        self.last_paid.get(index).copied().unwrap_or(0)
    }
    fn assigned_on(&self, index: usize) -> u64 {
        self.assigned_epochs
            .get(index)
            .copied()
            .unwrap_or(self.start_at / REWARD_EPOCH_SECONDS)
    }
    pub fn active_on(&self, epoch: u64) -> bool {
        (self.start_at / REWARD_EPOCH_SECONDS..self.end_at / REWARD_EPOCH_SECONDS).contains(&epoch)
    }
    pub fn already_paid(&self, provider: &str, epoch: u64) -> bool {
        self.slot(provider)
            .is_some_and(|i| self.paid_on(i) >= epoch)
    }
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
                assigned_epochs: vec![timestamp / REWARD_EPOCH_SECONDS; REPLICAS],
                last_paid: vec![0; REPLICAS],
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
        if timestamp < deal.end_at.saturating_add(REFUND_GRACE_SECONDS) {
            return Err("deal 기간이 끝나고 2일 뒤에 환불받을 수 있습니다.".into());
        }
        let deal = self.deals.remove(deal_id).ok_or("없는 deal입니다.")?;
        for replica in &deal.replicas {
            if let Some(p) = self.providers.get_mut(replica) {
                p.used_bytes = p.used_bytes.saturating_sub(deal.size_bytes);
            }
        }
        Ok(deal.escrow)
    }

    /// 지난 하루(epoch)의 확인 서명으로 replica별 하루 몫을 계산합니다. 모든 검증자가 같은 결과를 내야 합니다.
    /// 검증자 3명 이상이 통과로 서명한 replica만 받고, 실패한 날 몫은 예치금에 남습니다.
    pub fn calculate_settlement(
        &self,
        epoch: u64,
        current_epoch: u64,
        attestations: &[StorageProofAttestation],
        validators: &HashSet<&str>,
    ) -> Result<Vec<StoragePayment>, String> {
        if epoch >= current_epoch {
            return Err("저장 정산은 지난 날짜만 할 수 있습니다.".into());
        }
        if attestations.len() > MAX_ATTESTATIONS {
            return Err("저장 확인 서명이 너무 많습니다.".into());
        }
        let mut seen = HashSet::new();
        let mut passed = BTreeMap::<(&str, &str), usize>::new();
        for item in attestations {
            item.verify()?;
            if !seen.insert((&item.deal_id, &item.provider, &item.validator_id)) {
                return Err("같은 검증자의 저장 확인 서명이 겹칩니다.".into());
            }
            let Some(deal) = self.deals.get(&item.deal_id) else {
                continue;
            };
            if item.epoch != epoch
                || !item.passed
                || !validators.contains(item.validator_id.as_str())
                || !deal.replicas.contains(&item.provider)
                || item.chunk_index >= deal.chunk_count
            {
                continue;
            }
            *passed.entry((&item.deal_id, &item.provider)).or_default() += 1;
        }
        let mut remaining = BTreeMap::<&str, u128>::new();
        let mut payments = Vec::new();
        for ((deal_id, provider), count) in passed {
            let deal = &self.deals[deal_id];
            if count < STORAGE_MIN_ATTESTERS
                || !deal.active_on(epoch)
                || deal.already_paid(provider, epoch)
            {
                continue;
            }
            let left = remaining.entry(deal_id).or_insert(deal.escrow);
            let share = u128::from(gib_ceil(deal.size_bytes))
                .saturating_mul(deal.price_per_gib_day)
                .min(*left);
            if share == 0 {
                continue;
            }
            *left -= share;
            payments.push(StoragePayment {
                deal_id: deal_id.to_string(),
                provider: provider.to_string(),
                amount: share,
            });
        }
        Ok(payments)
    }

    /// 정산 몫을 예치금에서 빼고 (받을 주소, 금액)을 돌려줍니다.
    /// 첫 묶음(part 0)에서는 3일 연속 실패한 replica의 담보를 깎아 주인에게 보상하고 다른 제공자로 옮깁니다.
    pub fn apply_settlement(
        &mut self,
        epoch: u64,
        part: u32,
        payments: &[StoragePayment],
        timestamp: u64,
    ) -> Result<Vec<(Address, u128)>, String> {
        let mut credits = Vec::with_capacity(payments.len());
        for payment in payments {
            let deal = self
                .deals
                .get_mut(&payment.deal_id)
                .ok_or("정산할 deal이 없습니다.")?;
            let slot = deal
                .slot(&payment.provider)
                .ok_or("deal의 제공자가 아닙니다.")?;
            if deal.paid_on(slot) >= epoch {
                return Err("같은 날 같은 replica를 두 번 정산할 수 없습니다.".into());
            }
            deal.escrow = deal
                .escrow
                .checked_sub(payment.amount)
                .ok_or("deal 예치금보다 많이 정산할 수 없습니다.")?;
            if deal.last_paid.len() != deal.replicas.len() {
                deal.last_paid.resize(deal.replicas.len(), 0);
            }
            deal.last_paid[slot] = epoch;
            credits.push((payment.provider.clone(), payment.amount));
        }
        if part == 0 {
            credits.extend(self.sweep_failures(epoch, timestamp));
        }
        Ok(credits)
    }

    /// epoch 전 3일(epoch-3 ~ epoch-1) 동안 한 번도 받지 못한 replica를 처리합니다.
    /// 정산 이벤트는 그날 누군가 통과했을 때만 생기므로 검증자 쪽 장애로 모두 깎이지는 않습니다.
    fn sweep_failures(&mut self, epoch: u64, timestamp: u64) -> Vec<(Address, u128)> {
        let mut failed = Vec::new();
        for (deal_id, deal) in &self.deals {
            if epoch < MAX_MISSED_DAYS || !deal.active_on(epoch) {
                continue;
            }
            let window_start = epoch - MAX_MISSED_DAYS;
            for (slot, provider) in deal.replicas.iter().enumerate() {
                if deal.assigned_on(slot) <= window_start && deal.paid_on(slot) < window_start {
                    failed.push((deal_id.clone(), slot, provider.clone()));
                }
            }
        }
        let mut credits = Vec::new();
        for (deal_id, slot, provider) in failed {
            let owner = self.deals[&deal_id].owner.clone();
            if let Some(p) = self.providers.get_mut(&provider) {
                let cut = p.bond * STORAGE_SLASH_BPS / 10_000;
                p.bond -= cut;
                if cut > 0 {
                    credits.push((owner, cut));
                }
            }
            self.replace_replica(&deal_id, slot, epoch, timestamp);
        }
        credits
    }

    /// 남은 replica와 다른 대역, 남은 용량, 현재 요구 담보를 갖춘 제공자 중 가장 덜 바쁜 곳으로 옮깁니다.
    /// 후보가 없으면 그대로 두고 3일 뒤 다시 확인합니다. 새 제공자는 남은 replica에서 조각을 받아 옵니다.
    fn replace_replica(&mut self, deal_id: &str, slot: usize, epoch: u64, timestamp: u64) {
        let deal = &self.deals[deal_id];
        let old = deal.replicas[slot].clone();
        let size = deal.size_bytes;
        let taken: BTreeSet<&str> = deal
            .replicas
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != slot)
            .filter_map(|(_, r)| self.providers.get(r).map(|p| p.network_group.as_str()))
            .collect();
        let candidate = self
            .providers
            .iter()
            .filter(|(a, p)| {
                !deal.replicas.contains(a)
                    && **a != deal.owner
                    && !taken.contains(p.network_group.as_str())
                    && p.bond >= required_bond(timestamp)
                    && (p.capacity_gib * GIB).saturating_sub(p.used_bytes) >= size
            })
            .min_by_key(|(a, p)| (p.used_bytes, (*a).clone()))
            .map(|(a, _)| a.clone());
        let deal = self.deals.get_mut(deal_id).expect("deal");
        let start = deal.start_at / REWARD_EPOCH_SECONDS;
        deal.assigned_epochs.resize(deal.replicas.len(), start);
        deal.last_paid.resize(deal.replicas.len(), 0);
        deal.assigned_epochs[slot] = epoch;
        let Some(new) = candidate else {
            return;
        };
        deal.replicas[slot] = new.clone();
        deal.last_paid[slot] = 0;
        if let Some(p) = self.providers.get_mut(&old) {
            p.used_bytes = p.used_bytes.saturating_sub(size);
        }
        if let Some(p) = self.providers.get_mut(&new) {
            p.used_bytes += size;
        }
    }

    /// RPC 제출 전 미리 확인합니다. 복사본에 적용해 보고 실패하면 거절합니다.
    pub fn precheck(
        &self,
        action: &crate::model::TransactionAction,
        from: &str,
        amount: u128,
        nonce: u64,
        now: u64,
    ) -> Result<(), String> {
        use crate::model::TransactionAction as A;
        let mut copy = self.clone();
        match action {
            A::StorageRegister {
                capacity_gib,
                network_group,
            } => copy.register(from, amount, *capacity_gib, network_group, now),
            A::StorageDeal {
                merkle_root,
                size_bytes,
                days,
                replicas,
            } => copy
                .open_deal(
                    from,
                    nonce,
                    amount,
                    merkle_root,
                    *size_bytes,
                    *days,
                    replicas,
                    now,
                )
                .map(|_| ()),
            A::StorageRefund { deal_id } => copy.refund(from, deal_id, now).map(|_| ()),
            A::StorageExit => copy.exit(from).map(|_| ()),
            _ => Ok(()),
        }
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
        assert!(s.refund(&addr('e'), &id, t + 31 * DAY).is_err());
        assert!(s.refund(&addr('a'), &id, t + 32 * DAY).is_err());
        assert_eq!(s.refund(&addr('e'), &id, t + 32 * DAY).unwrap(), price);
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

    #[test]
    fn settlement_pays_only_replicas_with_three_passes() {
        use crate::wallet::Wallet;
        let validators: Vec<_> = (1..=4u8).map(|i| Wallet::from_seed([i; 32])).collect();
        let ids: Vec<String> = validators.iter().map(|w| w.address()).collect();
        let active: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut s = StorageState::default();
        let t = REWARD_ACTIVATION_UNIX;
        for c in ['a', 'b', 'c'] {
            s.register(&addr(c), 100 * IEUM, 100, &group(c), t).unwrap();
        }
        let reps = vec![addr('a'), addr('b'), addr('c')];
        let price = deal_price(10, 2).unwrap();
        let id = s
            .open_deal(&addr('e'), 0, price, &"2".repeat(64), 10, 2, &reps, t)
            .unwrap();
        let epoch = t / DAY;
        let att = |w: &Wallet, provider: char, passed: bool| {
            let mut a = StorageProofAttestation {
                deal_id: id.clone(),
                provider: addr(provider),
                epoch,
                chunk_index: 0,
                passed,
                validator_id: w.address(),
                signature_hex: String::new(),
            };
            a.signature_hex = w.sign_bytes(&a.bytes_to_sign());
            a
        };
        let mut list = Vec::new();
        for w in &validators[..3] {
            list.push(att(w, 'a', true));
        }
        list.push(att(&validators[0], 'b', true));
        list.push(att(&validators[1], 'b', true));
        list.push(att(&validators[2], 'b', false));
        assert!(
            s.calculate_settlement(epoch, epoch, &list, &active)
                .is_err(),
            "오늘은 정산 불가"
        );
        let pay = s
            .calculate_settlement(epoch, epoch + 1, &list, &active)
            .unwrap();
        assert_eq!(pay.len(), 1);
        assert_eq!(
            (pay[0].provider.clone(), pay[0].amount),
            (addr('a'), PRICE_PER_GIB_DAY)
        );
        let mut dup = list.clone();
        dup.push(list[0].clone());
        assert!(
            s.calculate_settlement(epoch, epoch + 1, &dup, &active)
                .is_err()
        );
        let mut forged = list.clone();
        forged[0].passed = false;
        assert!(
            s.calculate_settlement(epoch, epoch + 1, &forged, &active)
                .is_err()
        );
        let outsider: HashSet<&str> = ids[1..].iter().map(String::as_str).collect();
        assert!(
            s.calculate_settlement(epoch, epoch + 1, &list, &outsider)
                .unwrap()
                .is_empty()
        );
        let credits = s.apply_settlement(epoch, 1, &pay, t).unwrap();
        assert_eq!(credits, vec![(addr('a'), PRICE_PER_GIB_DAY)]);
        assert_eq!(s.deals[&id].escrow, price - PRICE_PER_GIB_DAY);
        // 기간 밖 날짜는 지급하지 않습니다.
        let late: Vec<_> = list
            .iter()
            .map(|a| {
                let mut a = a.clone();
                a.epoch = epoch + 2;
                let w = validators
                    .iter()
                    .find(|w| w.address() == a.validator_id)
                    .unwrap();
                a.signature_hex = w.sign_bytes(&a.bytes_to_sign());
                a
            })
            .collect();
        assert!(
            s.calculate_settlement(epoch + 2, epoch + 3, &late, &active)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn three_missed_days_slash_and_replace_replica() {
        let mut s = StorageState::default();
        let t = REWARD_ACTIVATION_UNIX - REWARD_ACTIVATION_UNIX % DAY + 10 * DAY;
        for c in ['a', 'b', 'c', 'd'] {
            s.register(&addr(c), 100 * IEUM, 100, &group(c), t).unwrap();
        }
        let reps = vec![addr('a'), addr('b'), addr('c')];
        let price = deal_price(10, 10).unwrap();
        let id = s
            .open_deal(&addr('e'), 0, price, &"5".repeat(64), 10, 10, &reps, t)
            .unwrap();
        let e0 = t / DAY;
        let pay = |who: char, amount| StoragePayment {
            deal_id: id.clone(),
            provider: addr(who),
            amount,
        };
        // a·b만 매일 받고 c는 3일 동안 한 번도 못 받습니다.
        for day in 0..3 {
            let credits = s
                .apply_settlement(e0 + day, 0, &[pay('a', 1), pay('b', 1)], t + day * DAY)
                .unwrap();
            assert_eq!(credits.len(), 2, "아직 3일이 안 됨");
        }
        assert!(
            s.apply_settlement(e0 + 2, 1, &[pay('a', 1)], t).is_err(),
            "같은 날 두 번 정산 불가"
        );
        let credits = s
            .apply_settlement(e0 + 3, 0, &[pay('a', 1), pay('b', 1)], t + 3 * DAY)
            .unwrap();
        assert!(
            credits.contains(&(addr('e'), 10 * IEUM)),
            "c 담보 10%를 주인에게"
        );
        assert_eq!(s.providers[&addr('c')].bond, 90 * IEUM);
        assert_eq!(s.providers[&addr('c')].used_bytes, 0);
        assert_eq!(s.providers[&addr('d')].used_bytes, 10);
        assert_eq!(s.deals[&id].replicas[2], addr('d'));
        // 새 제공자 d는 맡은 날부터 3일 여유가 있습니다.
        for day in 4..6 {
            let credits = s
                .apply_settlement(e0 + day, 0, &[pay('a', 1), pay('b', 1)], t + day * DAY)
                .unwrap();
            assert_eq!(credits.len(), 2);
        }
        let credits = s
            .apply_settlement(e0 + 6, 0, &[pay('a', 1), pay('b', 1)], t + 6 * DAY)
            .unwrap();
        assert!(
            credits.contains(&(addr('e'), 10 * IEUM)),
            "d도 3일 실패하면 깎임"
        );
        // 다른 대역 후보가 없으면(c는 담보 부족) 그대로 둡니다.
        assert_eq!(s.deals[&id].replicas[2], addr('d'));
        assert!(
            s.precheck(
                &crate::model::TransactionAction::StorageExit,
                &addr('d'),
                0,
                0,
                t
            )
            .is_err()
        );
        assert!(
            s.precheck(
                &crate::model::TransactionAction::StorageRefund {
                    deal_id: id.clone()
                },
                &addr('e'),
                0,
                0,
                t
            )
            .is_err()
        );
    }
}
