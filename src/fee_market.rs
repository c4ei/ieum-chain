//! 프로토콜 v12 바이트당 수수료(가변 기본 요금).
//!
//! - 거래 수수료 하한 = 과금 바이트 × 블록 기본 요금 × (1 - 스테이킹 할인).
//! - 기본 요금은 블록에 실린다(`Block::base_fee_per_byte`). 이전 블록이 목표 크기보다 크면 오르고
//!   작으면 내린다(최대 ±12.5%). 거래가 없으면 블록이 생기지 않으므로, 이전 블록과의 시간 간격만큼
//!   빈 블록이 있었던 것처럼 바닥값 쪽으로 내린다.
//! - 직전 요금·바이트·시각은 `executed_events` 안의 항목 하나로 상태에 남겨, snapshot·월 롤오버로
//!   이전 블록이 메모리에 없어도 모든 노드가 같은 값을 계산한다.

use crate::model::{Transaction, TransactionAction};
use crate::staking::StakingState;
use std::collections::HashSet;

pub const FEE_MARKET_PROTOCOL_VERSION: u32 = 12;
pub const GWEI: u128 = 1_000_000_000;
/// 바이트당 기본 요금 바닥값(1 gwei).
pub const FLOOR_FEE_PER_BYTE: u128 = GWEI;
/// 바이트당 기본 요금 상한(10만 gwei). 10KB 거래가 최대 1 IEUM입니다.
pub const MAX_FEE_PER_BYTE: u128 = 100_000 * GWEI;
/// 서명·금액 외 고정 필드 몫으로 모든 거래에 더하는 바이트입니다.
pub const BASE_BILLABLE_BYTES: u64 = 200;
/// 블록 하나에 담을 수 있는 과금 바이트 합계(1 MiB). gossip 최대 메시지(2 MiB) 안에 들어갑니다.
pub const MAX_BLOCK_BILLABLE_BYTES: u64 = 1_048_576;
/// 이 크기보다 큰 블록이 오면 다음 요금이 오르고, 작으면 내립니다.
pub const TARGET_BLOCK_BILLABLE_BYTES: u64 = MAX_BLOCK_BILLABLE_BYTES / 4;
/// 블록이 없던 시간을 이 간격마다 빈 블록 하나로 칩니다.
pub const IDLE_DECAY_SECONDS: u64 = 10;
/// 한 번에 반영하는 빈 블록 수 상한(시각 조작의 영향 제한).
pub const MAX_IDLE_STEPS: u64 = 64;
const ADJUST_DENOMINATOR: u128 = 8;
const BPS: u128 = 10_000;
/// (위임 합계 하한, 할인 bps). 큰 구간부터 확인합니다.
pub const STAKING_DISCOUNT_TIERS: [(u128, u128); 2] = [
    (1_000 * 1_000_000_000_000_000_000, 5_000),
    (100 * 1_000_000_000_000_000_000, 2_500),
];
const STATE_PREFIX: &str = "fee-market-v12:";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeeState {
    pub base_fee_per_byte: u128,
    pub block_bytes: u64,
    pub timestamp: u64,
}

impl FeeState {
    fn event_id(&self) -> String {
        format!(
            "{STATE_PREFIX}{}:{}:{}",
            self.base_fee_per_byte, self.block_bytes, self.timestamp
        )
    }
}

/// 상태에 남은 직전 블록의 요금 정보입니다. v12 이전에는 없습니다.
pub fn load_state(events: &HashSet<String>) -> Option<FeeState> {
    let entry = events.iter().find(|id| id.starts_with(STATE_PREFIX))?;
    let mut parts = entry[STATE_PREFIX.len()..].split(':');
    let state = FeeState {
        base_fee_per_byte: parts.next()?.parse().ok()?,
        block_bytes: parts.next()?.parse().ok()?,
        timestamp: parts.next()?.parse().ok()?,
    };
    parts.next().is_none().then_some(state)
}

pub fn store_state(events: &mut HashSet<String>, state: FeeState) {
    events.retain(|id| !id.starts_with(STATE_PREFIX));
    events.insert(state.event_id());
}

/// 서명 전에 지갑이 정확히 계산할 수 있도록 서명 길이·계약 데이터 길이만 씁니다.
pub fn billable_bytes(tx: &Transaction) -> u64 {
    let action_bytes = match &tx.action {
        TransactionAction::Transfer | TransactionAction::Evm => 0,
        TransactionAction::PqEvm { data, .. } => data.len(),
        other => serde_json::to_string(other)
            .map(|text| text.len())
            .unwrap_or(0),
    };
    BASE_BILLABLE_BYTES
        .saturating_add(tx.signature.len() as u64)
        .saturating_add(action_bytes as u64)
}

pub fn block_billable_bytes(transactions: &[Transaction]) -> u64 {
    transactions
        .iter()
        .fold(0u64, |total, tx| total.saturating_add(billable_bytes(tx)))
}

/// 직전 블록 정보와 새 블록 시각으로 새 블록의 바이트당 기본 요금을 정합니다.
pub fn next_base_fee(previous: Option<FeeState>, timestamp: u64) -> u128 {
    let Some(previous) = previous else {
        return FLOOR_FEE_PER_BYTE;
    };
    let mut rate = previous
        .base_fee_per_byte
        .clamp(FLOOR_FEE_PER_BYTE, MAX_FEE_PER_BYTE);
    let used = u128::from(previous.block_bytes.min(MAX_BLOCK_BILLABLE_BYTES));
    let target = u128::from(TARGET_BLOCK_BILLABLE_BYTES);
    if used > target {
        let room = u128::from(MAX_BLOCK_BILLABLE_BYTES) - target;
        let delta = (rate * (used - target) / room / ADJUST_DENOMINATOR).max(1);
        rate = rate.saturating_add(delta);
    } else if used < target {
        rate -= rate * (target - used) / target / ADJUST_DENOMINATOR;
    }
    let idle = timestamp.saturating_sub(previous.timestamp) / IDLE_DECAY_SECONDS;
    for _ in 0..idle.min(MAX_IDLE_STEPS) {
        if rate <= FLOOR_FEE_PER_BYTE {
            break;
        }
        rate -= rate / ADJUST_DENOMINATOR;
    }
    rate.clamp(FLOOR_FEE_PER_BYTE, MAX_FEE_PER_BYTE)
}

pub fn total_delegated_by(staking: &StakingState, delegator: &str) -> u128 {
    staking
        .delegations
        .iter()
        .filter(|position| position.delegator == delegator)
        .fold(0u128, |total, position| {
            total.saturating_add(position.amount)
        })
}

/// 위임(스테이킹) 합계에 따른 바이트 요금 할인(bps)입니다.
pub fn discount_bps(staking: &StakingState, address: &str) -> u128 {
    let delegated = total_delegated_by(staking, address);
    STAKING_DISCOUNT_TIERS
        .iter()
        .find(|(minimum, _)| delegated >= *minimum)
        .map(|(_, bps)| *bps)
        .unwrap_or(0)
}

/// 과금 바이트와 요금·할인으로 최소 수수료를 계산합니다(올림).
pub fn fee_for(bytes: u64, base_fee_per_byte: u128, discount_bps: u128) -> u128 {
    let full = u128::from(bytes).saturating_mul(base_fee_per_byte);
    let paid = BPS.saturating_sub(discount_bps.min(BPS));
    full.saturating_mul(paid).div_ceil(BPS)
}

pub fn minimum_fee(tx: &Transaction, base_fee_per_byte: u128, staking: &StakingState) -> u128 {
    fee_for(
        billable_bytes(tx),
        base_fee_per_byte,
        discount_bps(staking, &tx.from),
    )
}

/// 수수료가 부족할 때 거래를 버릴지(바닥 요금으로도 부족) 기다리게 할지 구분하는 문구입니다.
pub const BELOW_CURRENT_RATE: &str = "현재 바이트당 기본 요금보다 수수료가 적습니다";
pub const BELOW_FLOOR_RATE: &str = "바이트당 최소 수수료보다 수수료가 적습니다";

pub fn check_fee(
    tx: &Transaction,
    offered: u128,
    base_fee_per_byte: u128,
    staking: &StakingState,
) -> Result<u128, String> {
    let required = minimum_fee(tx, base_fee_per_byte, staking);
    if offered >= required {
        return Ok(required);
    }
    let floor = minimum_fee(tx, FLOOR_FEE_PER_BYTE, staking);
    let reason = if offered < floor {
        BELOW_FLOOR_RATE
    } else {
        BELOW_CURRENT_RATE
    };
    Err(format!(
        "{reason}(필요 {required} · 제출 {offered} · {} 바이트 × {base_fee_per_byte} wei). 지갑을 1.0.8.0 이상으로 올리거나 ieum_feeQuote로 수수료를 다시 계산하세요.",
        billable_bytes(tx)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(rate: u128, bytes: u64, timestamp: u64) -> Option<FeeState> {
        Some(FeeState {
            base_fee_per_byte: rate,
            block_bytes: bytes,
            timestamp,
        })
    }

    #[test]
    fn first_block_starts_at_floor() {
        assert_eq!(next_base_fee(None, 100), FLOOR_FEE_PER_BYTE);
    }

    #[test]
    fn full_block_raises_by_one_eighth_and_target_keeps_rate() {
        let r = 8 * GWEI;
        assert_eq!(
            next_base_fee(state(r, MAX_BLOCK_BILLABLE_BYTES, 0), 5),
            9 * GWEI
        );
        assert_eq!(
            next_base_fee(state(r, TARGET_BLOCK_BILLABLE_BYTES, 0), 5),
            r
        );
        assert_eq!(next_base_fee(state(r, 0, 0), 5), 7 * GWEI);
    }

    #[test]
    fn idle_time_decays_to_floor_and_is_capped() {
        let r = MAX_FEE_PER_BYTE;
        let one_step = next_base_fee(state(r, TARGET_BLOCK_BILLABLE_BYTES, 0), IDLE_DECAY_SECONDS);
        assert_eq!(one_step, r - r / 8);
        let capped = next_base_fee(state(r, TARGET_BLOCK_BILLABLE_BYTES, 0), u64::MAX);
        let limit = next_base_fee(
            state(r, TARGET_BLOCK_BILLABLE_BYTES, 0),
            MAX_IDLE_STEPS * IDLE_DECAY_SECONDS,
        );
        assert_eq!(capped, limit);
        assert_eq!(
            next_base_fee(state(2 * GWEI, 0, 0), 3_600),
            FLOOR_FEE_PER_BYTE
        );
    }

    #[test]
    fn rate_never_exceeds_cap() {
        assert_eq!(
            next_base_fee(state(MAX_FEE_PER_BYTE, MAX_BLOCK_BILLABLE_BYTES, 0), 1),
            MAX_FEE_PER_BYTE
        );
    }

    #[test]
    fn state_round_trips_through_events() {
        let mut events = HashSet::from(["other".to_string()]);
        assert_eq!(load_state(&events), None);
        let first = FeeState {
            base_fee_per_byte: 5,
            block_bytes: 7,
            timestamp: 9,
        };
        store_state(&mut events, first);
        store_state(
            &mut events,
            FeeState {
                timestamp: 10,
                ..first
            },
        );
        assert_eq!(events.len(), 2);
        assert_eq!(
            load_state(&events),
            Some(FeeState {
                timestamp: 10,
                ..first
            })
        );
    }

    #[test]
    fn discount_tiers_and_rounding() {
        assert_eq!(fee_for(3, 10, 0), 30);
        assert_eq!(fee_for(3, 10, 2_500), 23);
        assert_eq!(fee_for(3, 10, 5_000), 15);
    }

    #[test]
    fn billable_bytes_counts_signature_and_contract_data() {
        let tx = Transaction {
            from: "a".into(),
            to: "b".into(),
            amount: 1,
            fee: 1,
            nonce: 0,
            action: TransactionAction::PqEvm {
                data: "ab".repeat(10),
                gas_limit: 21_000,
                gas_price: 1,
            },
            signature: "f".repeat(100),
        };
        assert_eq!(billable_bytes(&tx), BASE_BILLABLE_BYTES + 120);
        let transfer = Transaction {
            action: TransactionAction::Transfer,
            ..tx
        };
        assert_eq!(billable_bytes(&transfer), BASE_BILLABLE_BYTES + 100);
    }
}
