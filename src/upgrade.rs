use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProtocolUpgrade {
    pub name: String,
    pub activation_height: u64,
    pub protocol_version: u32,
}

const MAINNET_CHAIN_ID: u64 = 21_004;

/// 제네시스를 바꾸지 않고 제네시스 일정 뒤에 덧붙이는 업그레이드입니다(제네시스 해시별).
/// 새 항목은 운영 4노드가 모두 새 바이너리를 쓴 뒤의 높이로만 넣습니다.
const POST_GENESIS_UPGRADES: &[(&str, &str, u64, u32)] = &[
    (
        "4c7eded0f04919fd9b7906f8570fb58f655bd442e95ade730e0a655990fff4ee",
        "legacy-signature-sunset-v10",
        10,
        10,
    ),
    (
        "4c7eded0f04919fd9b7906f8570fb58f655bd442e95ade730e0a655990fff4ee",
        "pq-evm-v11",
        20,
        11,
    ),
    (
        "4c7eded0f04919fd9b7906f8570fb58f655bd442e95ade730e0a655990fff4ee",
        "fee-market-legacy-evm-end-v12",
        100,
        12,
    ),
];
/// 운영 4노드의 `config/upgrades.json`과 같아야 합니다. 새 업그레이드는 양쪽에 같은 높이로 넣습니다.
const MAINNET_UPGRADES: &str = include_str!("../config/upgrades_mainnet.json");

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpgradeSchedule {
    pub upgrades: Vec<ProtocolUpgrade>,
}

impl UpgradeSchedule {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref();
        if !path.exists() {
            return Ok(Self::default());
        }
        let bytes = fs::read(path).map_err(|error| error.to_string())?;
        Self::parse(&bytes)
    }

    /// 메인넷 일반 노드(지갑 내장 Core 등)는 `upgrades.json`이 없어 v1로 검증하다 이후 블록을
    /// 거절할 수 있습니다. 파일이 없으면 릴리스에 넣은 메인넷 일정을 쓰고, 있으면 파일을 그대로 씁니다
    /// (서버는 운영자가 파일로 관리합니다).
    pub fn load_for_chain(
        path: impl AsRef<Path>,
        chain_id: u64,
    ) -> Result<(Self, &'static str), String> {
        let path = path.as_ref();
        if path.exists() || chain_id != MAINNET_CHAIN_ID {
            return Ok((Self::load(path)?, "file"));
        }
        Ok((Self::mainnet(), "built-in"))
    }

    /// 제네시스에 고정된 일정(높이 순 정렬).
    pub fn from_genesis(upgrades: &[ProtocolUpgrade]) -> Self {
        let mut upgrades = upgrades.to_vec();
        upgrades.sort_by_key(|upgrade| upgrade.activation_height);
        Self { upgrades }
    }

    /// 제네시스 일정 + 이 제네시스에 덧붙인 업그레이드(제네시스 이후 높이·버전만 인정).
    pub fn from_genesis_with_extensions(upgrades: &[ProtocolUpgrade], genesis_hash: &str) -> Self {
        let mut schedule = Self::from_genesis(upgrades);
        let hash = genesis_hash.trim_start_matches("0x");
        let last_height = schedule
            .upgrades
            .last()
            .map(|u| u.activation_height)
            .unwrap_or(0);
        let last_version = schedule
            .upgrades
            .last()
            .map(|u| u.protocol_version)
            .unwrap_or(1);
        for (genesis, name, height, version) in POST_GENESIS_UPGRADES {
            if genesis.eq_ignore_ascii_case(hash)
                && *height > last_height
                && *version > last_version
            {
                schedule.upgrades.push(ProtocolUpgrade {
                    name: (*name).to_string(),
                    activation_height: *height,
                    protocol_version: *version,
                });
            }
        }
        schedule
            .upgrades
            .sort_by_key(|upgrade| upgrade.activation_height);
        schedule
    }

    pub fn mainnet() -> Self {
        Self::parse(MAINNET_UPGRADES.as_bytes())
            .expect("내장 메인넷 업그레이드 일정은 항상 올바릅니다.")
    }

    fn parse(bytes: &[u8]) -> Result<Self, String> {
        let mut schedule: Self =
            serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        schedule
            .upgrades
            .sort_by_key(|upgrade| upgrade.activation_height);
        for pair in schedule.upgrades.windows(2) {
            if pair[0].activation_height == pair[1].activation_height {
                return Err("같은 높이에 두 프로토콜 업그레이드를 등록할 수 없습니다.".into());
            }
        }
        Ok(schedule)
    }

    /// 이 프로토콜 버전이 처음 켜지는 높이입니다. 일정에 없으면 None입니다.
    pub fn activation_height_of(&self, version: u32) -> Option<u64> {
        self.upgrades
            .iter()
            .filter(|upgrade| upgrade.protocol_version >= version)
            .map(|upgrade| upgrade.activation_height)
            .min()
    }

    pub fn version_at(&self, height: u64) -> u32 {
        self.upgrades
            .iter()
            .filter(|upgrade| upgrade.activation_height <= height)
            .map(|upgrade| upgrade.protocol_version)
            .next_back()
            .unwrap_or(1)
    }

    pub fn ensure_supported(&self, height: u64, supported: u32) -> Result<(), String> {
        let required = self.version_at(height);
        if required > supported {
            return Err(format!(
                "높이 {height}부터 프로토콜 v{required}이 필요합니다. 노드를 업그레이드하세요."
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_genesis_schedule_gets_built_in_v10_extension_only_for_its_hash() {
        let genesis_upgrades = vec![ProtocolUpgrade {
            name: "pq-genesis-v9".into(),
            activation_height: 1,
            protocol_version: 9,
        }];
        let mainnet = UpgradeSchedule::from_genesis_with_extensions(
            &genesis_upgrades,
            "0x4c7eded0f04919fd9b7906f8570fb58f655bd442e95ade730e0a655990fff4ee",
        );
        assert_eq!(mainnet.version_at(9), 9);
        assert_eq!(mainnet.version_at(10), 10);
        assert_eq!(mainnet.version_at(19), 10);
        assert_eq!(mainnet.version_at(20), 11);
        assert_eq!(mainnet.version_at(99), 11);
        assert_eq!(mainnet.version_at(100), 12);
        assert_eq!(mainnet.activation_height_of(12), Some(100));
        let other = UpgradeSchedule::from_genesis_with_extensions(&genesis_upgrades, "00");
        assert_eq!(other.version_at(1_000), 9);
    }

    #[test]
    fn mainnet_client_without_file_uses_built_in_schedule() {
        let missing =
            std::env::temp_dir().join(format!("ieum-no-upgrades-{}.json", std::process::id()));
        let (schedule, source) = UpgradeSchedule::load_for_chain(&missing, 21_004).unwrap();
        assert_eq!(source, "built-in");
        assert_eq!(schedule.version_at(22), 1);
        assert_eq!(schedule.version_at(23), 3);
        assert_eq!(schedule.version_at(207), 7);
        assert_eq!(schedule.version_at(259), 7);
        assert_eq!(schedule.version_at(260), 8);
        let (test_schedule, source) = UpgradeSchedule::load_for_chain(&missing, 21_005).unwrap();
        assert_eq!((source, test_schedule.version_at(1_000_000)), ("file", 1));
    }

    #[test]
    fn existing_file_wins_over_built_in_schedule() {
        let path = std::env::temp_dir().join(format!("ieum-upgrades-{}.json", std::process::id()));
        fs::write(
            &path,
            r#"{"upgrades":[{"name":"x","activation_height":5,"protocol_version":3}]}"#,
        )
        .unwrap();
        let (schedule, source) = UpgradeSchedule::load_for_chain(&path, 21_004).unwrap();
        assert_eq!(source, "file");
        assert_eq!(schedule.version_at(300), 3);
        let _ = fs::remove_file(path);
    }
}
