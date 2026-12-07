//! 양자내성 서명(NIST FIPS 204 ML-DSA)과 PQ 주소 형식.
//!
//! - 주소: `ieum1` + bech32m(버전 1바이트 + SHA3-256(도메인‖버전‖공개키) 32바이트)
//! - 서명 문자열: hex(공개키 ‖ 서명). 주소만으로 검증할 수 있도록 공개키를 함께 싣는다.
//! - 개인키는 32바이트 seed만 저장하고 FIPS 204 KeyGen으로 매번 재생성한다.

use rand_core::{OsRng, RngCore};
use sha3::{Digest, Sha3_256};

pub const PQ_ADDRESS_HRP: &str = "ieum";
/// FIPS 204 서명 context. 지갑 등 외부 구현도 같은 값을 써야 한다.
pub const PQ_SIGNING_CONTEXT: &[u8] = b"ieum-v1";
const ADDRESS_DOMAIN: &[u8] = b"IEUM-PQ-ADDR-V1";

/// 이 버전부터 `ieum1` ML-DSA 계정 거래를 블록에 넣을 수 있다.
pub const PQ_PROTOCOL_VERSION: u32 = 9;
/// 이 버전부터 secp256k1(0x·MetaMask)·Ed25519로 서명한 사용자 거래를 거부한다.
pub const LEGACY_SIGNATURE_SUNSET_PROTOCOL_VERSION: u32 = 10;
/// 이 버전부터 ieum1 계정이 계약을 배포·호출하고(`PqEvm`), 옛 서명의 EVM 거래는
/// 계약 배포와 코드가 있는 주소 호출만 받는다(calldata를 붙인 0x→0x 송금 차단).
pub const PQ_EVM_PROTOCOL_VERSION: u32 = 11;
/// 이 버전부터 옛 서명(0x)의 EVM 거래를 모두 거부합니다. 0x 계정은 ieum1으로 옮기는 송금만 남습니다.
pub const LEGACY_EVM_END_PROTOCOL_VERSION: u32 = crate::fee_market::FEE_MARKET_PROTOCOL_VERSION;
const EVM_ALIAS_DOMAIN: &[u8] = b"IEUM-PQ-EVM-V1";

/// 보내는 주소·받는 주소·거래 동작 중 하나라도 PQ 주소를 쓰는지.
pub fn transaction_uses_pq(tx: &crate::model::Transaction) -> bool {
    tx.from.starts_with("ieum1")
        || tx.to.starts_with("ieum1")
        || serde_json::to_string(&tx.action)
            .map(|action| action.contains("ieum1"))
            .unwrap_or(false)
}

/// 프로토콜 버전에 따라 거래의 서명 방식을 허용하는지 확인한다.
pub fn check_transaction_protocol(
    tx: &crate::model::Transaction,
    protocol: u32,
) -> Result<(), String> {
    if protocol < PQ_PROTOCOL_VERSION && transaction_uses_pq(tx) {
        return Err(format!(
            "양자내성(ieum1) 계정 거래는 프로토콜 v{PQ_PROTOCOL_VERSION} 활성화 높이 이전에 사용할 수 없습니다."
        ));
    }
    if let crate::model::TransactionAction::PqEvm { .. } = &tx.action {
        if protocol < PQ_EVM_PROTOCOL_VERSION {
            return Err(format!(
                "ieum1 계정의 계약 호출은 프로토콜 v{PQ_EVM_PROTOCOL_VERSION} 활성화 높이 이전에 사용할 수 없습니다."
            ));
        }
        if !tx.from.starts_with("ieum1") {
            return Err("PqEvm 거래는 ieum1 계정만 보낼 수 있습니다.".into());
        }
    }
    if protocol >= LEGACY_EVM_END_PROTOCOL_VERSION
        && !tx.from.starts_with("ieum1")
        && matches!(tx.action, crate::model::TransactionAction::Evm)
    {
        return Err(format!(
            "프로토콜 v{LEGACY_EVM_END_PROTOCOL_VERSION}부터 옛 서명(0x) 계약 호출은 받지 않습니다. 0x 잔액을 ieum1으로 옮긴 뒤 ieum1 계정으로 계약을 쓰세요."
        ));
    }
    if protocol >= LEGACY_SIGNATURE_SUNSET_PROTOCOL_VERSION
        && !tx.from.starts_with("ieum1")
        && !legacy_transaction_allowed_after_sunset(tx)
    {
        return Err(format!(
            "프로토콜 v{LEGACY_SIGNATURE_SUNSET_PROTOCOL_VERSION}부터 secp256k1·Ed25519 서명 거래는 ieum1 주소로 옮기는 송금과 EVM 계약 호출만 받습니다. ieum1 계정으로 옮기세요."
        ));
    }
    Ok(())
}

/// 블록 검증·제안·RPC 제출에서 쓰는 전체 검사입니다. 현재 계약 코드가 필요한 규칙을 더합니다.
/// v11부터 옛 서명의 EVM 거래는 계약 배포이거나, 코드가 이미 있는 주소를 부를 때만 받습니다.
/// (같은 블록에서 막 배포한 계약을 옛 서명으로 바로 부르는 거래는 다음 블록으로 미뤄집니다.)
pub fn check_transaction_protocol_with_state(
    tx: &crate::model::Transaction,
    protocol: u32,
    evm: &crate::evm::EvmState,
) -> Result<(), String> {
    check_transaction_protocol(tx, protocol)?;
    if protocol >= LEGACY_EVM_END_PROTOCOL_VERSION
        && !tx.from.starts_with("ieum1")
        && crate::evm::is_evm_transaction(tx, evm)
    {
        return Err(format!(
            "프로토콜 v{LEGACY_EVM_END_PROTOCOL_VERSION}부터 옛 서명(0x) 거래로 계약을 부를 수 없습니다."
        ));
    }
    if protocol >= PQ_EVM_PROTOCOL_VERSION
        && !tx.from.starts_with("ieum1")
        && matches!(tx.action, crate::model::TransactionAction::Evm)
        && !tx.to.is_empty()
        && evm.code_of(&tx.to).is_none()
    {
        return Err(format!(
            "프로토콜 v{PQ_EVM_PROTOCOL_VERSION}부터 옛 서명(0x) 거래의 calldata는 계약 주소로만 보낼 수 있습니다. ieum1 계정으로 옮기세요."
        ));
    }
    Ok(())
}

/// ieum1 계정이 EVM 안에서 쓰는 20바이트 주소(msg.sender)입니다.
/// keccak256("IEUM-PQ-EVM-V1" ‖ 주소 버전 ‖ 주소 해시 32바이트)의 뒤 20바이트입니다.
/// 이 주소에 대응하는 secp256k1 개인키는 없으므로 ieum1 키로만 움직일 수 있습니다.
pub fn pq_evm_address(address: &str) -> Result<String, String> {
    use sha3::Keccak256;
    let (scheme, hash) = decode_pq_address(address)?;
    let version = scheme.address_version().ok_or("PQ 주소 버전이 아닙니다.")?;
    let mut hasher = Keccak256::new();
    hasher.update(EVM_ALIAS_DOMAIN);
    hasher.update([version]);
    hasher.update(hash);
    let digest = hasher.finalize();
    Ok(format!("0x{}", hex::encode(&digest[12..])))
}

/// v10 일몰 뒤 옛 서명(0x·Ed25519)으로 허용하는 거래입니다.
/// - ieum1 주소로 옮기는 일반 송금: 잔액·노드 보상·옛 검증자 수수료를 꺼낼 탈출 경로
/// - EVM 계약 호출·배포: ieum1 계정의 EVM 호출이 생길 때까지 이름·상품권·안전거래 등 계약 기능 유지
pub fn legacy_transaction_allowed_after_sunset(tx: &crate::model::Transaction) -> bool {
    match &tx.action {
        crate::model::TransactionAction::Transfer => tx.to.starts_with("ieum1"),
        crate::model::TransactionAction::Evm => true,
        _ => false,
    }
}

/// 계정 소유 증명 서명 검증: `ieum1`은 ML-DSA, `0x`는 secp256k1.
pub fn verify_owner_signature(
    address: &str,
    message: &[u8],
    signature: &str,
) -> Result<(), String> {
    if address.starts_with("ieum1") {
        verify_pq(address, message, signature)
    } else {
        crate::account::verify_account_signature(address, message, signature)
    }
}

/// 노드 보상 주소로 허용하는 형식: 소문자 `0x`+40hex 또는 `ieum1` PQ 주소.
pub fn is_reward_address(address: &str) -> bool {
    is_pq_address(address)
        || (address.len() == 42
            && address.starts_with("0x")
            && address[2..]
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SigScheme {
    Ed25519,
    Secp256k1,
    MlDsa44,
    MlDsa65,
}

impl SigScheme {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
            Self::Secp256k1 => "secp256k1",
            Self::MlDsa44 => "ml-dsa-44",
            Self::MlDsa65 => "ml-dsa-65",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "ed25519" => Ok(Self::Ed25519),
            "secp256k1" => Ok(Self::Secp256k1),
            "ml-dsa-44" | "mldsa44" => Ok(Self::MlDsa44),
            "ml-dsa-65" | "mldsa65" => Ok(Self::MlDsa65),
            other => Err(format!("지원하지 않는 서명 방식입니다: {other}")),
        }
    }

    pub fn is_post_quantum(self) -> bool {
        matches!(self, Self::MlDsa44 | Self::MlDsa65)
    }

    fn address_version(self) -> Option<u8> {
        match self {
            Self::MlDsa44 => Some(1),
            Self::MlDsa65 => Some(2),
            _ => None,
        }
    }

    fn from_address_version(version: u8) -> Option<Self> {
        match version {
            1 => Some(Self::MlDsa44),
            2 => Some(Self::MlDsa65),
            _ => None,
        }
    }

    /// (공개키, 서명) 바이트 길이.
    pub fn sizes(self) -> (usize, usize) {
        match self {
            Self::Ed25519 => (32, 64),
            Self::Secp256k1 => (65, 64),
            Self::MlDsa44 => (1312, 2420),
            Self::MlDsa65 => (1952, 3309),
        }
    }
}

/// 문자열 형식만으로 주소/검증자 ID의 서명 방식을 판별한다.
pub fn scheme_of(id: &str) -> Option<SigScheme> {
    if is_pq_address(id) {
        return pq_address_scheme(id).ok();
    }
    if id.len() == 42
        && id.starts_with("0x")
        && id[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Some(SigScheme::Secp256k1);
    }
    if id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Some(SigScheme::Ed25519);
    }
    None
}

/// 원장에서 송금 주체가 될 수 있는 주소인지 확인한다.
pub fn is_ledger_address(id: &str) -> bool {
    scheme_of(id).is_some()
}

/// 검증자 ID로 허용하는 형식(Ed25519 32바이트 hex 또는 ML-DSA-65 PQ 주소).
pub fn is_validator_id(id: &str) -> bool {
    matches!(scheme_of(id), Some(SigScheme::Ed25519 | SigScheme::MlDsa65))
}

pub fn is_pq_address(value: &str) -> bool {
    value.starts_with("ieum1") && decode_pq_address(value).is_ok()
}

pub fn pq_address_scheme(address: &str) -> Result<SigScheme, String> {
    Ok(decode_pq_address(address)?.0)
}

/// 검증자 ID 등을 EVM용 20바이트로 줄일 때 쓰는 원본 바이트.
pub fn id_bytes(id: &str) -> Option<Vec<u8>> {
    if is_pq_address(id) {
        return decode_pq_address(id).ok().map(|(_, hash)| hash.to_vec());
    }
    hex::decode(id.trim_start_matches("0x")).ok()
}

pub fn pq_address(scheme: SigScheme, public_key: &[u8]) -> Result<String, String> {
    let version = scheme
        .address_version()
        .ok_or("PQ 주소는 ML-DSA 공개키로만 만들 수 있습니다.")?;
    if public_key.len() != scheme.sizes().0 {
        return Err("ML-DSA 공개키 길이가 잘못되었습니다.".into());
    }
    let hash = address_hash(version, public_key);
    let mut payload = Vec::with_capacity(33);
    payload.push(version);
    payload.extend_from_slice(&hash);
    Ok(bech32m::encode(PQ_ADDRESS_HRP, &payload))
}

fn address_hash(version: u8, public_key: &[u8]) -> [u8; 32] {
    let mut hasher = Sha3_256::new();
    hasher.update(ADDRESS_DOMAIN);
    hasher.update([version]);
    hasher.update(public_key);
    hasher.finalize().into()
}

fn decode_pq_address(address: &str) -> Result<(SigScheme, [u8; 32]), String> {
    let (hrp, payload) = bech32m::decode(address)?;
    if hrp != PQ_ADDRESS_HRP || payload.len() != 33 {
        return Err("IEUM PQ 주소 형식이 아닙니다.".into());
    }
    let scheme =
        SigScheme::from_address_version(payload[0]).ok_or("알 수 없는 PQ 주소 버전입니다.")?;
    let hash = payload[1..]
        .try_into()
        .map_err(|_| "PQ 주소 해시 길이가 잘못되었습니다.")?;
    Ok((scheme, hash))
}

/// ML-DSA 개인키. seed 32바이트에서 결정적으로 키쌍을 만든다.
pub struct PqKey {
    scheme: SigScheme,
    seed: [u8; 32],
    public_key: Vec<u8>,
    inner: PqInner,
}

enum PqInner {
    MlDsa44(Box<libcrux_ml_dsa::ml_dsa_44::MLDSA44KeyPair>),
    MlDsa65(Box<libcrux_ml_dsa::ml_dsa_65::MLDSA65KeyPair>),
}

impl std::fmt::Debug for PqKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PqKey")
            .field("scheme", &self.scheme)
            .field("address", &self.address())
            .finish_non_exhaustive()
    }
}

impl PqKey {
    pub fn generate(scheme: SigScheme) -> Result<Self, String> {
        let mut seed = [0u8; 32];
        OsRng.fill_bytes(&mut seed);
        Self::from_seed(scheme, seed)
    }

    pub fn from_seed(scheme: SigScheme, seed: [u8; 32]) -> Result<Self, String> {
        let (public_key, inner) = match scheme {
            SigScheme::MlDsa44 => {
                let pair = libcrux_ml_dsa::ml_dsa_44::generate_key_pair(seed);
                (
                    pair.verification_key.as_ref().to_vec(),
                    PqInner::MlDsa44(Box::new(pair)),
                )
            }
            SigScheme::MlDsa65 => {
                let pair = libcrux_ml_dsa::ml_dsa_65::generate_key_pair(seed);
                (
                    pair.verification_key.as_ref().to_vec(),
                    PqInner::MlDsa65(Box::new(pair)),
                )
            }
            _ => return Err("PqKey는 ML-DSA 방식만 지원합니다.".into()),
        };
        Ok(Self {
            scheme,
            seed,
            public_key,
            inner,
        })
    }

    pub fn scheme(&self) -> SigScheme {
        self.scheme
    }

    pub fn seed(&self) -> [u8; 32] {
        self.seed
    }

    pub fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    pub fn address(&self) -> String {
        pq_address(self.scheme, &self.public_key).expect("생성된 ML-DSA 공개키 길이는 항상 올바름")
    }

    /// hex(공개키 ‖ 서명)을 돌려준다. 서명마다 새 난수를 쓰는 hedged 방식이다.
    pub fn sign_hex(&self, message: &[u8]) -> String {
        let mut randomness = [0u8; 32];
        OsRng.fill_bytes(&mut randomness);
        let signature = match &self.inner {
            PqInner::MlDsa44(pair) => libcrux_ml_dsa::ml_dsa_44::sign(
                &pair.signing_key,
                message,
                PQ_SIGNING_CONTEXT,
                randomness,
            )
            .map(|signature| signature.as_ref().to_vec()),
            PqInner::MlDsa65(pair) => libcrux_ml_dsa::ml_dsa_65::sign(
                &pair.signing_key,
                message,
                PQ_SIGNING_CONTEXT,
                randomness,
            )
            .map(|signature| signature.as_ref().to_vec()),
        }
        .expect("ML-DSA 서명은 고정 길이 context에서 실패하지 않음");
        let mut encoded = Vec::with_capacity(self.public_key.len() + signature.len());
        encoded.extend_from_slice(&self.public_key);
        encoded.extend_from_slice(&signature);
        hex::encode(encoded)
    }
}

/// PQ 주소와 hex(공개키‖서명)으로 서명을 검증한다.
pub fn verify_pq(address: &str, message: &[u8], encoded_signature: &str) -> Result<(), String> {
    let (scheme, expected_hash) = decode_pq_address(address)?;
    let (public_key_size, signature_size) = scheme.sizes();
    let bytes = hex::decode(encoded_signature).map_err(|_| "서명이 hex 문자열이 아닙니다.")?;
    if bytes.len() != public_key_size + signature_size {
        return Err(format!(
            "{} 서명은 공개키 {public_key_size}바이트와 서명 {signature_size}바이트여야 합니다.",
            scheme.name()
        ));
    }
    let (public_key, signature) = bytes.split_at(public_key_size);
    let version = scheme.address_version().unwrap_or_default();
    if address_hash(version, public_key) != expected_hash {
        return Err("서명 공개키에서 계산한 PQ 주소가 보내는 주소와 다릅니다.".into());
    }
    let result = match scheme {
        SigScheme::MlDsa44 => {
            let key = libcrux_ml_dsa::ml_dsa_44::MLDSA44VerificationKey::new(
                public_key.try_into().map_err(|_| "공개키 길이 오류")?,
            );
            let signature = libcrux_ml_dsa::ml_dsa_44::MLDSA44Signature::new(
                signature.try_into().map_err(|_| "서명 길이 오류")?,
            );
            libcrux_ml_dsa::ml_dsa_44::verify(&key, message, PQ_SIGNING_CONTEXT, &signature)
        }
        SigScheme::MlDsa65 => {
            let key = libcrux_ml_dsa::ml_dsa_65::MLDSA65VerificationKey::new(
                public_key.try_into().map_err(|_| "공개키 길이 오류")?,
            );
            let signature = libcrux_ml_dsa::ml_dsa_65::MLDSA65Signature::new(
                signature.try_into().map_err(|_| "서명 길이 오류")?,
            );
            libcrux_ml_dsa::ml_dsa_65::verify(&key, message, PQ_SIGNING_CONTEXT, &signature)
        }
        _ => return Err("PQ 주소가 아닙니다.".into()),
    };
    result.map_err(|_| "전자서명이 일치하지 않습니다.".into())
}

/// PQ 키 파일 한 줄 형식: `ml-dsa-65:<seed hex 64자리>`.
pub fn encode_key_line(key: &PqKey) -> String {
    format!("{}:{}", key.scheme().name(), hex::encode(key.seed()))
}

pub fn parse_key_line(value: &str) -> Option<Result<PqKey, String>> {
    let (scheme, seed) = value.trim().split_once(':')?;
    let scheme = match SigScheme::parse(scheme) {
        Ok(scheme) if scheme.is_post_quantum() => scheme,
        Ok(_) => return Some(Err("키 파일의 서명 방식은 ML-DSA여야 합니다.".into())),
        Err(error) => return Some(Err(error)),
    };
    let seed: Result<[u8; 32], String> = hex::decode(seed.trim())
        .map_err(|_| "PQ 키 seed는 hex여야 합니다.".to_string())
        .and_then(|bytes| {
            bytes
                .try_into()
                .map_err(|_| "PQ 키 seed는 정확히 32바이트여야 합니다.".to_string())
        });
    Some(seed.and_then(|seed| PqKey::from_seed(scheme, seed)))
}

/// BIP-350 bech32m (소문자 전용, 길이 90자 제한 없음 — 주소는 64자).
mod bech32m {
    const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    const CONST: u32 = 0x2bc8_30a3;

    fn polymod(values: &[u8]) -> u32 {
        const GEN: [u32; 5] = [
            0x3b6a_57b2,
            0x2650_8e6d,
            0x1ea1_19fa,
            0x3d42_33dd,
            0x2a14_62b3,
        ];
        let mut checksum = 1u32;
        for value in values {
            let top = checksum >> 25;
            checksum = ((checksum & 0x01ff_ffff) << 5) ^ u32::from(*value);
            for (index, generator) in GEN.iter().enumerate() {
                if (top >> index) & 1 == 1 {
                    checksum ^= generator;
                }
            }
        }
        checksum
    }

    fn hrp_expand(hrp: &str) -> Vec<u8> {
        let mut values: Vec<u8> = hrp.bytes().map(|byte| byte >> 5).collect();
        values.push(0);
        values.extend(hrp.bytes().map(|byte| byte & 31));
        values
    }

    fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
        let mut accumulator = 0u32;
        let mut bits = 0u32;
        let max = (1u32 << to) - 1;
        let mut output = Vec::new();
        for value in data {
            let value = u32::from(*value);
            if value >> from != 0 {
                return None;
            }
            accumulator = (accumulator << from) | value;
            bits += from;
            while bits >= to {
                bits -= to;
                output.push(((accumulator >> bits) & max) as u8);
            }
        }
        if pad {
            if bits > 0 {
                output.push(((accumulator << (to - bits)) & max) as u8);
            }
        } else if bits >= from || ((accumulator << (to - bits)) & max) != 0 {
            return None;
        }
        Some(output)
    }

    pub fn encode(hrp: &str, payload: &[u8]) -> String {
        let data = convert_bits(payload, 8, 5, true).unwrap_or_default();
        let mut values = hrp_expand(hrp);
        values.extend_from_slice(&data);
        values.extend_from_slice(&[0; 6]);
        let checksum = polymod(&values) ^ CONST;
        let mut output = String::with_capacity(hrp.len() + 1 + data.len() + 6);
        output.push_str(hrp);
        output.push('1');
        for value in &data {
            output.push(CHARSET[*value as usize] as char);
        }
        for index in 0..6 {
            output.push(CHARSET[((checksum >> (5 * (5 - index))) & 31) as usize] as char);
        }
        output
    }

    /// 5비트 데이터(체크섬 제외)를 돌려준다.
    pub(super) fn decode_raw(value: &str) -> Result<(String, Vec<u8>), String> {
        if value.bytes().any(|byte| !(33..=126).contains(&byte))
            || value.bytes().any(|byte| byte.is_ascii_uppercase())
        {
            return Err("bech32m 주소는 소문자 ASCII여야 합니다.".into());
        }
        let separator = value.rfind('1').ok_or("bech32m 구분자가 없습니다.")?;
        if separator == 0 || separator + 7 > value.len() {
            return Err("bech32m 길이가 잘못되었습니다.".into());
        }
        let hrp = &value[..separator];
        let mut data = Vec::with_capacity(value.len() - separator - 1);
        for byte in value[separator + 1..].bytes() {
            let position = CHARSET
                .iter()
                .position(|candidate| *candidate == byte)
                .ok_or("bech32m 문자가 잘못되었습니다.")?;
            data.push(position as u8);
        }
        let mut values = hrp_expand(hrp);
        values.extend_from_slice(&data);
        if polymod(&values) != CONST {
            return Err("bech32m 체크섬이 맞지 않습니다.".into());
        }
        data.truncate(data.len() - 6);
        Ok((hrp.to_string(), data))
    }

    pub fn decode(value: &str) -> Result<(String, Vec<u8>), String> {
        let (hrp, data) = decode_raw(value)?;
        let payload = convert_bits(&data, 5, 8, false).ok_or("bech32m 패딩이 잘못되었습니다.")?;
        Ok((hrp, payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sunset_allows_only_migration_transfers_and_evm_from_legacy_keys() {
        use crate::model::{Transaction, TransactionAction};
        let tx = |to: &str, action: TransactionAction| Transaction {
            from: "0x00000000000000000000000000000000000000bb".into(),
            to: to.into(),
            amount: 1,
            fee: 1,
            nonce: 0,
            action,
            signature: String::new(),
        };
        let pq = "ieum1qxz6nwxygaagc5s0pgn9xzrvmjkmsfcg2dj82n3erlhktw28j3zswm776y6";
        let zero = "0x00000000000000000000000000000000000000aa";
        let v10 = LEGACY_SIGNATURE_SUNSET_PROTOCOL_VERSION;
        assert!(check_transaction_protocol(&tx(pq, TransactionAction::Transfer), v10).is_ok());
        assert!(check_transaction_protocol(&tx(zero, TransactionAction::Evm), v10).is_ok());
        assert!(check_transaction_protocol(&tx(zero, TransactionAction::Transfer), v10).is_err());
        assert!(
            check_transaction_protocol(&tx(zero, TransactionAction::ClaimUnbonded), v10).is_err()
        );
        assert!(check_transaction_protocol(&tx(zero, TransactionAction::Transfer), 9).is_ok());
        let v12 = LEGACY_EVM_END_PROTOCOL_VERSION;
        assert!(check_transaction_protocol(&tx(zero, TransactionAction::Evm), v12).is_err());
        assert!(check_transaction_protocol(&tx(zero, TransactionAction::Evm), v12 - 1).is_ok());
        assert!(check_transaction_protocol(&tx(pq, TransactionAction::Transfer), v12).is_ok());
    }

    #[test]
    fn v11_pq_evm_and_legacy_calldata_rules() {
        use crate::model::{Transaction, TransactionAction};
        let pq = "ieum1qxz6nwxygaagc5s0pgn9xzrvmjkmsfcg2dj82n3erlhktw28j3zswm776y6";
        let contract = "0x00000000000000000000000000000000000000cc";
        let eoa = "0x00000000000000000000000000000000000000aa";
        let tx = |from: &str, to: &str, action: TransactionAction| Transaction {
            from: from.into(),
            to: to.into(),
            amount: 0,
            fee: 1,
            nonce: 0,
            action,
            signature: String::new(),
        };
        let call = || TransactionAction::PqEvm {
            data: "00".into(),
            gas_limit: 1,
            gas_price: 1,
        };
        let mut evm = crate::evm::EvmState::default();
        evm.code.insert(contract.into(), "00".into());
        let legacy = "0x00000000000000000000000000000000000000bb";
        let v11 = PQ_EVM_PROTOCOL_VERSION;
        // PqEvm은 v11 이전과 0x 계정에서 거부
        assert!(check_transaction_protocol(&tx(pq, contract, call()), 10).is_err());
        assert!(check_transaction_protocol(&tx(legacy, contract, call()), v11).is_err());
        assert!(
            check_transaction_protocol_with_state(&tx(pq, contract, call()), v11, &evm).is_ok()
        );
        // 옛 서명 EVM: 배포·계약 호출은 허용, 코드 없는 주소로 calldata는 v11부터 거부
        let legacy_evm = |to: &str| tx(legacy, to, TransactionAction::Evm);
        assert!(check_transaction_protocol_with_state(&legacy_evm(contract), v11, &evm).is_ok());
        assert!(check_transaction_protocol_with_state(&legacy_evm(""), v11, &evm).is_ok());
        assert!(check_transaction_protocol_with_state(&legacy_evm(eoa), v11, &evm).is_err());
        assert!(check_transaction_protocol_with_state(&legacy_evm(eoa), 10, &evm).is_ok());
    }

    #[test]
    fn pq_evm_address_is_stable_and_distinct() {
        let key = PqKey::from_seed(SigScheme::MlDsa44, [7; 32]).unwrap();
        let alias = pq_evm_address(&key.address()).unwrap();
        assert_eq!(alias.len(), 42);
        assert!(alias.starts_with("0x"));
        assert_eq!(alias, pq_evm_address(&key.address()).unwrap());
        let other = PqKey::from_seed(SigScheme::MlDsa44, [8; 32]).unwrap();
        assert_ne!(alias, pq_evm_address(&other.address()).unwrap());
        assert!(pq_evm_address("0x00000000000000000000000000000000000000aa").is_err());
    }

    #[test]
    fn bech32m_bip350_vectors_are_valid() {
        for vector in [
            "a1lqfn3a",
            "abcdef1l7aum6echk45nj3s0wdvt2fg8x9yrzpqzd3ryx",
            "split1checkupstagehandshakeupstreamerranterredcaperredlc445v",
            "?1v759aa",
        ] {
            bech32m::decode_raw(vector).unwrap_or_else(|error| panic!("{vector}: {error}"));
        }
        // bech32(BIP-173) 체크섬은 bech32m으로 통과하면 안 된다.
        assert!(bech32m::decode_raw("a12uel5l").is_err());
    }

    #[test]
    fn pq_address_round_trip_and_format() {
        for scheme in [SigScheme::MlDsa44, SigScheme::MlDsa65] {
            let key = PqKey::from_seed(scheme, [7u8; 32]).unwrap();
            let address = key.address();
            assert!(address.starts_with("ieum1"));
            assert_eq!(address.len(), 64);
            assert_eq!(scheme_of(&address), Some(scheme));
            assert_eq!(key.public_key().len(), scheme.sizes().0);
            // 같은 seed는 같은 주소를 만든다.
            assert_eq!(
                PqKey::from_seed(scheme, [7u8; 32]).unwrap().address(),
                address
            );
        }
        let a44 = PqKey::from_seed(SigScheme::MlDsa44, [1u8; 32])
            .unwrap()
            .address();
        let a65 = PqKey::from_seed(SigScheme::MlDsa65, [1u8; 32])
            .unwrap()
            .address();
        assert_ne!(a44, a65);
        assert!(is_validator_id(&a65));
        assert!(!is_validator_id(&a44));
    }

    #[test]
    fn existing_formats_are_classified() {
        let ed = crate::Wallet::from_seed([1u8; 32]).address();
        assert_eq!(scheme_of(&ed), Some(SigScheme::Ed25519));
        assert!(is_validator_id(&ed));
        let secp = crate::AccountWallet::from_private_key_hex(&"11".repeat(32))
            .unwrap()
            .address();
        assert_eq!(scheme_of(&secp), Some(SigScheme::Secp256k1));
        assert_eq!(scheme_of("ieum1invalid"), None);
        assert_eq!(scheme_of("IEUM1QQQQ"), None);
    }

    #[test]
    fn sign_and_verify_both_levels() {
        for scheme in [SigScheme::MlDsa44, SigScheme::MlDsa65] {
            let key = PqKey::from_seed(scheme, [3u8; 32]).unwrap();
            let message = b"dummy-message-for-test";
            let signature = key.sign_hex(message);
            let (pk, sig) = scheme.sizes();
            assert_eq!(signature.len(), (pk + sig) * 2);
            verify_pq(&key.address(), message, &signature).unwrap();
            assert!(verify_pq(&key.address(), b"other", &signature).is_err());
        }
    }

    #[test]
    fn rejects_tampered_truncated_and_foreign_key_signatures() {
        let key = PqKey::from_seed(SigScheme::MlDsa44, [4u8; 32]).unwrap();
        let other = PqKey::from_seed(SigScheme::MlDsa44, [5u8; 32]).unwrap();
        let message = b"dummy";
        let signature = key.sign_hex(message);

        let mut tampered = hex::decode(&signature).unwrap();
        let last = tampered.len() - 1;
        tampered[last] ^= 1;
        assert!(verify_pq(&key.address(), message, &hex::encode(&tampered)).is_err());

        assert!(verify_pq(&key.address(), message, &signature[..signature.len() - 2]).is_err());
        // 다른 키의 정상 서명은 주소 해시 불일치로 거부된다.
        assert!(verify_pq(&key.address(), message, &other.sign_hex(message)).is_err());
        // 서명 방식이 다른 주소로 검증하면 길이에서 거부된다.
        let key65 = PqKey::from_seed(SigScheme::MlDsa65, [4u8; 32]).unwrap();
        assert!(verify_pq(&key65.address(), message, &signature).is_err());
    }

    #[test]
    fn rejects_mutated_address_checksum() {
        let address = PqKey::from_seed(SigScheme::MlDsa44, [9u8; 32])
            .unwrap()
            .address();
        let mut chars: Vec<char> = address.chars().collect();
        let index = chars.len() - 10;
        chars[index] = if chars[index] == 'q' { 'p' } else { 'q' };
        let mutated: String = chars.into_iter().collect();
        assert!(!is_pq_address(&mutated));
    }

    #[test]
    fn key_line_round_trip() {
        let key = PqKey::from_seed(SigScheme::MlDsa65, [2u8; 32]).unwrap();
        let line = encode_key_line(&key);
        assert!(line.starts_with("ml-dsa-65:"));
        let parsed = parse_key_line(&line).unwrap().unwrap();
        assert_eq!(parsed.address(), key.address());
        assert!(parse_key_line(&"ab".repeat(32)).is_none());
        assert!(parse_key_line("ed25519:00").unwrap().is_err());
    }
}
