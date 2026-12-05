use crate::consensus::Validator;
use crate::model::Address;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const IEUM_BASE_UNIT: u128 = 1_000_000_000_000_000_000;
pub const IEUM_MAX_SUPPLY: u128 = 210_000_000 * IEUM_BASE_UNIT;
pub const IEUM_FOUNDATION_ALLOCATION: u128 = 21_000_000 * IEUM_BASE_UNIT;
/// 양자내성(PQ) 제네시스의 재단 주소(ML-DSA-44). R2 제네시스 리셋 때 정한다.
pub const IEUM_FOUNDATION_ADDRESS: &str =
    "ieum1qxz6nwxygaagc5s0pgn9xzrvmjkmsfcg2dj82n3erlhktw28j3zswm776y6";
/// v0.23.9~1.0.22 제네시스의 재단 주소(secp256k1). 잔액 이월 때만 쓴다.
pub const LEGACY_FOUNDATION_ADDRESS: &str = "0x356456ff1216b57a6f8891b195b42d296789b67d";
/// 양자내성(PQ) 메인넷 Genesis 시각(v1.0.23.0, 높이 246에서 잔액·nonce 이월).
pub const IEUM_MAINNET_GENESIS_TIME: u64 = 1_796_483_640;

/// 모든 노드가 동일하게 보관해야 하는 체인 시작 설정입니다.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GenesisConfig {
    pub chain_id: u64,
    pub network_name: String,
    pub genesis_time: u64,
    /// 합의 규칙이 허용하는 IEUM 최대 발행량입니다.
    pub max_supply: u128,
    /// 최소 단위(1 IEUM = 10^18)입니다. 운영 배분량이 u64를 넘을 수 있어 u128을 씁니다.
    pub initial_balances: Vec<(Address, u128)>,
    /// 유통량에서 제외할 재단 락업·베스팅 주소입니다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locked_addresses: Vec<Address>,
    pub validators: Vec<Validator>,
    pub max_block_bytes: u64,
    /// 모든 활성 블록 파일을 합한 최대 크기입니다. 과거 이름도 읽을 수 있습니다.
    #[serde(alias = "max_segment_bytes")]
    pub max_active_block_bytes: u64,
    /// 이전 체인에서 이월한 다음 nonce. 옛 서명 거래 재전송(리플레이)을 막는다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub initial_nonces: Vec<(Address, u64)>,
    /// 제네시스에 고정한 프로토콜 업그레이드 일정. 있으면 config/upgrades.json보다 우선한다.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upgrades: Vec<crate::upgrade::ProtocolUpgrade>,
    /// 잔액을 이월해 온 이전 체인의 마지막 확정 지점(감사용).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predecessor: Option<GenesisPredecessor>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct GenesisPredecessor {
    pub genesis_hash: String,
    pub height: u64,
    pub block_hash: String,
    pub state_root: String,
}

impl GenesisConfig {
    pub fn validate_production_safety(&self) -> Result<(), String> {
        const KNOWN_DEVELOPMENT_ADDRESSES: [&str; 4] = [
            "0xB0E5863D0DDf7e105e409Fee0eCC0123a362e14B",
            "0x3252b7b65e50B54508974dB8d634134B0bd6be90",
            "0xf0DCB0Ea878057Ff5C78C4737023f900ECe09e7B",
            "0xD5ac7674AC15E3Df0B7D737CF8Cb8f2Ea713F329",
        ];
        self.validate()?;
        if self.network_name.to_ascii_lowercase().contains("test") {
            return Err("mainnet strict 모드에서 test network_name을 사용할 수 없습니다.".into());
        }
        if self.initial_balances.iter().any(|(address, balance)| {
            *balance > 0
                && KNOWN_DEVELOPMENT_ADDRESSES
                    .iter()
                    .any(|known| address.eq_ignore_ascii_case(known))
        }) {
            return Err(
                "공개된 개발 개인키 주소에 genesis 잔액이 있어 mainnet strict 시작을 거부합니다."
                    .into(),
            );
        }
        if self.max_supply != IEUM_MAX_SUPPLY {
            return Err("IEUM mainnet 최대 발행량은 210,000,000 IEUM이어야 합니다.".into());
        }
        if self.is_post_quantum() {
            return self.validate_post_quantum_safety();
        }
        let foundation = self
            .initial_balances
            .iter()
            .find(|(address, _)| address.eq_ignore_ascii_case(IEUM_FOUNDATION_ADDRESS))
            .map(|(_, balance)| *balance)
            .unwrap_or(0);
        if foundation != IEUM_FOUNDATION_ALLOCATION {
            return Err("재단 최초 배분량은 21,000,000 IEUM이어야 합니다.".into());
        }
        Ok(())
    }

    /// 모든 검증자가 ML-DSA(ieum1) 키인 양자내성 제네시스인지.
    pub fn is_post_quantum(&self) -> bool {
        !self.validators.is_empty()
            && self
                .validators
                .iter()
                .all(|validator| crate::pq::is_pq_address(&validator.id))
    }

    fn validate_post_quantum_safety(&self) -> Result<(), String> {
        let foundation = self
            .initial_balances
            .iter()
            .find(|(address, _)| address == IEUM_FOUNDATION_ADDRESS)
            .map(|(_, balance)| *balance)
            .unwrap_or(0);
        if !crate::pq::is_pq_address(IEUM_FOUNDATION_ADDRESS) || foundation == 0 {
            return Err("PQ 제네시스에는 ieum1 재단 주소 잔액이 있어야 합니다.".into());
        }
        if self.initial_balances.iter().any(|(address, balance)| {
            *balance > 0 && address.eq_ignore_ascii_case(LEGACY_FOUNDATION_ADDRESS)
        }) {
            return Err("이전 재단(secp256k1) 주소 잔액은 PQ 재단 주소로 옮겨야 합니다.".into());
        }
        if self.predecessor.is_none() {
            return Err("PQ 제네시스에는 이전 체인 정보(predecessor)가 필요합니다.".into());
        }
        let pq_active = self.upgrades.iter().any(|upgrade| {
            upgrade.activation_height <= 1
                && upgrade.protocol_version >= crate::pq::PQ_PROTOCOL_VERSION
        });
        if !pq_active {
            return Err("PQ 제네시스는 높이 1부터 프로토콜 v9 이상이어야 합니다.".into());
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.chain_id == 0 {
            return Err("chain_id는 0일 수 없습니다.".into());
        }
        if self.max_supply == 0 {
            return Err("max_supply는 0일 수 없습니다.".into());
        }
        let mut balance_addresses = HashSet::new();
        let mut initial_supply = 0u128;
        for (address, balance) in &self.initial_balances {
            if !balance_addresses.insert(address.to_ascii_lowercase()) {
                return Err("제네시스 잔액 주소는 중복될 수 없습니다.".into());
            }
            initial_supply = initial_supply
                .checked_add(*balance)
                .ok_or("제네시스 발행량 합계가 u128 범위를 넘습니다.")?;
        }
        if initial_supply > self.max_supply {
            return Err("제네시스 발행량이 최대 발행량을 넘습니다.".into());
        }
        let mut locked = HashSet::new();
        for address in &self.locked_addresses {
            let normalized = address.to_ascii_lowercase();
            if !balance_addresses.contains(&normalized) || !locked.insert(normalized) {
                return Err("locked_addresses는 제네시스에 존재하는 고유 주소여야 합니다.".into());
            }
        }
        if self.validators.len() < 4 {
            return Err("BFT 제네시스 검증자는 최소 4개가 필요합니다.".into());
        }
        let mut validator_ids = HashSet::new();
        for validator in &self.validators {
            if validator.voting_power == 0
                || !crate::pq::is_validator_id(&validator.id)
                || !validator_ids.insert(&validator.id)
            {
                return Err(
                    "검증자 ID는 고유한 Ed25519 공개키(32바이트 hex) 또는 ML-DSA-65 PQ 주소(ieum1…)이고 투표권은 1 이상이어야 합니다."
                        .into(),
                );
            }
        }
        let mut nonce_addresses = HashSet::new();
        for (address, _) in &self.initial_nonces {
            if !crate::pq::is_ledger_address(address) || !nonce_addresses.insert(address) {
                return Err("initial_nonces 주소는 고유한 원장 주소여야 합니다.".into());
            }
        }
        let mut heights = HashSet::new();
        for upgrade in &self.upgrades {
            if !heights.insert(upgrade.activation_height) {
                return Err("같은 높이에 두 프로토콜 업그레이드를 둘 수 없습니다.".into());
            }
        }
        if self.max_block_bytes == 0 || self.max_block_bytes > 4 * 1024 * 1024 {
            return Err("모바일 호환을 위해 블록은 1바이트~4MiB여야 합니다.".into());
        }
        if self.max_active_block_bytes == 0 || self.max_active_block_bytes > 100_000_000 {
            return Err("활성 블록 전체 크기는 100MB 이하여야 합니다.".into());
        }
        Ok(())
    }

    /// 설정 파일 자체의 결정론적 식별자입니다. 운영망 배포 뒤에는 바꾸면 안 됩니다.
    pub fn genesis_hash(&self) -> Result<String, String> {
        self.validate()?;
        let bytes = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::AccountWallet;

    #[test]
    fn bundled_genesis_is_post_quantum_mainnet_with_carried_ledger() {
        let genesis: GenesisConfig =
            serde_json::from_str(include_str!("../config/genesis.json")).unwrap();
        genesis.validate().unwrap();
        assert_eq!(genesis.chain_id, 21_004);
        assert_eq!(genesis.network_name, "ieum-mainnet");
        assert_eq!(genesis.genesis_time, IEUM_MAINNET_GENESIS_TIME);
        assert!(genesis.is_post_quantum());
        for validator in &genesis.validators {
            assert_eq!(
                crate::pq::pq_address_scheme(&validator.id).unwrap(),
                crate::pq::SigScheme::MlDsa65
            );
        }
        assert_eq!(
            crate::pq::pq_address_scheme(IEUM_FOUNDATION_ADDRESS).unwrap(),
            crate::pq::SigScheme::MlDsa44
        );
        let total: u128 = genesis.initial_balances.iter().map(|(_, v)| *v).sum();
        // 이월 총잔액은 이전 체인 최초 발행량(21,070,100 IEUM) 근처이고 최대 발행량 이하여야 한다.
        assert!((21_070_000 * IEUM_BASE_UNIT..=IEUM_MAX_SUPPLY).contains(&total));
        assert!(
            !genesis
                .initial_balances
                .iter()
                .any(|(address, _)| { address.eq_ignore_ascii_case(LEGACY_FOUNDATION_ADDRESS) })
        );
        assert!(!genesis.initial_nonces.is_empty());
        let predecessor = genesis.predecessor.as_ref().unwrap();
        assert!(predecessor.height >= 245);
        assert_eq!(
            predecessor.genesis_hash,
            "82cfc3615112766f3eb151a8677890c1b74ce6bce8463a1a3590991c383650f6"
        );
        genesis.validate_production_safety().unwrap();
        for (key_byte, address) in (42u8..=45).zip([
            "0xB0E5863D0DDf7e105e409Fee0eCC0123a362e14B",
            "0x3252b7b65e50B54508974dB8d634134B0bd6be90",
            "0xf0DCB0Ea878057Ff5C78C4737023f900ECe09e7B",
            "0xD5ac7674AC15E3Df0B7D737CF8Cb8f2Ea713F329",
        ]) {
            let wallet = AccountWallet::from_private_key([key_byte; 32]).unwrap();
            assert!(wallet.address().eq_ignore_ascii_case(address));
            assert!(
                !genesis
                    .initial_balances
                    .iter()
                    .any(|(candidate, _)| candidate.eq_ignore_ascii_case(address))
            );
        }
    }

    #[test]
    fn ci_genesis_keeps_the_four_transfer_test_balances() {
        let genesis: GenesisConfig =
            serde_json::from_str(include_str!("../config/genesis_test.json")).unwrap();
        genesis.validate().unwrap();
        assert_eq!(genesis.chain_id, 21_005);
        assert_eq!(genesis.network_name, "ieum-ci");
        assert_eq!(
            genesis
                .initial_balances
                .iter()
                .map(|(_, value)| *value)
                .sum::<u128>(),
            80_104u128 * 10u128.pow(18)
        );
        for address in [
            "0xB0E5863D0DDf7e105e409Fee0eCC0123a362e14B",
            "0x3252b7b65e50B54508974dB8d634134B0bd6be90",
            "0xf0DCB0Ea878057Ff5C78C4737023f900ECe09e7B",
            "0xD5ac7674AC15E3Df0B7D737CF8Cb8f2Ea713F329",
        ] {
            assert!(genesis.initial_balances.iter().any(|(candidate, balance)| {
                candidate.eq_ignore_ascii_case(address) && *balance == 10u128.pow(18)
            }));
        }
        assert!(genesis.validate_production_safety().is_err());
    }

    #[test]
    fn rejects_initial_supply_above_the_consensus_cap() {
        let mut genesis: GenesisConfig =
            serde_json::from_str(include_str!("../config/genesis.json")).unwrap();
        genesis.initial_balances[0].1 = IEUM_MAX_SUPPLY;
        assert!(genesis.validate().is_err());
    }

    #[test]
    fn pq_mainnet_requires_foundation_balance_and_no_legacy_foundation() {
        let mut genesis: GenesisConfig =
            serde_json::from_str(include_str!("../config/genesis.json")).unwrap();
        genesis
            .initial_balances
            .retain(|(address, _)| address != IEUM_FOUNDATION_ADDRESS);
        assert!(genesis.validate_production_safety().is_err());
        let mut genesis: GenesisConfig =
            serde_json::from_str(include_str!("../config/genesis.json")).unwrap();
        genesis
            .initial_balances
            .push((LEGACY_FOUNDATION_ADDRESS.into(), 1));
        assert!(genesis.validate_production_safety().is_err());
    }

    fn pq_test_genesis() -> GenesisConfig {
        let validators = (1..=4u8)
            .map(|seed| {
                Validator::new(
                    crate::Wallet::from_pq_seed(crate::pq::SigScheme::MlDsa65, [seed; 32])
                        .unwrap()
                        .address(),
                    100,
                )
            })
            .collect();
        GenesisConfig {
            chain_id: 21_004,
            network_name: "ieum-pq-test".into(),
            genesis_time: 1,
            max_supply: IEUM_MAX_SUPPLY,
            initial_balances: vec![("0x00000000000000000000000000000000000000aa".into(), 5)],
            locked_addresses: vec![],
            validators,
            max_block_bytes: 1_048_576,
            max_active_block_bytes: 99_000_000,
            initial_nonces: vec![("0x00000000000000000000000000000000000000aa".into(), 7)],
            upgrades: vec![crate::upgrade::ProtocolUpgrade {
                name: "pq-genesis-v9".into(),
                activation_height: 1,
                protocol_version: crate::pq::PQ_PROTOCOL_VERSION,
            }],
            predecessor: Some(GenesisPredecessor {
                genesis_hash: "00".repeat(32),
                height: 245,
                block_hash: "11".repeat(32),
                state_root: "22".repeat(32),
            }),
        }
    }

    #[test]
    fn pq_genesis_carries_nonces_into_ledger_and_rebuild() {
        let genesis = pq_test_genesis();
        assert!(genesis.is_post_quantum());
        let mut chain = crate::Blockchain::from_genesis(&genesis).unwrap();
        let address = "0x00000000000000000000000000000000000000aa";
        assert_eq!(chain.next_nonce(address), 7);
        chain.verify_and_rebuild().unwrap();
        assert_eq!(chain.next_nonce(address), 7);
        assert_eq!(chain.balance_of(address), 5);
    }

    #[test]
    fn new_genesis_fields_do_not_change_legacy_genesis_hash() {
        let mut genesis = pq_test_genesis();
        genesis.initial_nonces.clear();
        genesis.upgrades.clear();
        genesis.predecessor = None;
        let json = serde_json::to_string(&genesis).unwrap();
        assert!(!json.contains("initial_nonces"));
        assert!(!json.contains("upgrades"));
        assert!(!json.contains("predecessor"));
    }

    #[test]
    fn pq_genesis_rejects_duplicate_nonce_addresses_and_upgrade_heights() {
        let mut genesis = pq_test_genesis();
        genesis
            .initial_nonces
            .push(genesis.initial_nonces[0].clone());
        assert!(genesis.validate().is_err());
        let mut genesis = pq_test_genesis();
        genesis.upgrades.push(genesis.upgrades[0].clone());
        assert!(genesis.validate().is_err());
    }

    #[test]
    fn pq_safety_requires_predecessor_and_v9_from_height_one() {
        let mut genesis = pq_test_genesis();
        genesis.network_name = "ieum-mainnet".into();
        genesis.predecessor = None;
        assert!(genesis.validate_post_quantum_safety().is_err());
        let mut genesis = pq_test_genesis();
        genesis.upgrades[0].activation_height = 2;
        assert!(genesis.validate_post_quantum_safety().is_err());
    }
}
