use crate::archive::StateSnapshot;
use crate::chain::Blockchain;
use crate::consensus::{
    BftConsensus, ConsensusMessage, ConsensusPhase, DoubleVoteEvidence, FinalityCertificate,
    SignedProposal, Validator, VoteType,
};
use crate::consensus_era::{RoundChangeValidValue, SignedRoundChange};
use crate::model::Block;
use crate::scheduled_event::{EventSchedule, MAX_CLOCK_DRIFT_SECONDS};
use crate::signer::ValidatorSigner;
use crate::snapshot_sync::{SnapshotAttestation, SnapshotCertificate};
use crate::wallet::Wallet;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub struct ConsensusTimeouts {
    pub propose: Duration,
    pub prevote: Duration,
    pub precommit: Duration,
}

impl ConsensusTimeouts {
    pub fn uniform(timeout: Duration) -> Self {
        Self {
            propose: timeout,
            prevote: timeout,
            precommit: timeout,
        }
    }

    fn for_phase(self, phase: ConsensusPhase) -> Duration {
        match phase {
            ConsensusPhase::Waiting | ConsensusPhase::Propose => self.propose,
            ConsensusPhase::Prevote => self.prevote,
            ConsensusPhase::Precommit | ConsensusPhase::Finalized => self.precommit,
        }
    }
}

/// P2P 어댑터와 독립적으로 테스트 가능한 실제 합의 실행 코어입니다.
/// 후보 블록은 메모리에만 보관하고 2/3 초과 precommit 뒤에만 체인에 저장합니다.
pub struct ConsensusRuntime {
    pub chain: Blockchain,
    consensus: BftConsensus,
    validator: ValidatorSigner,
    pending: Option<Block>,
    valid_block: Option<Block>,
    valid_round_prevotes: Vec<ConsensusMessage>,
    deadline: Instant,
    timeouts: ConsensusTimeouts,
    validators: Vec<Validator>,
    validator_peer_ids: HashSet<String>,
    precommits: Vec<ConsensusMessage>,
    deferred_votes: Vec<ConsensusMessage>,
    round_change_votes: HashMap<(u64, u32), Vec<SignedRoundChange>>,
    finalized: Vec<FinalityCertificate>,
    pending_finalized: Vec<FinalityCertificate>,
    event_schedule: EventSchedule,
    validator_interest_policy: crate::validator_interest::ValidatorInterestPolicy,
    holder_reward_policy: crate::holder_rewards::HolderRewardPolicy,
    upgrade_schedule: crate::upgrade::UpgradeSchedule,
}

impl ConsensusRuntime {
    pub fn sign_snapshot_attestation(
        &self,
        snapshot: &StateSnapshot,
    ) -> Result<SnapshotAttestation, String> {
        let canonical = self
            .chain
            .block_by_height(snapshot.height)
            .ok_or("snapshot 높이의 확정 블록을 찾을 수 없습니다.")?;
        if snapshot.block_hash != canonical.hash {
            return Err("canonical 확정 블록과 다른 snapshot에는 서명할 수 없습니다.".into());
        }
        SnapshotAttestation::sign(snapshot, &self.validator)
    }

    pub fn new(
        chain: Blockchain,
        validators: Vec<Validator>,
        validator: Wallet,
        timeout: Duration,
    ) -> Result<Self, String> {
        Self::with_timeouts(
            chain,
            validators,
            validator,
            ConsensusTimeouts::uniform(timeout),
        )
    }

    pub fn with_timeouts(
        chain: Blockchain,
        validators: Vec<Validator>,
        validator: Wallet,
        timeouts: ConsensusTimeouts,
    ) -> Result<Self, String> {
        Self::with_signer(chain, validators, validator.into(), timeouts)
    }

    pub fn with_signer(
        chain: Blockchain,
        validators: Vec<Validator>,
        validator: ValidatorSigner,
        timeouts: ConsensusTimeouts,
    ) -> Result<Self, String> {
        let next_height = chain.blocks.last().map(|b| b.height + 1).unwrap_or(1);
        let mut consensus = BftConsensus::new(validators.clone())?;
        consensus.start_round(next_height, 0)?;
        let deadline = Instant::now() + timeouts.propose;
        Ok(Self {
            chain,
            consensus,
            validator,
            pending: None,
            valid_block: None,
            valid_round_prevotes: Vec::new(),
            deadline,
            timeouts,
            validators,
            validator_peer_ids: HashSet::new(),
            precommits: Vec::new(),
            deferred_votes: Vec::new(),
            round_change_votes: HashMap::new(),
            finalized: Vec::new(),
            pending_finalized: Vec::new(),
            event_schedule: EventSchedule::default(),
            validator_interest_policy: crate::validator_interest::ValidatorInterestPolicy::default(
            ),
            holder_reward_policy: crate::holder_rewards::HolderRewardPolicy::default(),
            upgrade_schedule: crate::upgrade::UpgradeSchedule::default(),
        })
    }
    pub fn set_upgrade_schedule(&mut self, schedule: crate::upgrade::UpgradeSchedule) {
        self.upgrade_schedule = schedule;
    }

    pub fn set_validator_peer_ids(&mut self, peer_ids: HashSet<String>) {
        self.validator_peer_ids = peer_ids;
    }

    /// 통과한 저장 확인에 검증자 키로 서명합니다.
    pub fn sign_storage_attestation(
        &self,
        check: crate::storage_runtime::PassedCheck,
    ) -> Result<crate::storage_market::StorageProofAttestation, String> {
        let mut attestation = crate::storage_market::StorageProofAttestation {
            deal_id: check.deal_id,
            provider: check.provider,
            epoch: check.epoch,
            chunk_index: check.chunk_index,
            passed: true,
            validator_id: self.validator.address(),
            signature_hex: String::new(),
        };
        attestation.signature_hex = self.validator.sign_bytes(&attestation.bytes_to_sign())?;
        Ok(attestation)
    }

    pub fn sign_node_service_attestation(
        &self,
        peer_id: String,
        reward_address: String,
        observed_at: u64,
        uptime_bps: u16,
        network_group: String,
    ) -> Result<crate::node_emission::NodeServiceAttestation, String> {
        let mut attestation = crate::node_emission::NodeServiceAttestation {
            peer_id,
            reward_address,
            epoch: observed_at / crate::node_emission::REWARD_EPOCH_SECONDS,
            observed_at,
            uptime_bps,
            network_group,
            validator_id: self.validator.address(),
            signature_hex: String::new(),
        };
        attestation.signature_hex = self.validator.sign_bytes(&attestation.bytes_to_sign())?;
        Ok(attestation)
    }

    pub fn set_event_schedule(&mut self, schedule: EventSchedule) -> Result<(), String> {
        schedule.validate()?;
        self.event_schedule = schedule;
        Ok(())
    }

    pub fn set_holder_reward_policy(
        &mut self,
        policy: crate::holder_rewards::HolderRewardPolicy,
    ) -> Result<(), String> {
        policy.validate()?;
        self.holder_reward_policy = policy;
        Ok(())
    }

    pub fn set_validator_interest_policy(
        &mut self,
        policy: crate::validator_interest::ValidatorInterestPolicy,
    ) -> Result<(), String> {
        policy.validate()?;
        self.validator_interest_policy = policy;
        Ok(())
    }

    pub fn make_proposal(&self, block: Block) -> Result<SignedProposal, String> {
        if self.consensus.phase() != ConsensusPhase::Propose {
            return Err("현재 단계에서는 새 블록 제안을 만들 수 없습니다.".into());
        }
        if self.validator.address() != self.consensus.expected_proposer() {
            return Err("이 노드는 현재 라운드 제안자가 아닙니다.".into());
        }
        let (block, valid_round, valid_round_prevotes) =
            match (self.valid_block.as_ref(), self.consensus.valid_value()) {
                (Some(valid_block), Some((valid_hash, valid_round)))
                    if valid_block.hash == valid_hash =>
                {
                    // 라운드 변경 메시지가 빠르게 연속 도착하면 runtime 캐시보다
                    // consensus의 검증 완료 투표 기록이 더 최신일 수 있습니다. 잠긴
                    // 노드가 새 제안을 안전하게 해제할 수 있도록 증명을 원본 기록에서
                    // 다시 구성하고, 캐시는 하위 호환 복구용으로만 사용합니다.
                    let reconstructed = self.consensus.prevote_certificate(valid_hash, valid_round);
                    let proof = if reconstructed.is_empty() {
                        self.valid_round_prevotes.clone()
                    } else {
                        reconstructed
                    };
                    if proof.is_empty() {
                        return Err(
                            "valid value의 prevote 증명을 복구하지 못해 충돌 제안을 보류합니다."
                                .into(),
                        );
                    }
                    (valid_block.clone(), Some(valid_round), proof)
                }
                (None, Some(_)) => {
                    return Err(
                        "valid value의 블록 본문을 복구하지 못해 충돌 제안을 보류합니다.".into(),
                    );
                }
                (Some(_), Some(_)) => {
                    return Err("valid value와 보관 블록이 달라 충돌 제안을 보류합니다.".into());
                }
                (_, None) => (block, None, Vec::new()),
            };
        let proposer_id = self.validator.address();
        let signature = self.validator.sign_bytes(&SignedProposal::bytes_to_sign(
            block.height,
            self.consensus.round(),
            &proposer_id,
            &block.hash,
            valid_round,
            &valid_round_prevotes,
        ))?;
        SignedProposal::from_signature(
            block.height,
            self.consensus.round(),
            proposer_id,
            block,
            valid_round,
            valid_round_prevotes,
            signature,
        )
    }

    pub fn receive_proposal(
        &mut self,
        proposal: SignedProposal,
    ) -> Result<ConsensusMessage, String> {
        let previous = self
            .chain
            .blocks
            .last()
            .ok_or("제네시스 블록이 없습니다.")?;
        if proposal.block.previous_hash != previous.hash
            || proposal.block.height != previous.height + 1
        {
            return Err("제안 블록이 현재 체인의 다음 블록이 아닙니다.".into());
        }
        self.validate_scheduled_block(&proposal.block)?;
        // 확정 뒤 적용에 실패할 블록(잔액·nonce·EVM 오류)에는 투표하지 않아 체인 정지를 막습니다.
        self.chain.check_block(&proposal.block)?;
        self.consensus.handle_proposal(&proposal)?;
        if let Some(valid_round) = proposal.valid_round
            && self.consensus.valid_value() == Some((proposal.block.hash.as_str(), valid_round))
        {
            // 재제안된 valid value의 본문과 증명을 보관해야, 이 노드가 제안자가 됐을 때
            // "본문을 복구하지 못해 충돌 제안을 보류"하며 라운드를 비우지 않습니다.
            self.valid_block = Some(proposal.block.clone());
            self.valid_round_prevotes = proposal.valid_round_prevotes.clone();
        }
        self.pending = Some(proposal.block.clone());
        self.reset_deadline();
        self.sign_vote(
            proposal.height,
            proposal.round,
            VoteType::Prevote,
            proposal.block.hash,
        )
    }

    pub fn receive_vote(
        &mut self,
        vote: ConsensusMessage,
    ) -> Result<Option<ConsensusMessage>, String> {
        let previous_phase = self.consensus.phase();
        self.consensus.handle(vote.clone())?;
        if vote.vote_type == VoteType::Precommit
            && !self.precommits.iter().any(|existing| {
                existing.height == vote.height
                    && existing.round == vote.round
                    && existing.validator_id == vote.validator_id
            })
        {
            self.precommits.push(vote);
        }
        if previous_phase != self.consensus.phase() {
            if previous_phase == ConsensusPhase::Prevote
                && self.consensus.phase() == ConsensusPhase::Precommit
            {
                self.valid_block = self.pending.clone();
                if let Some((block_hash, valid_round)) = self.consensus.valid_value() {
                    self.valid_round_prevotes =
                        self.consensus.prevote_certificate(block_hash, valid_round);
                }
            }
            self.reset_deadline();
        }
        if self.consensus.phase() == ConsensusPhase::Precommit {
            let block_hash = self
                .pending
                .as_ref()
                .ok_or("후보 블록이 없습니다.")?
                .hash
                .clone();
            return self
                .sign_vote(
                    self.pending.as_ref().unwrap().height,
                    self.consensus.round(),
                    VoteType::Precommit,
                    block_hash,
                )
                .map(Some);
        }
        if self.consensus.phase() == ConsensusPhase::Finalized {
            // 네트워크에서 같은 precommit이 다시 도착해도 이미 적용한 블록을
            // 중복 저장하거나 정상 노드를 오류 상태로 만들지 않습니다.
            let Some(block) = self.pending.take() else {
                return Ok(None);
            };
            if self.consensus.finalized_hash() != Some(block.hash.as_str()) {
                return Err("확정 해시와 후보 블록 해시가 다릅니다.".into());
            }
            let certificate = FinalityCertificate {
                block: block.clone(),
                round: self.consensus.round(),
                precommits: self.precommits.clone(),
            };
            certificate.verify(&self.validators)?;
            self.chain.apply_block(block)?;
            self.valid_block = None;
            self.valid_round_prevotes.clear();
            self.finalized.push(certificate.clone());
            self.pending_finalized.push(certificate);
        }
        Ok(None)
    }

    /// Tendermint 계열의 라운드 catch-up 규칙입니다.
    ///
    /// - 등록 검증자 투표권 1/3 초과가 더 높은 라운드에서 관측되면 해당 라운드로
    ///   따라가서 시간차로 영구 분리되지 않게 합니다.
    /// - 2/3 초과 round-change이면 그 라운드는 종료된 것으로 보고 다음 라운드로
    ///   이동합니다.
    pub fn receive_round_change(&mut self, vote: SignedRoundChange) -> Result<bool, String> {
        const MAX_FUTURE_ROUND_DISTANCE: u32 = 4_096;
        const MAX_TRACKED_ROUNDS: usize = 128;
        vote.verify()?;
        if vote.chain_id != self.chain.chain_id
            || vote.genesis_commitment != self.chain.genesis_commitment
        {
            return Err("다른 체인의 round-change 메시지입니다.".into());
        }
        if vote.height != self.consensus.height() {
            return Err("현재 높이와 다른 round-change 메시지입니다.".into());
        }
        if !self
            .validators
            .iter()
            .any(|validator| validator.id == vote.validator_id)
        {
            return Err("등록되지 않은 검증자의 round-change 메시지입니다.".into());
        }
        let current_round = self.consensus.round();
        if vote.round > current_round.saturating_add(MAX_FUTURE_ROUND_DISTANCE) {
            return Err("round-change 메시지가 허용된 미래 범위를 넘었습니다.".into());
        }
        if let Some(valid) = &vote.valid_value {
            if valid.valid_round > vote.round {
                return Err("round-change valid_round가 timeout 라운드보다 미래입니다.".into());
            }
            let previous = self
                .chain
                .blocks
                .last()
                .ok_or("제네시스 블록이 없습니다.")?;
            if valid.block.height != vote.height || valid.block.previous_hash != previous.hash {
                return Err("round-change valid value가 현재 체인의 다음 블록이 아닙니다.".into());
            }
            self.validate_scheduled_block(&valid.block)?;
            self.consensus.adopt_valid_value(
                &valid.block.hash,
                valid.valid_round,
                &valid.prevotes,
            )?;
            if self.consensus.valid_value() == Some((valid.block.hash.as_str(), valid.valid_round))
            {
                self.valid_block = Some(valid.block.clone());
                self.valid_round_prevotes = valid.prevotes.clone();
            }
        }
        let key = (vote.height, vote.round);
        let votes = self.round_change_votes.entry(key).or_default();
        if !votes
            .iter()
            .any(|known| known.validator_id == vote.validator_id)
        {
            votes.push(vote);
        }
        let signed_power = self.round_change_power(
            self.round_change_votes
                .get(&key)
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        let total_power: u64 = self
            .validators
            .iter()
            .map(|validator| validator.voting_power)
            .sum();
        if self.round_change_votes.len() > MAX_TRACKED_ROUNDS
            && let Some(oldest) = self.round_change_votes.keys().min().copied()
        {
            self.round_change_votes.remove(&oldest);
        }
        let mut target_round = self.highest_round_with_one_third(key.0, total_power);
        if signed_power.saturating_mul(3) > total_power.saturating_mul(2) {
            let after_quorum = key
                .1
                .checked_add(1)
                .ok_or("합의 라운드 번호가 범위를 넘었습니다.")?;
            target_round = target_round.max(after_quorum);
        }
        if target_round > self.consensus.round() {
            self.consensus.start_round(key.0, target_round)?;
            self.pending = None;
            self.precommits.clear();
            self.deferred_votes
                .retain(|message| message.height == key.0 && message.round >= target_round);
            self.round_change_votes.retain(|&(height, round), _| {
                height == key.0 && round.saturating_add(1) >= target_round
            });
            self.reset_deadline();
            return Ok(true);
        }
        Ok(false)
    }

    fn round_change_power(&self, votes: &[SignedRoundChange]) -> u64 {
        votes
            .iter()
            .filter_map(|message| {
                self.validators
                    .iter()
                    .find(|validator| validator.id == message.validator_id)
                    .map(|validator| validator.voting_power)
            })
            .sum()
    }

    /// 검증자별 최신 round-change 라운드를 높은 순으로 모아, 투표권 1/3 초과가
    /// 그 라운드 이상에 있다고 확인되는 가장 높은 라운드를 돌려줍니다. 서로 다른
    /// 라운드에 흩어진 노드도 정직한 노드가 이미 도달한 라운드까지 따라갑니다.
    fn highest_round_with_one_third(&self, height: u64, total_power: u64) -> u32 {
        let mut latest: HashMap<&str, u32> = HashMap::new();
        for (&(known_height, round), votes) in &self.round_change_votes {
            if known_height != height {
                continue;
            }
            for vote in votes {
                let entry = latest.entry(vote.validator_id.as_str()).or_insert(round);
                *entry = (*entry).max(round);
            }
        }
        let mut rounds: Vec<(u32, u64)> = latest
            .into_iter()
            .filter_map(|(validator_id, round)| {
                self.validators
                    .iter()
                    .find(|validator| validator.id == validator_id)
                    .map(|validator| (round, validator.voting_power))
            })
            .collect();
        rounds.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let mut power = 0_u64;
        for (round, voting_power) in rounds {
            power = power.saturating_add(voting_power);
            if power.saturating_mul(3) > total_power {
                return round;
            }
        }
        0
    }

    /// GossipSub에서 제안보다 먼저 도착한 정상 투표를 단계 전환 때까지 보관합니다.
    pub fn defer_vote(&mut self, vote: ConsensusMessage) {
        const MAX_DEFERRED_VOTES: usize = 1_024;
        if self.deferred_votes.iter().any(|known| {
            known.height == vote.height
                && known.round == vote.round
                && known.vote_type == vote.vote_type
                && known.validator_id == vote.validator_id
                && known.block_hash == vote.block_hash
        }) {
            return;
        }
        if self.deferred_votes.len() >= MAX_DEFERRED_VOTES {
            self.deferred_votes.remove(0);
        }
        self.deferred_votes.push(vote);
    }

    /// 상태가 전진한 뒤 처리 가능한 보류 투표를 재생합니다.
    pub fn replay_deferred_votes(&mut self) -> Result<Vec<ConsensusMessage>, String> {
        let mut outbound = Vec::new();
        loop {
            let mut progressed = false;
            let mut remaining = Vec::new();
            for vote in std::mem::take(&mut self.deferred_votes) {
                match self.receive_vote(vote.clone()) {
                    Ok(Some(precommit)) => {
                        outbound.push(precommit.clone());
                        self.receive_vote(precommit)?;
                        progressed = true;
                    }
                    Ok(None) => progressed = true,
                    Err(error) if is_deferable_vote_error(&error) => remaining.push(vote),
                    Err(_) => {}
                }
            }
            self.deferred_votes = remaining;
            if !progressed {
                break;
            }
        }
        Ok(outbound)
    }

    pub fn timeout_if_due(&mut self, now: Instant) -> Result<bool, String> {
        self.timeout_if_due_with_round_change(now)
            .map(|(timed_out, _)| timed_out)
    }

    /// 각 단계는 설정된 deadline까지만 기다립니다. timeout 시 현재 라운드의 서명된
    /// 별도 도메인 서명 메시지를 반환하여 다른 검증자도 라운드 변경을 확인하게 합니다.
    pub fn timeout_if_due_with_round_change(
        &mut self,
        now: Instant,
    ) -> Result<(bool, Option<SignedRoundChange>), String> {
        if now < self.deadline || self.consensus.phase() == ConsensusPhase::Finalized {
            return Ok((false, None));
        }
        let height = self.consensus.height();
        let round = self.consensus.round();
        let valid_value = match (self.valid_block.as_ref(), self.consensus.valid_value()) {
            (Some(block), Some((hash, valid_round))) if block.hash == hash => {
                let prevotes = self.consensus.prevote_certificate(hash, valid_round);
                (!prevotes.is_empty()).then(|| RoundChangeValidValue {
                    block: block.clone(),
                    valid_round,
                    prevotes,
                })
            }
            _ => None,
        };
        let validator_id = self.validator.address();
        let signature = self
            .validator
            .sign_bytes(&SignedRoundChange::bytes_to_sign(
                self.chain.chain_id,
                &self.chain.genesis_commitment,
                height,
                round,
                &validator_id,
                valid_value.as_ref(),
            ))?;
        let round_change = SignedRoundChange::from_signature_with_valid_value(
            self.chain.chain_id,
            self.chain.genesis_commitment.clone(),
            height,
            round,
            validator_id,
            valid_value,
            signature,
        )?;
        // 혼자 제한 시간이 지났다고 다음 라운드로 가면 그 노드만 앞서 나가 다시는
        // 라운드가 맞지 않습니다. 2/3 초과 round-change가 모일 때만 다음 라운드로
        // 넘어가고, 그 전에는 같은 라운드에서 round-change를 재전파하며 기다립니다.
        self.receive_round_change(round_change.clone())?;
        self.deadline = now + self.timeouts.for_phase(self.consensus.phase());
        Ok((true, Some(round_change)))
    }

    /// 피어 재연결 시 최근 서명된 round-change 투표를 다시 전파하기 위한 제한된
    /// snapshot입니다. 오래된 높이는 보관하지 않습니다.
    pub fn round_change_snapshot(&self) -> Vec<SignedRoundChange> {
        let height = self.consensus.height();
        let mut votes: Vec<_> = self
            .round_change_votes
            .iter()
            .filter(|((known_height, _), _)| *known_height == height)
            .flat_map(|(_, votes)| votes.iter().cloned())
            .collect();
        votes.sort_by_key(|message| message.round);
        votes.into_iter().rev().take(64).collect()
    }

    /// 거래가 없는 동안 합의 라운드를 쉬었다가 다시 활성화할 때, 노드 시작 시점의
    /// 이미 만료된 deadline을 사용하지 않도록 현재 단계 제한 시간을 새로 시작합니다.
    pub fn restart_phase_timeout(&mut self, now: Instant) {
        self.deadline = now + self.timeouts.for_phase(self.consensus.phase());
    }

    pub fn pending_transactions(&self) -> Vec<crate::model::Transaction> {
        self.pending
            .as_ref()
            .map(|block| block.transactions.clone())
            .unwrap_or_default()
    }

    pub fn force_timeout_for_test(&mut self) -> Result<u32, String> {
        self.pending = None;
        self.consensus.on_timeout()
    }

    pub fn take_evidence(&mut self) -> Vec<DoubleVoteEvidence> {
        self.consensus.take_evidence()
    }

    fn sign_vote(
        &self,
        height: u64,
        round: u32,
        vote_type: VoteType,
        block_hash: String,
    ) -> Result<ConsensusMessage, String> {
        let validator_id = self.validator.address();
        let signature = self.validator.sign_bytes(&ConsensusMessage::bytes_to_sign(
            height,
            round,
            &validator_id,
            vote_type,
            &block_hash,
        ))?;
        ConsensusMessage::from_signature(
            height,
            round,
            validator_id,
            vote_type,
            block_hash,
            signature,
        )
    }

    /// 현재 확정 높이 뒤의 블록만 제공하며 한 응답을 128개로 제한합니다.
    pub fn blocks_from(&self, from_height: u64) -> Vec<Block> {
        self.chain
            .blocks
            .iter()
            .filter(|b| b.height >= from_height)
            .take(128)
            .cloned()
            .collect()
    }

    pub fn certificates_from(&self, from_height: u64) -> Vec<FinalityCertificate> {
        const MAX_SYNC_BYTES: usize = 1_500_000;
        let mut bytes: usize = 0;
        let mut selected = Vec::new();
        for certificate in self
            .finalized
            .iter()
            .filter(|certificate| certificate.block.height >= from_height)
            .take(128)
        {
            let size = serde_json::to_vec(certificate)
                .map(|value| value.len())
                .unwrap_or(MAX_SYNC_BYTES + 1);
            if !selected.is_empty() && bytes.saturating_add(size) > MAX_SYNC_BYTES {
                break;
            }
            bytes = bytes.saturating_add(size);
            selected.push(certificate.clone());
        }
        selected
    }

    /// 요청 높이부터 끊김 없는 인증서만 반환합니다. 일부 과거 인증서만 남아 있는
    /// 노드는 잘못된 첫 높이를 보내지 않고 인증 snapshot 경로로 전환해야 합니다.
    pub fn contiguous_certificates_from(&self, from_height: u64) -> Vec<FinalityCertificate> {
        let selected = self.certificates_from(from_height);
        let mut expected = from_height;
        let mut contiguous = Vec::new();
        for certificate in selected {
            if certificate.block.height != expected {
                break;
            }
            expected = expected.saturating_add(1);
            contiguous.push(certificate);
        }
        contiguous
    }

    /// 2/3 초과 검증자가 인증한 상태 기준점을 설치합니다. Geth의 checkpoint/snap
    /// 시작점처럼 사용한 뒤 그 다음 높이부터 다시 블록 단위 동기화합니다.
    pub fn install_certified_snapshot(
        &mut self,
        snapshot: StateSnapshot,
        certificate: &SnapshotCertificate,
    ) -> Result<(), String> {
        certificate.verify_snapshot(&snapshot, &self.validators)?;
        if snapshot.chain_id != self.chain.chain_id
            || snapshot.genesis_commitment != self.chain.genesis_commitment
        {
            return Err("다른 체인의 snapshot을 설치할 수 없습니다.".into());
        }
        if snapshot.height <= self.chain.tip_height() {
            return Ok(());
        }
        let mut chain = Blockchain::from_snapshot_with_staking(
            snapshot.chain_id,
            snapshot.genesis_commitment.clone(),
            snapshot.height,
            snapshot.block_hash.clone(),
            snapshot.balances.clone(),
            snapshot.next_nonces.clone(),
            snapshot.executed_events.clone(),
            snapshot.staking.clone(),
        )?;
        chain.restore_evm(snapshot.evm.clone(), Default::default());
        if chain.state_hash() != snapshot.state_hash {
            return Err("snapshot을 복원한 상태 루트가 인증 값과 다릅니다.".into());
        }
        self.chain = chain;
        self.consensus.start_round(snapshot.height + 1, 0)?;
        self.pending = None;
        self.valid_block = None;
        self.valid_round_prevotes.clear();
        self.precommits.clear();
        self.deferred_votes.clear();
        self.round_change_votes.clear();
        self.reset_deadline();
        Ok(())
    }

    pub fn import_certificate_history(
        &mut self,
        certificates: Vec<FinalityCertificate>,
    ) -> Result<usize, String> {
        let mut imported = 0;
        for certificate in certificates {
            certificate.verify(&self.validators)?;
            let Some(block) = self.chain.block_by_height(certificate.block.height) else {
                continue;
            };
            if block.hash != certificate.block.hash {
                return Err("원장 블록과 확정 인증서 해시가 다릅니다.".into());
            }
            if !self
                .finalized
                .iter()
                .any(|known| known.block.height == certificate.block.height)
            {
                self.finalized.push(certificate);
                imported += 1;
            }
        }
        self.finalized
            .sort_by_key(|certificate| certificate.block.height);
        Ok(imported)
    }

    pub fn take_finalized(&mut self) -> Vec<FinalityCertificate> {
        std::mem::take(&mut self.pending_finalized)
    }

    /// 확정 인증서를 검증하고 현재 tip 바로 다음 블록만 순서대로 적용합니다.
    pub fn apply_sync_certificates(
        &mut self,
        certificates: Vec<FinalityCertificate>,
    ) -> Result<usize, String> {
        let mut applied = 0;
        for certificate in certificates {
            certificate.verify(&self.validators)?;
            let next = self.chain.blocks.last().unwrap().height + 1;
            if certificate.block.height < next {
                let canonical = self
                    .chain
                    .block_by_height(certificate.block.height)
                    .ok_or("기존 canonical 블록을 찾을 수 없습니다.")?;
                if canonical.hash != certificate.block.hash {
                    return Err(format!(
                        "확정성 위반: 높이 {}에 서로 다른 2/3 인증서가 존재합니다.",
                        certificate.block.height
                    ));
                }
                continue;
            }
            if certificate.block.height != next {
                return Err("동기화 응답에 블록 높이 공백이 있습니다.".into());
            }
            self.validate_scheduled_block(&certificate.block)?;
            self.chain.apply_block(certificate.block.clone())?;
            self.finalized.push(certificate);
            applied += 1;
        }
        if applied > 0 {
            let next_height = self.chain.blocks.last().unwrap().height + 1;
            self.consensus.start_round(next_height, 0)?;
            self.pending = None;
            self.valid_block = None;
            self.valid_round_prevotes.clear();
            self.precommits.clear();
            self.round_change_votes.clear();
            self.reset_deadline();
        }
        Ok(applied)
    }

    /// 확정 블록 저장 후 다음 높이의 0라운드를 시작합니다.
    pub fn advance_after_finalization(&mut self) -> Result<(), String> {
        if self.consensus.phase() != ConsensusPhase::Finalized {
            return Err("확정되지 않은 상태에서는 다음 높이로 이동할 수 없습니다.".into());
        }
        let next_height = self.chain.blocks.last().unwrap().height + 1;
        self.consensus.start_round(next_height, 0)?;
        self.pending = None;
        self.valid_block = None;
        self.valid_round_prevotes.clear();
        self.precommits.clear();
        self.round_change_votes.clear();
        self.reset_deadline();
        Ok(())
    }

    /// 제네시스 commitment가 같은 체인의 연속 블록만 적용합니다.
    pub fn apply_sync_batch(&mut self, blocks: Vec<Block>) -> Result<usize, String> {
        let mut applied = 0;
        for block in blocks {
            let next = self.chain.blocks.last().unwrap().height + 1;
            if block.height < next {
                continue;
            }
            if block.height != next {
                return Err("동기화 응답에 블록 높이 공백이 있습니다.".into());
            }
            self.validate_scheduled_block(&block)?;
            self.chain.apply_block(block)?;
            applied += 1;
        }
        Ok(applied)
    }

    pub fn phase(&self) -> ConsensusPhase {
        self.consensus.phase()
    }

    /// 현재 합의 단계와 제안자 순번이 모두 맞을 때만 로컬 제안을 허용합니다.
    pub fn can_make_proposal(&self) -> bool {
        self.consensus.phase() == ConsensusPhase::Propose
            && self.validator.address() == self.consensus.expected_proposer()
    }

    pub fn round(&self) -> u32 {
        self.consensus.round()
    }

    /// 아직 확정 블록이 없는 부트스트랩 구간에서 자동 발견한 공통 검증자 집합을 적용합니다.
    pub fn replace_bootstrap_validators(
        &mut self,
        validators: Vec<Validator>,
    ) -> Result<(), String> {
        if self.chain.tip_height() != 0 || self.pending.is_some() {
            return Err(
                "제네시스 이후에는 epoch 변경 절차 없이 검증자 집합을 바꿀 수 없습니다.".into(),
            );
        }
        let mut consensus = BftConsensus::new(validators.clone())?;
        consensus.start_round(1, 0)?;
        self.consensus = consensus;
        self.validators = validators;
        self.valid_block = None;
        self.valid_round_prevotes.clear();
        self.precommits.clear();
        self.round_change_votes.clear();
        self.reset_deadline();
        Ok(())
    }

    pub fn locked_value(&self) -> Option<(&str, u32)> {
        self.consensus.locked_value()
    }

    pub fn valid_value(&self) -> Option<(&str, u32)> {
        self.consensus.valid_value()
    }

    fn reset_deadline(&mut self) {
        self.deadline = Instant::now() + self.timeouts.for_phase(self.consensus.phase());
    }

    fn validate_scheduled_block(&self, block: &Block) -> Result<(), String> {
        let previous = self.chain.blocks.last().ok_or("이전 블록이 없습니다.")?;
        if block.timestamp < previous.timestamp {
            return Err("블록 시각은 이전 블록보다 빠를 수 없습니다.".into());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| "시스템 시각이 Unix epoch보다 이전입니다.")?
            .as_secs();
        if block.timestamp > now.saturating_add(MAX_CLOCK_DRIFT_SECONDS) {
            return Err("블록 시각이 허용된 미래 오차를 넘었습니다.".into());
        }
        let protocol = self.upgrade_schedule.version_at(block.height);
        if protocol<3 && (block.transactions.iter().any(|tx|!tx.action.is_transfer()) || block.system_events.iter().any(|event|matches!(&event.action,crate::scheduled_event::ScheduledEventAction::DoubleVoteSlash{..}|crate::scheduled_event::ScheduledEventAction::DelegationDailyReward{..}|crate::scheduled_event::ScheduledEventAction::NodeServiceDailyReward{..}))) {
            return Err("위임·페널티 기능은 프로토콜 v3 활성화 높이 이전에 사용할 수 없습니다.".into());
        }
        for tx in &block.transactions {
            crate::pq::check_transaction_protocol_with_state(tx, protocol, self.chain.evm())?;
        }
        let fee_market = protocol >= crate::fee_market::FEE_MARKET_PROTOCOL_VERSION;
        if fee_market != block.base_fee_per_byte.is_some() {
            return Err(format!(
                "바이트당 기본 요금은 프로토콜 v{}부터 블록에 넣어야 하고, 그 전에는 넣을 수 없습니다.",
                crate::fee_market::FEE_MARKET_PROTOCOL_VERSION
            ));
        }
        if protocol < crate::evm::EVM_PROTOCOL_VERSION
            && block
                .transactions
                .iter()
                .any(|tx| matches!(tx.action, crate::model::TransactionAction::Evm))
        {
            return Err(
                "계약 거래는 프로토콜 v4(EVM) 활성화 높이 이전에 사용할 수 없습니다.".into(),
            );
        }
        if protocol < crate::node_emission::RECOVERY_PROTOCOL_VERSION
            && (block.transactions.iter().any(|tx| {
                matches!(
                    tx.action,
                    crate::model::TransactionAction::GrantAccrual { .. }
                )
            }) || block.system_events.iter().any(|event| {
                matches!(
                    &event.action,
                    crate::scheduled_event::ScheduledEventAction::AccountFreeze { .. }
                        | crate::scheduled_event::ScheduledEventAction::AccountUnfreeze { .. }
                        | crate::scheduled_event::ScheduledEventAction::AccountRecovery { .. }
                )
            }))
        {
            return Err(
                "웹 적립·계정 동결/복구는 프로토콜 v6 활성화 높이 이전에 사용할 수 없습니다."
                    .into(),
            );
        }
        if protocol < crate::storage_market::STORAGE_PROTOCOL_VERSION
            && (block.transactions.iter().any(|tx| tx.action.is_storage())
                || block.system_events.iter().any(|event| {
                    matches!(
                        &event.action,
                        crate::scheduled_event::ScheduledEventAction::StorageDailySettlement { .. }
                    )
                }))
        {
            return Err(
                "파일 저장 거래는 프로토콜 v8 활성화 높이 이전에 사용할 수 없습니다.".into(),
            );
        }
        for transaction in &block.transactions {
            if let crate::model::TransactionAction::Delegate { validator } = &transaction.action
                && !self
                    .validators
                    .iter()
                    .any(|active| active.id == validator.as_str())
            {
                return Err("현재 활성 이음지기에게만 새 위임을 할 수 있습니다.".into());
            }
        }
        let configured_events: Vec<_> = block
            .system_events
            .iter()
            .filter(|event| {
                !matches!(
                    &event.action,
                    crate::scheduled_event::ScheduledEventAction::BootstrapValidatorReward { .. }
                        | crate::scheduled_event::ScheduledEventAction::NodeMilestoneReward { .. }
                        | crate::scheduled_event::ScheduledEventAction::ValidatorDailyInterest { .. }
                        | crate::scheduled_event::ScheduledEventAction::HolderDailyReward { .. }
                        | crate::scheduled_event::ScheduledEventAction::DoubleVoteSlash { .. }
                        | crate::scheduled_event::ScheduledEventAction::DelegationDailyReward { .. }
                        | crate::scheduled_event::ScheduledEventAction::NodeServiceDailyReward { .. }
                        | crate::scheduled_event::ScheduledEventAction::StorageDailySettlement { .. }
                )
            })
            .cloned()
            .collect();
        self.event_schedule.validate_block_events(
            block.timestamp,
            &configured_events,
            self.chain.executed_events(),
            protocol,
        )?;
        for event in &block.system_events {
            match &event.action {
                crate::scheduled_event::ScheduledEventAction::BootstrapValidatorReward {
                    registrations,
                    ..
                } if event.id == "ieum-bootstrap-validator-reward-v1" => {
                    let mut rewarded: Vec<_> = registrations
                        .iter()
                        .map(|registration| registration.validator_id.clone())
                        .collect();
                    let mut active: Vec<_> = self
                        .validators
                        .iter()
                        .map(|validator| validator.id.clone())
                        .collect();
                    rewarded.sort();
                    active.sort();
                    if rewarded != active {
                        return Err(
                            "최초 검증자 보상 대상이 현재 활성 검증자 집합과 다릅니다.".into()
                        );
                    }
                }
                crate::scheduled_event::ScheduledEventAction::NodeMilestoneReward { .. }
                    if event.id == "ieum-node-100-reward-v1" => {}
                crate::scheduled_event::ScheduledEventAction::ValidatorDailyInterest {
                    snapshot_height,
                    policy_hash,
                    annual_rate_bps,
                    payments,
                } if event.id == crate::validator_interest::event_id(block.timestamp) => {
                    if *snapshot_height != self.chain.tip_height()
                        || !crate::validator_interest::mainnet_daily_reward_active(
                            self.chain.chain_id,
                            block.timestamp,
                        )
                        || policy_hash != &self.validator_interest_policy.hash()
                        || *annual_rate_bps != self.validator_interest_policy.annual_rate_bps
                        || payments
                            != &crate::validator_interest::calculate_payments(
                                &self.validator_interest_policy,
                                &self.validators,
                                &self.chain.balances_snapshot(),
                            )
                    {
                        return Err("검증자 일일 이자가 로컬 정책과 snapshot 계산 결과에 일치하지 않습니다.".into());
                    }
                }
                crate::scheduled_event::ScheduledEventAction::HolderDailyReward {
                    snapshot_height,
                    policy_hash,
                    annual_rate_bps,
                    payments,
                } if event.id == crate::holder_rewards::event_id(block.timestamp) => {
                    let mut excluded = std::collections::HashSet::new();
                    excluded.insert(crate::FOUNDATION_FEE_ADDRESS.to_string());
                    if *snapshot_height != self.chain.tip_height()
                        || !crate::validator_interest::mainnet_daily_reward_active(
                            self.chain.chain_id,
                            block.timestamp,
                        )
                        || !self.holder_reward_policy.active(block.timestamp)
                        || policy_hash != &self.holder_reward_policy.hash()
                        || *annual_rate_bps != self.holder_reward_policy.annual_rate_bps
                        || payments
                            != &crate::holder_rewards::calculate_payments(
                                &self.holder_reward_policy,
                                &self.chain.balances_snapshot(),
                                &excluded,
                            )
                    {
                        return Err(
                            "보유 응원 보상이 로컬 정책과 snapshot 계산 결과에 일치하지 않습니다."
                                .into(),
                        );
                    }
                }
                crate::scheduled_event::ScheduledEventAction::DoubleVoteSlash {
                    evidence,
                    penalty_bps,
                } if event.id == crate::staking::slash_event_id(evidence) => {
                    if *penalty_bps != crate::staking::DOUBLE_VOTE_SLASH_BPS
                        || !self
                            .validators
                            .iter()
                            .any(|v| v.id == evidence.first.validator_id)
                    {
                        return Err("이중투표 페널티 대상 또는 비율이 올바르지 않습니다.".into());
                    }
                    evidence.verify()?;
                }
                crate::scheduled_event::ScheduledEventAction::DelegationDailyReward {
                    snapshot_height,
                    policy_hash,
                    annual_rate_bps,
                    payments,
                } if event.id == crate::staking::reward_event_id(block.timestamp) => {
                    if *snapshot_height != self.chain.tip_height()
                        || !crate::validator_interest::mainnet_daily_reward_active(
                            self.chain.chain_id,
                            block.timestamp,
                        )
                        || policy_hash != &self.validator_interest_policy.hash()
                        || *annual_rate_bps != self.validator_interest_policy.annual_rate_bps
                        || payments
                            != &crate::staking::calculate_rewards(
                                self.chain.staking(),
                                *annual_rate_bps,
                                self.validator_interest_policy.maximum_daily_total,
                            )
                    {
                        return Err(
                            "위임 보상이 로컬 정책과 snapshot 계산 결과에 일치하지 않습니다."
                                .into(),
                        );
                    }
                }
                crate::scheduled_event::ScheduledEventAction::NodeServiceDailyReward {
                    snapshot_height,
                    epoch,
                    attestations,
                    payments,
                    accruals,
                    expired,
                } if event.id == crate::node_emission::service_event_id(*epoch) => {
                    let expected = crate::node_emission::calculate_service_settlement(
                        block.timestamp,
                        attestations,
                        &self.validators,
                        &self.validator_peer_ids,
                        self.chain.staking(),
                        self.chain.balance_of(crate::FOUNDATION_FEE_ADDRESS),
                        self.upgrade_schedule.version_at(block.height),
                    )?;
                    if *snapshot_height != self.chain.tip_height()
                        || *epoch != block.timestamp / crate::node_emission::REWARD_EPOCH_SECONDS
                        || payments != &expected.payments
                        || accruals != &expected.accruals
                        || expired != &expected.expired
                    {
                        return Err(
                            "공개 노드 일일 보상이 담보·서비스 증명 계산과 일치하지 않습니다."
                                .into(),
                        );
                    }
                }
                crate::scheduled_event::ScheduledEventAction::StorageDailySettlement {
                    epoch,
                    part,
                    attestations,
                    payments,
                } if event.id == crate::storage_market::settlement_event_id(*epoch, *part) => {
                    let active: HashSet<&str> =
                        self.validators.iter().map(|v| v.id.as_str()).collect();
                    let expected = self.chain.staking().storage.calculate_settlement(
                        *epoch,
                        block.timestamp / crate::node_emission::REWARD_EPOCH_SECONDS,
                        attestations,
                        &active,
                    )?;
                    if payments != &expected {
                        return Err("파일 저장 정산이 확인 서명 계산과 일치하지 않습니다.".into());
                    }
                }
                crate::scheduled_event::ScheduledEventAction::StorageDailySettlement { .. } => {
                    return Err("파일 저장 정산 이벤트 ID가 올바르지 않습니다.".into());
                }
                crate::scheduled_event::ScheduledEventAction::BootstrapValidatorReward {
                    ..
                }
                | crate::scheduled_event::ScheduledEventAction::NodeMilestoneReward { .. } => {
                    return Err("내장 최초 보상 이벤트 ID가 올바르지 않습니다.".into());
                }
                crate::scheduled_event::ScheduledEventAction::ValidatorDailyInterest { .. } => {
                    return Err("검증자 일일 이자 이벤트 ID가 올바르지 않습니다.".into());
                }
                crate::scheduled_event::ScheduledEventAction::HolderDailyReward { .. } => {
                    return Err("보유 응원 보상 이벤트 ID가 올바르지 않습니다.".into());
                }
                crate::scheduled_event::ScheduledEventAction::DoubleVoteSlash { .. } => {
                    return Err("이중투표 페널티 이벤트 ID가 올바르지 않습니다.".into());
                }
                crate::scheduled_event::ScheduledEventAction::DelegationDailyReward { .. } => {
                    return Err("위임 보상 이벤트 ID가 올바르지 않습니다.".into());
                }
                crate::scheduled_event::ScheduledEventAction::NodeServiceDailyReward { .. } => {
                    return Err("공개 노드 일일 보상 이벤트 ID가 올바르지 않습니다.".into());
                }
                _ => continue,
            }
            event.validate()?;
            if self.chain.executed_events().contains(&event.id) {
                return Err(format!("이벤트 {}는 이미 실행됐습니다.", event.id));
            }
        }
        Ok(())
    }
}

pub fn is_deferable_vote_error(error: &str) -> bool {
    matches!(error, "현재 합의 단계와 투표 종류가 일치하지 않습니다.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consensus::ConsensusMessage;

    #[test]
    fn votes_arriving_before_proposal_are_replayed() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators: Vec<_> = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let block = Block::new(
            1,
            chain.blocks.last().unwrap().hash.clone(),
            1,
            keys[0].address(),
            Vec::new(),
        );
        let mut runtimes: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .map(|key| {
                ConsensusRuntime::new(
                    chain.clone(),
                    validators.clone(),
                    key,
                    Duration::from_secs(1),
                )
                .unwrap()
            })
            .collect();
        let proposal = runtimes
            .iter()
            .find(|runtime| runtime.can_make_proposal())
            .unwrap()
            .make_proposal(block)
            .unwrap();
        let block_hash = proposal.block.hash.clone();
        let receiver = &mut runtimes[0];

        for key in keys.iter().take(3) {
            let vote = ConsensusMessage::prevote(1, 0, key, &block_hash);
            let error = receiver.receive_vote(vote.clone()).unwrap_err();
            assert!(is_deferable_vote_error(&error));
            receiver.defer_vote(vote);
        }

        let local_prevote = receiver.receive_proposal(proposal).unwrap();
        let _ = receiver.receive_vote(local_prevote).unwrap();
        let outbound = receiver.replay_deferred_votes().unwrap();

        assert!(matches!(
            receiver.phase(),
            ConsensusPhase::Precommit | ConsensusPhase::Finalized
        ));
        assert!(!outbound.is_empty());
    }

    #[test]
    fn idle_round_timeout_can_be_restarted_when_work_arrives() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let mut runtime = ConsensusRuntime::new(
            chain,
            validators,
            Wallet::from_seed([1; 32]),
            Duration::from_millis(10),
        )
        .unwrap();
        let work_arrived = Instant::now() + Duration::from_secs(1);

        runtime.restart_phase_timeout(work_arrived);

        assert!(
            !runtime
                .timeout_if_due(work_arrived + Duration::from_millis(9))
                .unwrap()
        );
        assert!(
            runtime
                .timeout_if_due(work_arrived + Duration::from_millis(10))
                .unwrap()
        );
    }

    #[test]
    fn higher_round_messages_catch_up_then_quorum_advances() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let mut runtime = ConsensusRuntime::new(
            chain,
            validators,
            Wallet::from_seed([1; 32]),
            Duration::from_secs(1),
        )
        .unwrap();
        let chain_id = runtime.chain.chain_id;
        let genesis_commitment = runtime.chain.genesis_commitment.clone();

        runtime
            .receive_round_change(SignedRoundChange::new(
                chain_id,
                genesis_commitment.clone(),
                1,
                7,
                &keys[1],
            ))
            .unwrap();
        assert_eq!(runtime.round(), 0);

        runtime
            .receive_round_change(SignedRoundChange::new(
                chain_id,
                genesis_commitment.clone(),
                1,
                7,
                &keys[2],
            ))
            .unwrap();
        assert_eq!(runtime.round(), 7);

        runtime
            .receive_round_change(SignedRoundChange::new(
                chain_id,
                genesis_commitment,
                1,
                7,
                &keys[3],
            ))
            .unwrap();
        assert_eq!(runtime.round(), 8);
    }

    #[test]
    fn unregistered_round_change_cannot_force_a_jump() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let mut runtime = ConsensusRuntime::new(
            chain,
            validators,
            Wallet::from_seed([1; 32]),
            Duration::from_secs(1),
        )
        .unwrap();
        let outsider = Wallet::from_seed([99; 32]);
        let chain_id = runtime.chain.chain_id;
        let genesis_commitment = runtime.chain.genesis_commitment.clone();

        let error = runtime
            .receive_round_change(SignedRoundChange::new(
                chain_id,
                genesis_commitment,
                1,
                50,
                &outsider,
            ))
            .unwrap_err();

        assert_eq!(error, "등록되지 않은 검증자의 round-change 메시지입니다.");
        assert_eq!(runtime.round(), 0);
    }

    #[test]
    fn round_change_from_another_chain_is_rejected() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let mut runtime = ConsensusRuntime::new(
            chain,
            validators,
            Wallet::from_seed([1; 32]),
            Duration::from_secs(1),
        )
        .unwrap();
        let message = SignedRoundChange::new(
            runtime.chain.chain_id + 1,
            runtime.chain.genesis_commitment.clone(),
            1,
            7,
            &keys[1],
        );

        let error = runtime.receive_round_change(message).unwrap_err();

        assert_eq!(error, "다른 체인의 round-change 메시지입니다.");
        assert_eq!(runtime.round(), 0);
    }

    #[test]
    fn timeout_is_bounded_and_emits_signed_round_change() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let mut runtime = ConsensusRuntime::new(
            chain,
            validators,
            Wallet::from_seed([1; 32]),
            Duration::from_millis(10),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        runtime.restart_phase_timeout(deadline);

        let (timed_out, vote) = runtime
            .timeout_if_due_with_round_change(deadline + Duration::from_millis(10))
            .unwrap();
        let vote = vote.unwrap();

        assert!(timed_out);
        // 혼자 제한 시간이 지난 것만으로는 라운드를 넘기지 않습니다.
        assert_eq!(runtime.round(), 0);
        assert_eq!(vote.round, 0);
        vote.verify().unwrap();

        let chain_id = runtime.chain.chain_id;
        let genesis_commitment = runtime.chain.genesis_commitment.clone();
        for key in &keys[1..3] {
            runtime
                .receive_round_change(SignedRoundChange::new(
                    chain_id,
                    genesis_commitment.clone(),
                    1,
                    0,
                    key,
                ))
                .unwrap();
        }
        assert_eq!(runtime.round(), 1);
    }

    #[test]
    fn scattered_rounds_follow_the_one_third_highest_round() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let mut runtime = ConsensusRuntime::new(
            chain,
            validators,
            Wallet::from_seed([1; 32]),
            Duration::from_secs(1),
        )
        .unwrap();
        let chain_id = runtime.chain.chain_id;
        let genesis_commitment = runtime.chain.genesis_commitment.clone();
        let mut send = |round: u32, key: &Wallet| {
            runtime
                .receive_round_change(SignedRoundChange::new(
                    chain_id,
                    genesis_commitment.clone(),
                    1,
                    round,
                    key,
                ))
                .unwrap();
            runtime.round()
        };
        // 한 검증자만 앞서 있으면 따라가지 않습니다.
        assert_eq!(send(40, &keys[2]), 0);
        // 서로 다른 라운드라도 두 검증자가 12 이상에 있으면 12까지 따라갑니다.
        assert_eq!(send(12, &keys[1]), 12);
    }

    #[test]
    fn later_proposal_reconstructs_valid_round_proof_after_cache_loss() {
        let keys: Vec<_> = (1..=4)
            .map(|value| Wallet::from_seed([value; 32]))
            .collect();
        let validators: Vec<_> = keys
            .iter()
            .map(|key| Validator::new(key.address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(keys[0].address(), 1_000)]);
        let mut runtime = ConsensusRuntime::new(
            chain,
            validators,
            Wallet::from_seed([1; 32]),
            Duration::from_secs(1),
        )
        .unwrap();
        let proposer = keys
            .iter()
            .find(|key| key.address() == runtime.consensus.expected_proposer())
            .unwrap();
        let first = Block::new(
            1,
            runtime.chain.blocks.last().unwrap().hash.clone(),
            1,
            proposer.address(),
            Vec::new(),
        );
        let proposal = SignedProposal::new(1, 0, proposer, first.clone());
        runtime.receive_proposal(proposal).unwrap();
        for key in keys.iter().take(3) {
            let _ = runtime.receive_vote(ConsensusMessage::prevote(1, 0, key, &first.hash));
        }
        assert_eq!(
            runtime.consensus.valid_value(),
            Some((first.hash.as_str(), 0))
        );

        // 운영 장애와 동일하게 runtime 보조 캐시가 비어도 consensus의 서명 기록은
        // 남아 있습니다. 이후 제안은 임의의 새 블록이 아니라 기존 valid value와
        // 2/3 초과 증명을 반드시 재사용해야 합니다.
        runtime.valid_round_prevotes.clear();
        while !runtime.can_make_proposal() {
            runtime.force_timeout_for_test().unwrap();
        }
        let fallback = Block::new(
            1,
            runtime.chain.blocks.last().unwrap().hash.clone(),
            2,
            keys[0].address(),
            Vec::new(),
        );
        let recovered = runtime.make_proposal(fallback).unwrap();

        assert_eq!(recovered.block.hash, first.hash);
        assert_eq!(recovered.valid_round, Some(0));
        assert!(recovered.valid_round_prevotes.len() >= 3);
    }

    fn pq_schedule(version: u32) -> crate::upgrade::UpgradeSchedule {
        crate::upgrade::UpgradeSchedule {
            upgrades: vec![crate::upgrade::ProtocolUpgrade {
                name: "pq-test".into(),
                activation_height: 1,
                protocol_version: version,
            }],
        }
    }

    /// ML-DSA-65 검증자 4명이 ML-DSA-44 계정 거래를 담은 블록을 BFT로 확정한다.
    fn run_pq_round(
        version: u32,
        sender: &Wallet,
        receiver: &str,
    ) -> Result<Vec<ConsensusRuntime>, String> {
        use crate::pq::SigScheme;
        let validator_key =
            |value: u8| Wallet::from_pq_seed(SigScheme::MlDsa65, [value; 32]).unwrap();
        let validators: Vec<_> = (1..=4u8)
            .map(|value| Validator::new(validator_key(value).address(), 100))
            .collect();
        let chain = Blockchain::new(vec![(sender.address(), 1_000_000)]);
        let mut runtimes: Vec<_> = (1..=4u8)
            .map(|value| {
                let mut runtime = ConsensusRuntime::new(
                    chain.clone(),
                    validators.clone(),
                    validator_key(value),
                    Duration::from_secs(1),
                )
                .unwrap();
                runtime.set_upgrade_schedule(pq_schedule(version));
                runtime
            })
            .collect();
        let proposer = runtimes
            .iter()
            .position(|runtime| runtime.can_make_proposal())
            .unwrap();
        let block = Block::new(
            1,
            chain.blocks.last().unwrap().hash.clone(),
            1,
            runtimes[proposer].validator.address(),
            vec![sender.sign_transfer(receiver.to_string(), 1_000, 10, 0)],
        );
        let proposal = runtimes[proposer].make_proposal(block)?;
        let mut prevotes = Vec::new();
        for runtime in &mut runtimes {
            prevotes.push(runtime.receive_proposal(proposal.clone())?);
        }
        let mut precommits = Vec::new();
        for (index, runtime) in runtimes.iter_mut().enumerate() {
            for vote in &prevotes {
                if let Some(next) = runtime.receive_vote(vote.clone())?
                    && next.validator_id == validators[index].id
                {
                    precommits.push(next);
                }
            }
        }
        for runtime in &mut runtimes {
            for vote in &precommits {
                let _ = runtime.receive_vote(vote.clone());
            }
        }
        Ok(runtimes)
    }

    #[test]
    fn pq_validators_finalize_block_with_pq_account_transfer() {
        let alice = Wallet::from_pq_seed(crate::pq::SigScheme::MlDsa44, [21; 32]).unwrap();
        let bob = Wallet::from_pq_seed(crate::pq::SigScheme::MlDsa44, [22; 32])
            .unwrap()
            .address();
        let runtimes = run_pq_round(crate::pq::PQ_PROTOCOL_VERSION, &alice, &bob).unwrap();
        for runtime in &runtimes {
            assert_eq!(runtime.phase(), ConsensusPhase::Finalized);
        }
    }

    #[test]
    fn pq_transfer_is_rejected_before_activation() {
        let alice = Wallet::from_pq_seed(crate::pq::SigScheme::MlDsa44, [23; 32]).unwrap();
        let error = run_pq_round(8, &alice, "0x00000000000000000000000000000000000000aa")
            .err()
            .unwrap();
        assert!(error.contains("ieum1"), "{error}");
    }

    #[test]
    fn legacy_signature_is_rejected_after_sunset() {
        let legacy = Wallet::from_seed([24; 32]);
        let error = run_pq_round(
            crate::pq::LEGACY_SIGNATURE_SUNSET_PROTOCOL_VERSION,
            &legacy,
            "0x00000000000000000000000000000000000000aa",
        )
        .err()
        .unwrap();
        assert!(error.contains("secp256k1"), "{error}");
    }
}
