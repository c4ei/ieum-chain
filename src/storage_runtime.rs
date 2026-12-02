//! 파일 저장 확인 실행부(v8, S2b-2b). 검증자 노드 메모리에서만 동작하고 파일은 저장하지 않습니다.
//! 무작위 4 KiB 블록을 PeerId로 요청 → 증명 확인 → 통과 서명 전파 → 다음 날 정산 이벤트 조립.

use crate::network::StorageProofRequest;
use crate::node_emission::REWARD_EPOCH_SECONDS;
use crate::scheduled_event::{ScheduledEvent, ScheduledEventAction};
use crate::storage_market::{
    MAX_ATTESTATIONS, StorageProofAttestation, StorageState, settlement_event_id,
};
use ieum_storage::challenge::{BlockProof, block_count_for, parse_hash, verify_block_proof};
use rand_core::{OsRng, RngCore};
use std::collections::{BTreeMap, HashMap, HashSet};

/// 검증자 한 명이 하루에 보내는 확인 요청 상한입니다(블록 하나 약 5 KiB).
pub const DAILY_CHALLENGE_CAP: u32 = 2_000;
/// 한 번의 점검 주기에 새로 보내는 요청 상한입니다.
pub const CHALLENGES_PER_TICK: usize = 200;
/// 같은 날 같은 replica에 다시 묻는 최대 횟수입니다(연결 실패 대비).
pub const MAX_ATTEMPTS: u8 = 3;
/// 정산 이벤트 하나에 담는 서명 상한입니다(블록 전파 크기 2 MiB 안, 약 1 MB).
/// replica마다 필요한 3개만 담으므로 하루 1,000개 replica까지 정산합니다.
pub const MAX_EVENT_ATTESTATIONS: usize = 3_000;
/// 지난 며칠의 서명을 보관해 늦게라도 정산할 수 있게 합니다.
const KEEP_EPOCHS: u64 = 3;

/// 서명 전 확인 결과입니다. 코어가 검증자 키로 서명합니다.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassedCheck {
    pub deal_id: String,
    pub provider: String,
    pub epoch: u64,
    pub chunk_index: u64,
}

#[derive(Clone, Debug)]
struct Pending {
    deal_id: String,
    provider: String,
    epoch: u64,
    root_hex: String,
    size_bytes: u64,
    index: u64,
    block: u32,
}

#[derive(Default)]
pub struct StorageRuntime {
    attestations: BTreeMap<(u64, String, String, String), StorageProofAttestation>,
    pending: HashMap<u64, Pending>,
    attempts: HashMap<(String, String), u8>,
    attempts_epoch: u64,
    requests_today: u32,
    next_id: u64,
}

impl StorageRuntime {
    /// 오늘 아직 확인하지 못한 replica에 무작위 블록 요청을 만듭니다.
    /// `peers`는 지갑 서명으로 확인된 (제공자 주소 → PeerId)입니다.
    pub fn plan(
        &mut self,
        storage: &StorageState,
        peers: &HashMap<String, String>,
        now: u64,
        local_validator: &str,
    ) -> Vec<(u64, String, StorageProofRequest)> {
        let epoch = now / REWARD_EPOCH_SECONDS;
        if self.attempts_epoch != epoch {
            self.attempts_epoch = epoch;
            self.attempts.clear();
            self.requests_today = 0;
            self.pending.clear();
        }
        let busy: HashSet<_> = self
            .pending
            .values()
            .map(|p| (p.deal_id.clone(), p.provider.clone()))
            .collect();
        let mut out = Vec::new();
        for (deal_id, deal) in &storage.deals {
            let start = deal.start_at / REWARD_EPOCH_SECONDS;
            let end = deal.end_at / REWARD_EPOCH_SECONDS;
            if !(start..end).contains(&epoch) || deal.chunk_count == 0 {
                continue;
            }
            for provider in &deal.replicas {
                if out.len() >= CHALLENGES_PER_TICK || self.requests_today >= DAILY_CHALLENGE_CAP {
                    return out;
                }
                let key = (deal_id.clone(), provider.clone());
                let signed = self.attestations.contains_key(&(
                    epoch,
                    deal_id.clone(),
                    provider.clone(),
                    local_validator.to_string(),
                ));
                let tries = self.attempts.get(&key).copied().unwrap_or(0);
                let Some(peer) = peers.get(provider) else {
                    continue;
                };
                if signed || busy.contains(&key) || tries >= MAX_ATTEMPTS {
                    continue;
                }
                // 검증자가 지금 고르므로 제공자는 어느 블록을 물을지 미리 알 수 없습니다.
                let index = OsRng.next_u64() % deal.chunk_count;
                let blocks = block_count_for(deal.size_bytes, index).max(1);
                let block = (OsRng.next_u64() % u64::from(blocks)) as u32;
                self.next_id += 1;
                self.requests_today += 1;
                self.attempts.insert(key, tries + 1);
                self.pending.insert(
                    self.next_id,
                    Pending {
                        deal_id: deal_id.clone(),
                        provider: provider.clone(),
                        epoch,
                        root_hex: deal.merkle_root.clone(),
                        size_bytes: deal.size_bytes,
                        index,
                        block,
                    },
                );
                out.push((
                    self.next_id,
                    peer.clone(),
                    StorageProofRequest {
                        root_hex: deal.merkle_root.clone(),
                        index,
                        block,
                    },
                ));
            }
        }
        out
    }

    /// 응답을 메모리에서만 검증합니다. 통과하면 서명할 내용을, 아니면 None을 돌려줍니다.
    pub fn on_proof(
        &mut self,
        request_id: u64,
        result: Result<BlockProof, String>,
    ) -> Option<PassedCheck> {
        let pending = self.pending.remove(&request_id)?;
        let proof = result.ok()?;
        let root = parse_hash(&pending.root_hex).ok()?;
        verify_block_proof(
            &root,
            pending.size_bytes,
            pending.index,
            pending.block,
            &proof,
        )
        .ok()?;
        Some(PassedCheck {
            deal_id: pending.deal_id,
            provider: pending.provider,
            epoch: pending.epoch,
            chunk_index: pending.index,
        })
    }

    /// 자기 서명이나 전파받은 서명을 보관합니다. 현재 검증자의 최근 서명만 받습니다.
    pub fn insert(
        &mut self,
        attestation: StorageProofAttestation,
        validators: &HashSet<&str>,
        now: u64,
    ) -> Result<bool, String> {
        attestation.verify()?;
        let epoch = now / REWARD_EPOCH_SECONDS;
        if !attestation.passed
            || !validators.contains(attestation.validator_id.as_str())
            || attestation.epoch > epoch
            || attestation.epoch + KEEP_EPOCHS < epoch
        {
            return Ok(false);
        }
        let key = (
            attestation.epoch,
            attestation.deal_id.clone(),
            attestation.provider.clone(),
            attestation.validator_id.clone(),
        );
        if self.attestations.contains_key(&key) {
            return Ok(false);
        }
        self.attestations
            .retain(|(e, ..), _| *e + KEEP_EPOCHS >= epoch);
        let per_epoch = self
            .attestations
            .keys()
            .filter(|(e, ..)| *e == attestation.epoch)
            .count();
        if per_epoch >= MAX_ATTESTATIONS {
            return Ok(false);
        }
        self.attestations.insert(key, attestation);
        Ok(true)
    }

    /// 아직 정산하지 않은 지난 날짜 중 가장 이른 날의 정산 이벤트를 만듭니다.
    pub fn settlement_event(
        &self,
        storage: &StorageState,
        now: u64,
        validators: &HashSet<&str>,
        executed: &HashSet<String>,
    ) -> Option<ScheduledEvent> {
        let current = now / REWARD_EPOCH_SECONDS;
        for epoch in current.saturating_sub(KEEP_EPOCHS)..current {
            // 같은 날 이미 실행된 묶음 다음 번호를 씁니다. 이미 받은 replica는 다시 담지 않습니다.
            let part = (0..u32::MAX)
                .find(|p| !executed.contains(&settlement_event_id(epoch, *p)))
                .unwrap_or(u32::MAX);
            let id = settlement_event_id(epoch, part);
            // (deal, 제공자)마다 서명 3개씩만 담습니다. 키 순서라 모든 검증자가 같은 목록을 만듭니다.
            let mut groups = BTreeMap::<(&str, &str), Vec<&StorageProofAttestation>>::new();
            for ((e, deal, provider, _), a) in &self.attestations {
                let paid = storage
                    .deals
                    .get(deal)
                    .is_none_or(|d| d.already_paid(provider, epoch));
                if *e == epoch && !paid && validators.contains(a.validator_id.as_str()) {
                    groups.entry((deal, provider)).or_default().push(a);
                }
            }
            let mut attestations = Vec::new();
            for list in groups.values() {
                if list.len() < crate::storage_market::STORAGE_MIN_ATTESTERS {
                    continue;
                }
                if attestations.len() + crate::storage_market::STORAGE_MIN_ATTESTERS
                    > MAX_EVENT_ATTESTATIONS
                {
                    break;
                }
                attestations.extend(
                    list.iter()
                        .take(crate::storage_market::STORAGE_MIN_ATTESTERS)
                        .map(|a| (*a).clone()),
                );
            }
            let Ok(payments) =
                storage.calculate_settlement(epoch, current, &attestations, validators)
            else {
                continue;
            };
            if payments.is_empty() {
                continue;
            }
            return Some(ScheduledEvent {
                id,
                execute_at: (epoch + 1) * REWARD_EPOCH_SECONDS,
                action: ScheduledEventAction::StorageDailySettlement {
                    epoch,
                    part,
                    attestations,
                    payments,
                },
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node_emission::{IEUM, REWARD_ACTIVATION_UNIX};
    use crate::storage_market::deal_price;
    use crate::wallet::Wallet;
    use ieum_storage::store::ChunkStore;

    fn addr(c: char) -> String {
        format!("0x{}", c.to_string().repeat(40))
    }

    #[test]
    fn challenge_verify_sign_and_settle() {
        let dir = std::env::temp_dir().join(format!("ieum-sr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("f.bin");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
        std::fs::write(&file, &data).unwrap();
        let store = ChunkStore::open(dir.join("s"), u64::MAX).unwrap();
        let manifest = store.import(&file).unwrap();

        let t = REWARD_ACTIVATION_UNIX + 5 * REWARD_EPOCH_SECONDS;
        let mut market = StorageState::default();
        for (i, c) in ['a', 'b', 'c'].iter().enumerate() {
            market
                .register(&addr(*c), 100 * IEUM, 100, &format!("{i}").repeat(16), t)
                .unwrap();
        }
        let reps = vec![addr('a'), addr('b'), addr('c')];
        let size = manifest.size_bytes;
        let deal_id = market
            .open_deal(
                &addr('e'),
                0,
                deal_price(size, 3).unwrap(),
                &manifest.root_hex,
                size,
                3,
                &reps,
                t,
            )
            .unwrap();

        let validators: Vec<_> = (1..=3u8).map(|i| Wallet::from_seed([i; 32])).collect();
        let ids: Vec<String> = validators.iter().map(|w| w.address()).collect();
        let active: HashSet<&str> = ids.iter().map(String::as_str).collect();
        // 제공자 a만 PeerId를 알립니다.
        let peers = HashMap::from([(addr('a'), "peer-a".to_string())]);
        let day1 = t + 60;
        let mut runtimes: Vec<StorageRuntime> = (0..3).map(|_| StorageRuntime::default()).collect();
        let mut shared = StorageRuntime::default();
        for (runtime, wallet) in runtimes.iter_mut().zip(&validators) {
            let plan = runtime.plan(&market, &peers, day1, &wallet.address());
            assert_eq!(plan.len(), 1);
            let (id, peer, req) = &plan[0];
            assert_eq!(peer, "peer-a");
            assert!(
                runtime
                    .plan(&market, &peers, day1, &wallet.address())
                    .is_empty(),
                "대기 중 중복 없음"
            );
            let proof = store
                .respond_block(&req.root_hex, req.index, req.block)
                .unwrap();
            let check = runtime.on_proof(*id, Ok(proof)).unwrap();
            let mut att = StorageProofAttestation {
                deal_id: check.deal_id,
                provider: check.provider,
                epoch: check.epoch,
                chunk_index: check.chunk_index,
                passed: true,
                validator_id: wallet.address(),
                signature_hex: String::new(),
            };
            att.signature_hex = wallet.sign_bytes(&att.bytes_to_sign());
            assert!(shared.insert(att.clone(), &active, day1).unwrap());
            assert!(!shared.insert(att, &active, day1).unwrap(), "중복 무시");
        }
        // 틀린 증명은 통과로 보지 않습니다.
        let mut bad = StorageRuntime::default();
        let plan = bad.plan(&market, &peers, day1, "other");
        let (id, _, req) = &plan[0];
        let mut proof = store
            .respond_block(&req.root_hex, req.index, req.block)
            .unwrap();
        proof.block_hex.replace_range(
            0..2,
            if &proof.block_hex[..2] == "00" {
                "11"
            } else {
                "00"
            },
        );
        assert!(bad.on_proof(*id, Ok(proof)).is_none());
        assert!(bad.on_proof(999, Err("x".into())).is_none());

        let executed = HashSet::new();
        assert!(
            shared
                .settlement_event(&market, day1, &active, &executed)
                .is_none(),
            "당일 정산 불가"
        );
        let day2 = day1 + REWARD_EPOCH_SECONDS;
        let event = shared
            .settlement_event(&market, day2, &active, &executed)
            .unwrap();
        let ScheduledEventAction::StorageDailySettlement {
            payments,
            attestations,
            epoch,
            ..
        } = &event.action
        else {
            panic!()
        };
        assert_eq!(*epoch, day1 / REWARD_EPOCH_SECONDS);
        assert_eq!(attestations.len(), 3);
        assert_eq!(payments.len(), 1);
        assert_eq!(payments[0].provider, addr('a'));
        assert_eq!(
            market
                .calculate_settlement(*epoch, day2 / REWARD_EPOCH_SECONDS, attestations, &active)
                .unwrap(),
            *payments
        );
        market.apply_settlement(*epoch, 0, payments, day2).unwrap();
        let done = HashSet::from([event.id.clone()]);
        assert!(
            shared
                .settlement_event(&market, day2, &active, &done)
                .is_none()
        );
        let _ = deal_id;
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn daily_cap_and_attempt_limit() {
        let t = REWARD_ACTIVATION_UNIX;
        let mut market = StorageState::default();
        for (i, c) in ['a', 'b', 'c'].iter().enumerate() {
            market
                .register(&addr(*c), 100 * IEUM, 100, &format!("{i}").repeat(16), t)
                .unwrap();
        }
        let reps = vec![addr('a'), addr('b'), addr('c')];
        market
            .open_deal(
                &addr('e'),
                0,
                deal_price(10, 2).unwrap(),
                &"3".repeat(64),
                10,
                2,
                &reps,
                t,
            )
            .unwrap();
        let peers: HashMap<_, _> = reps.iter().map(|r| (r.clone(), format!("p{r}"))).collect();
        let mut runtime = StorageRuntime::default();
        let mut sent = 0;
        for _ in 0..5 {
            let plan = runtime.plan(&market, &peers, t + 10, "me");
            for (id, ..) in &plan {
                assert!(runtime.on_proof(*id, Err("timeout".into())).is_none());
            }
            sent += plan.len();
        }
        assert_eq!(sent, 3 * MAX_ATTEMPTS as usize);
        // 다음 날은 다시 시도합니다.
        assert_eq!(
            runtime
                .plan(&market, &peers, t + REWARD_EPOCH_SECONDS + 10, "me")
                .len(),
            3
        );
    }
}
