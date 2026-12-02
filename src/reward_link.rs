//! 노드 보상을 노드 지갑 대신 사용자 지갑 주소로 받도록 연결합니다.
//!
//! 연결 파일은 노드 데이터 폴더에만 둡니다. 원격에서 보상 주소를 바꾸는 RPC는
//! 만들지 않습니다(리버스 프록시 뒤 RPC에서 남의 노드 보상을 가로채는 경로가 됨).
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const REWARD_LINK_FILE: &str = "data/keys/reward_link.json";
const MAX_LINK_FILE_BYTES: u64 = 4 * 1024;

/// 검증자가 확인하는 보상 등록 메시지와 같은 바이트입니다.
pub fn registration_message(reward_address: &str, peer_id: &str) -> Vec<u8> {
    format!("ieum-node-reward-registration-v1:{reward_address}:{peer_id}").into_bytes()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RewardLink {
    pub reward_address: String,
    pub peer_id: String,
    pub reward_signature_hex: String,
}

impl RewardLink {
    /// 이 노드(PeerId)용으로 사용자 지갑이 직접 서명한 연결인지 확인합니다.
    pub fn verify(&self, local_peer_id: &str) -> Result<(), String> {
        // 적립·잔액은 소문자 주소로 기록되므로 대소문자가 섞인 주소는 받지 않습니다.
        let address = self.reward_address.as_bytes();
        if address.len() != 42
            || !self.reward_address.starts_with("0x")
            || !address[2..]
                .iter()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
        {
            return Err("보상 주소는 소문자 0x + 40자리 hex여야 합니다.".into());
        }
        if self.peer_id != local_peer_id {
            return Err("다른 노드(PeerId)용으로 서명된 연결입니다.".into());
        }
        crate::account::verify_account_signature(
            &self.reward_address,
            &registration_message(&self.reward_address, &self.peer_id),
            &self.reward_signature_hex,
        )
    }

    /// 파일이 없으면 None, 있으면 검증까지 마친 연결을 돌려줍니다.
    pub fn load(path: &Path, local_peer_id: &str) -> Result<Option<Self>, String> {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("보상 주소 연결 파일 확인 실패: {error}")),
        };
        if !metadata.is_file() || metadata.len() > MAX_LINK_FILE_BYTES {
            return Err("보상 주소 연결 파일 형식이 올바르지 않습니다.".into());
        }
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("보상 주소 연결 파일 읽기 실패: {error}"))?;
        let link: Self = serde_json::from_str(&text)
            .map_err(|error| format!("보상 주소 연결 파일 해석 실패: {error}"))?;
        link.verify(local_peer_id)?;
        Ok(Some(link))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::AccountWallet;

    const PEER: &str = "12D3KooWExamplePeer";

    fn signed(wallet: &AccountWallet, peer_id: &str) -> RewardLink {
        let reward_address = wallet.address();
        RewardLink {
            reward_signature_hex: wallet
                .sign_bytes(&registration_message(&reward_address, peer_id)),
            reward_address,
            peer_id: peer_id.into(),
        }
    }

    #[test]
    fn message_matches_validator_registration_bytes() {
        assert_eq!(
            registration_message("0xabc", PEER),
            crate::network::NodeRewardRegistration::bytes_to_sign("0xabc", PEER)
        );
    }

    #[test]
    fn accepts_only_owner_signature_for_this_peer() {
        let owner = AccountWallet::new();
        let attacker = AccountWallet::new();
        signed(&owner, PEER).verify(PEER).unwrap();

        // 다른 노드용 서명 재사용 차단
        assert!(signed(&owner, "12D3KooWOtherPeer").verify(PEER).is_err());
        // 남의 주소를 자기 서명으로 등록 차단
        let mut forged = signed(&attacker, PEER);
        forged.reward_address = owner.address();
        assert!(forged.verify(PEER).is_err());
        // 대문자 주소는 적립 키가 달라지므로 거부
        let mut upper = signed(&owner, PEER);
        upper.reward_address = upper.reward_address.to_uppercase().replacen("0X", "0x", 1);
        assert!(upper.verify(PEER).is_err());
    }

    #[test]
    fn missing_file_falls_back_and_bad_file_is_rejected() {
        let dir = std::env::temp_dir().join(format!("ieum-reward-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("reward_link.json");
        let _ = std::fs::remove_file(&path);
        assert_eq!(RewardLink::load(&path, PEER).unwrap(), None);

        let owner = AccountWallet::new();
        let link = signed(&owner, PEER);
        std::fs::write(&path, serde_json::to_string(&link).unwrap()).unwrap();
        assert_eq!(RewardLink::load(&path, PEER).unwrap(), Some(link));

        std::fs::write(
            &path,
            r#"{"rewardAddress":"0x1","peerId":"x","rewardSignatureHex":"","extra":1}"#,
        )
        .unwrap();
        assert!(RewardLink::load(&path, PEER).is_err());
        std::fs::write(&path, vec![b' '; 5000]).unwrap();
        assert!(RewardLink::load(&path, PEER).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
