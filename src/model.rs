use crate::scheduled_event::ScheduledEvent;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub type Address = String;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TransactionAction {
    #[default]
    Transfer,
    Delegate {
        validator: Address,
    },
    Undelegate {
        validator: Address,
    },
    ClaimUnbonded,
    /// 계약 배포(`to`가 빈 값) 또는 calldata가 있는 계약 호출입니다. Ethereum raw 거래로만 만듭니다.
    Evm,
    /// 보낸 사람 잔액으로 받는 주소의 잠긴 적립을 채웁니다(프로토콜 v6, 웹 보상). 하루 한도는 노드 적립과 공유합니다.
    GrantAccrual {
        recipient: Address,
    },
    /// 저장 제공자 등록(프로토콜 v8). amount 전부를 담보로 잠급니다.
    StorageRegister {
        capacity_gib: u64,
        network_group: String,
    },
    /// 파일 보관 계약(프로토콜 v8). amount는 크기×기간×3 가격과 같아야 합니다.
    StorageDeal {
        merkle_root: String,
        size_bytes: u64,
        days: u32,
        replicas: Vec<Address>,
    },
    /// 기간이 끝난 deal의 남은 예치금을 돌려받습니다(프로토콜 v8).
    StorageRefund {
        deal_id: String,
    },
    /// 보관 중인 deal이 없는 제공자가 담보를 돌려받고 나갑니다(프로토콜 v8).
    StorageExit,
    /// ieum1(ML-DSA) 계정의 계약 배포·호출입니다(프로토콜 v11). `to`가 빈 값이면 배포입니다.
    /// fee는 gas_limit × gas_price와 같아야 합니다.
    PqEvm {
        /// calldata 또는 배포 바이트코드(소문자 hex, 0x 없음)
        data: String,
        gas_limit: u64,
        gas_price: u64,
    },
}

/// 사용자가 서명해 네트워크에 제출하는 가장 기본적인 코인 송금 거래입니다.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Transaction {
    pub from: Address,
    pub to: Address,
    /// 1 IEUM = 10^18 최소 단위이므로 전체 발행량을 안전하게 담도록 u128을 사용합니다.
    #[serde(with = "decimal_u128")]
    pub amount: u128,
    #[serde(with = "decimal_u128")]
    pub fee: u128,
    pub nonce: u64,
    /// v0.23.0 이전 거래에는 필드가 없으며 일반 송금으로 해석합니다.
    #[serde(default, skip_serializing_if = "TransactionAction::is_transfer")]
    pub action: TransactionAction,
    pub signature: String,
}

impl TransactionAction {
    pub fn is_transfer(&self) -> bool {
        matches!(self, Self::Transfer)
    }
    pub fn is_storage(&self) -> bool {
        matches!(
            self,
            Self::StorageRegister { .. }
                | Self::StorageDeal { .. }
                | Self::StorageRefund { .. }
                | Self::StorageExit
        )
    }
    fn consensus_bytes(&self) -> Vec<u8> {
        match self {
            Self::Transfer => vec![0],
            Self::Delegate { validator } => {
                let mut out = vec![1];
                push_text(&mut out, validator);
                out
            }
            Self::Undelegate { validator } => {
                let mut out = vec![2];
                push_text(&mut out, validator);
                out
            }
            Self::ClaimUnbonded => vec![3],
            Self::Evm => vec![4],
            Self::GrantAccrual { recipient } => {
                let mut out = vec![5];
                push_text(&mut out, recipient);
                out
            }
            Self::StorageRegister {
                capacity_gib,
                network_group,
            } => {
                let mut out = vec![6];
                out.extend_from_slice(&capacity_gib.to_be_bytes());
                push_text(&mut out, network_group);
                out
            }
            Self::StorageDeal {
                merkle_root,
                size_bytes,
                days,
                replicas,
            } => {
                let mut out = vec![7];
                push_text(&mut out, merkle_root);
                out.extend_from_slice(&size_bytes.to_be_bytes());
                out.extend_from_slice(&days.to_be_bytes());
                out.extend_from_slice(&(replicas.len() as u64).to_be_bytes());
                for replica in replicas {
                    push_text(&mut out, replica);
                }
                out
            }
            Self::StorageRefund { deal_id } => {
                let mut out = vec![8];
                push_text(&mut out, deal_id);
                out
            }
            Self::StorageExit => vec![9],
            Self::PqEvm {
                data,
                gas_limit,
                gas_price,
            } => {
                let mut out = vec![10];
                push_text(&mut out, data);
                out.extend_from_slice(&gas_limit.to_be_bytes());
                out.extend_from_slice(&gas_price.to_be_bytes());
                out
            }
        }
    }
}

/// JSON 구현의 128비트 숫자 지원 여부와 무관한 고정 표현입니다.
/// 새 데이터는 십진 문자열로 쓰고, 기존 원장/P2P JSON의 숫자도 계속 읽습니다.
pub(crate) mod optional_decimal_u128 {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(value: &Option<u128>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(value) => serializer.serialize_str(&value.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Option<u128>, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct Wrapped(#[serde(with = "super::decimal_u128")] u128);
        Ok(Option::<Wrapped>::deserialize(deserializer)?.map(|Wrapped(value)| value))
    }
}

pub(crate) mod decimal_u128 {
    use serde::de::{self, Visitor};
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S>(value: &u128, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<u128, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DecimalU128Visitor;

        impl Visitor<'_> for DecimalU128Visitor {
            type Value = u128;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("u128 범위의 십진 문자열 또는 음수가 아닌 정수")
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(u128::from(value))
            }

            fn visit_u128<E>(self, value: u128) -> Result<Self::Value, E> {
                Ok(value)
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                value.parse::<u128>().map_err(E::custom)
            }

            fn visit_string<E>(self, value: String) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                self.visit_str(&value)
            }
        }

        deserializer.deserialize_any(DecimalU128Visitor)
    }
}

impl Transaction {
    /// 직렬화 구현이 바뀌어도 같은 서명 결과가 나오도록 필드를 고정 순서로 조합합니다.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        push_text(&mut bytes, &self.from);
        push_text(&mut bytes, &self.to);
        bytes.extend_from_slice(&self.amount.to_be_bytes());
        bytes.extend_from_slice(&self.fee.to_be_bytes());
        bytes.extend_from_slice(&self.nonce.to_be_bytes());
        if !self.action.is_transfer() {
            bytes.extend_from_slice(b"IEUM-TX-ACTION-V1");
            bytes.extend_from_slice(&self.action.consensus_bytes());
        }
        bytes
    }

    /// mempool 중복 검사와 블록 해시에 사용할 거래 식별자입니다.
    /// IEUM 거래 ID 또는 Ethereum 해시(keccak256(raw)) 중 하나와 일치하는지 확인합니다.
    pub fn matches_hash(&self, wanted: &str) -> bool {
        let wanted = wanted.trim_start_matches("0x");
        self.id().eq_ignore_ascii_case(wanted)
            || crate::raw_transaction::ethereum_hash(self)
                .is_some_and(|hash| hash[2..].eq_ignore_ascii_case(wanted))
    }

    pub fn id(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.signing_bytes());
        hasher.update(self.signature.as_bytes());
        hex::encode(hasher.finalize())
    }
}

/// 확정된 거래 묶음입니다. 빈 거래 블록은 만들지 않는 것이 이 체인의 기본 정책입니다.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Block {
    pub height: u64,
    pub previous_hash: String,
    pub timestamp: u64,
    pub producer: Address,
    pub transactions: Vec<Transaction>,
    /// 합의된 시각에 실행하는 시스템 이벤트입니다. 기존 블록 호환을 위해 기본값은 빈 목록입니다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system_events: Vec<ScheduledEvent>,
    /// 프로토콜 v12부터 이 블록 거래에 적용하는 바이트당 기본 요금(wei). 이전 블록은 없습니다.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "optional_decimal_u128"
    )]
    pub base_fee_per_byte: Option<u128>,
    pub hash: String,
}

impl Block {
    /// 모든 노드가 동일하게 시작하는 0번 블록입니다.
    pub fn genesis() -> Self {
        Self::genesis_at(0)
    }

    /// 제네시스 설정에 기록된 합의 시각으로 0번 블록을 만듭니다.
    pub fn genesis_at(timestamp: u64) -> Self {
        let mut block = Self {
            height: 0,
            previous_hash: "0".repeat(64),
            timestamp,
            producer: "genesis".into(),
            transactions: vec![],
            system_events: vec![],
            base_fee_per_byte: None,
            hash: String::new(),
        };
        block.hash = block.calculate_hash();
        block
    }

    pub fn new(
        height: u64,
        previous_hash: String,
        timestamp: u64,
        producer: Address,
        transactions: Vec<Transaction>,
    ) -> Self {
        let mut block = Self {
            height,
            previous_hash,
            timestamp,
            producer,
            transactions,
            system_events: vec![],
            base_fee_per_byte: None,
            hash: String::new(),
        };
        block.hash = block.calculate_hash();
        block
    }

    /// 블록의 모든 합의 대상 필드를 고정 순서로 해시합니다.
    pub fn calculate_hash(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.height.to_be_bytes());
        hasher.update(self.previous_hash.as_bytes());
        hasher.update(self.timestamp.to_be_bytes());
        hasher.update(self.producer.as_bytes());
        for tx in &self.transactions {
            hasher.update(tx.id().as_bytes());
        }
        // v0.16.x까지 생성된 블록은 이 필드가 없으므로 빈 목록은 해시에 넣지 않습니다.
        for event in &self.system_events {
            hasher.update(event.id.as_bytes());
            hasher.update(event.consensus_bytes());
        }
        // v12 이전 블록은 요금 필드가 없으므로 해시가 그대로입니다.
        if let Some(rate) = self.base_fee_per_byte {
            hasher.update(b"base-fee-per-byte:");
            hasher.update(rate.to_be_bytes());
        }
        hex::encode(hasher.finalize())
    }

    pub fn with_base_fee_per_byte(mut self, rate: Option<u128>) -> Self {
        self.base_fee_per_byte = rate;
        self.hash = self.calculate_hash();
        self
    }

    pub fn with_system_events(mut self, events: Vec<ScheduledEvent>) -> Self {
        self.system_events = events;
        self.hash = self.calculate_hash();
        self
    }
}

fn push_text(bytes: &mut Vec<u8>, value: &str) {
    bytes.extend_from_slice(&(value.len() as u64).to_be_bytes());
    bytes.extend_from_slice(value.as_bytes());
}
