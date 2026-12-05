//! IEUM: TLS 1.3 X25519MLKEM768 하이브리드 키 교환 (draft-ietf-tls-ecdhe-mlkem, 코드포인트 0x11ec).
//!
//! - 클라이언트 share = ML-KEM-768 캡슐화 키(1184) ‖ X25519 공개키(32)
//! - 서버 share      = ML-KEM-768 암호문(1088) ‖ X25519 공개키(32)
//! - 공유 비밀       = ML-KEM 비밀(32) ‖ X25519 비밀(32)
//!
//! 두 알고리즘을 모두 깨야 세션 키가 노출됩니다. 상대가 지원하지 않으면 rustls가
//! HelloRetryRequest로 X25519로 내려가므로 기존 노드와도 연결됩니다.

use ring::rand::{SecureRandom, SystemRandom};
use rustls::crypto::{ActiveKeyExchange, CompletedKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::{Error, NamedGroup, PeerMisbehaved, ProtocolVersion};

const MLKEM_PUBLIC_KEY_LEN: usize = 1184;
const MLKEM_CIPHERTEXT_LEN: usize = 1088;
const X25519_LEN: usize = 32;

/// 우선순위 1: 하이브리드, 2: 기존 X25519(하위 호환).
pub(crate) fn kx_groups() -> Vec<&'static dyn SupportedKxGroup> {
    vec![X25519MLKEM768, rustls::crypto::ring::kx_group::X25519]
}

pub(crate) static X25519MLKEM768: &dyn SupportedKxGroup = &HybridX25519MlKem768;

fn classical() -> &'static dyn SupportedKxGroup {
    rustls::crypto::ring::kx_group::X25519
}

fn invalid_share() -> Error {
    Error::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare)
}

fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0u8; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::FailedToGetRandomBytes)?;
    Ok(bytes)
}

#[derive(Debug)]
struct HybridX25519MlKem768;

impl SupportedKxGroup for HybridX25519MlKem768 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, Error> {
        let classical = classical().start()?;
        let pair = libcrux_ml_kem::mlkem768::generate_key_pair(random::<64>()?);
        let mut pub_key = Vec::with_capacity(MLKEM_PUBLIC_KEY_LEN + X25519_LEN);
        pub_key.extend_from_slice(pair.pk());
        pub_key.extend_from_slice(classical.pub_key());
        Ok(Box::new(ActiveHybrid {
            classical,
            pair: Box::new(pair),
            pub_key,
        }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, Error> {
        if client_share.len() != MLKEM_PUBLIC_KEY_LEN + X25519_LEN {
            return Err(invalid_share());
        }
        let (pq_share, classical_share) = client_share.split_at(MLKEM_PUBLIC_KEY_LEN);
        let public_key = libcrux_ml_kem::mlkem768::MlKem768PublicKey::try_from(pq_share)
            .map_err(|_| invalid_share())?;
        if !libcrux_ml_kem::mlkem768::validate_public_key(&public_key) {
            return Err(invalid_share());
        }
        let classical = classical().start_and_complete(classical_share)?;
        let (ciphertext, pq_secret) =
            libcrux_ml_kem::mlkem768::encapsulate(&public_key, random::<32>()?);

        let mut pub_key = Vec::with_capacity(MLKEM_CIPHERTEXT_LEN + X25519_LEN);
        pub_key.extend_from_slice(ciphertext.as_slice());
        pub_key.extend_from_slice(&classical.pub_key);
        let mut secret = Vec::with_capacity(64);
        secret.extend_from_slice(&pq_secret);
        secret.extend_from_slice(classical.secret.secret_bytes());
        Ok(CompletedKeyExchange {
            group: NamedGroup::X25519MLKEM768,
            pub_key,
            secret: SharedSecret::from(secret),
        })
    }

    fn name(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

struct ActiveHybrid {
    classical: Box<dyn ActiveKeyExchange>,
    pair: Box<libcrux_ml_kem::mlkem768::MlKem768KeyPair>,
    pub_key: Vec<u8>,
}

impl ActiveKeyExchange for ActiveHybrid {
    fn complete(self: Box<Self>, server_share: &[u8]) -> Result<SharedSecret, Error> {
        if server_share.len() != MLKEM_CIPHERTEXT_LEN + X25519_LEN {
            return Err(invalid_share());
        }
        let (pq_share, classical_share) = server_share.split_at(MLKEM_CIPHERTEXT_LEN);
        let ciphertext = libcrux_ml_kem::mlkem768::MlKem768Ciphertext::try_from(pq_share)
            .map_err(|_| invalid_share())?;
        let pq_secret = libcrux_ml_kem::mlkem768::decapsulate(self.pair.private_key(), &ciphertext);
        let classical_secret = self.classical.complete(classical_share)?;
        let mut secret = Vec::with_capacity(64);
        secret.extend_from_slice(&pq_secret);
        secret.extend_from_slice(classical_secret.secret_bytes());
        Ok(SharedSecret::from(secret))
    }

    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        Some((self.classical.group(), self.classical.pub_key()))
    }

    fn complete_hybrid_component(
        self: Box<Self>,
        peer_pub_key: &[u8],
    ) -> Result<SharedSecret, Error> {
        self.classical.complete(peer_pub_key)
    }

    fn pub_key(&self) -> &[u8] {
        &self.pub_key
    }

    fn group(&self) -> NamedGroup {
        NamedGroup::X25519MLKEM768
    }
}

// 시험: 저장소 tests/pq_tls_handshake.rs (실제 libp2p TLS 핸드셰이크로 협상·하위 호환 확인)
