use crate::model::{Transaction, TransactionAction};
use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
use sha3::{Digest, Keccak256};

/// EIP-155 legacy(9개 RLP 필드) 거래를 검증해 IEUM 거래로 변환합니다.
/// 계약 배포·호출은 `TransactionAction::Evm`이 되며, 활성 높이 검사는 RPC와 합의가 합니다.
pub fn decode_legacy(raw_hex: &str, expected_chain_id: u64) -> Result<Transaction, String> {
    let raw = hex::decode(raw_hex.trim_start_matches("0x"))
        .map_err(|_| "raw transaction이 올바른 hex가 아닙니다.")?;
    let fields = decode_list(&raw)?;
    if fields.len() != 9 {
        return Err("v0.0.4는 EIP-155 legacy RLP 거래만 지원합니다.".into());
    }
    let nonce = value_u64(fields[0], "nonce")?;
    let gas_price = value_u64(fields[1], "gasPrice")?;
    let gas_limit = value_u64(fields[2], "gasLimit")?;
    let to = fields[3];
    if !to.is_empty() && to.len() != 20 {
        return Err("수신 주소는 20바이트이거나, 계약 배포라면 비어 있어야 합니다.".into());
    }
    let amount = value_u128(fields[4], "value")?;
    let action = decode_action(to, fields[5])?;
    let v = value_u64(fields[6], "v")?;
    if v < 35 {
        return Err("EIP-155 체인 ID가 없는 거래는 재생 공격 방지를 위해 거부합니다.".into());
    }
    let chain_id = (v - 35) / 2;
    if chain_id != expected_chain_id {
        return Err(format!(
            "체인 ID 불일치: 기대 {expected_chain_id}, 입력 {chain_id}"
        ));
    }
    let recovery_id =
        RecoveryId::from_byte(((v - 35) % 2) as u8).ok_or("복구 ID가 올바르지 않습니다.")?;
    let r = padded_scalar(fields[7], "r")?;
    let s = padded_scalar(fields[8], "s")?;
    let signature = Signature::from_scalars(r, s).map_err(|_| "ECDSA r/s가 잘못되었습니다.")?;

    let signing = encode_list(&[
        encode_u64(nonce),
        encode_u64(gas_price),
        encode_u64(gas_limit),
        encode_bytes(to),
        encode_u128(amount),
        encode_bytes(fields[5]),
        encode_u64(chain_id),
        encode_bytes(&[]),
        encode_bytes(&[]),
    ]);
    let digest = Keccak256::digest(signing);
    let key = VerifyingKey::recover_from_prehash(&digest, &signature, recovery_id)
        .map_err(|_| "raw transaction 서명에서 공개키를 복구하지 못했습니다.")?;
    let point = key.to_encoded_point(false);
    let address_hash = Keccak256::digest(&point.as_bytes()[1..]);
    let from = format!("0x{}", hex::encode(&address_hash[12..]));
    let fee = u128::from(gas_price)
        .checked_mul(u128::from(gas_limit))
        .ok_or("gasPrice와 gasLimit의 곱이 u128 범위를 넘습니다.")?;
    Ok(Transaction {
        from,
        to: if to.is_empty() {
            String::new()
        } else {
            format!("0x{}", hex::encode(to))
        },
        amount,
        fee,
        nonce,
        action,
        signature: format!("ethraw:{}", hex::encode(raw)),
    })
}

fn decode_action(to: &[u8], data: &[u8]) -> Result<TransactionAction, String> {
    if to.is_empty() {
        if data.is_empty() {
            return Err("계약 배포 거래에 바이트코드가 없습니다.".into());
        }
        return Ok(TransactionAction::Evm);
    }
    if data.is_empty() {
        return Ok(TransactionAction::Transfer);
    }
    if format!("0x{}", hex::encode(to)) != crate::staking::STAKING_SYSTEM_ADDRESS {
        // 스테이킹 시스템 주소가 아닌 곳의 calldata는 계약 호출입니다(프로토콜 v4부터 허용).
        return Ok(TransactionAction::Evm);
    }
    let text = std::str::from_utf8(data).map_err(|_| "스테이킹 calldata는 UTF-8이어야 합니다.")?;
    if text == "claim" {
        return Ok(TransactionAction::ClaimUnbonded);
    }
    if let Some(v) = text.strip_prefix("delegate:") {
        crate::staking::validate_validator(v)?;
        return Ok(TransactionAction::Delegate {
            validator: v.into(),
        });
    }
    if let Some(v) = text.strip_prefix("undelegate:") {
        crate::staking::validate_validator(v)?;
        return Ok(TransactionAction::Undelegate {
            validator: v.into(),
        });
    }
    if let Some(v) = text.strip_prefix("accrue:") {
        let valid = v.len() == 42
            && v.starts_with("0x")
            && v[2..].bytes().all(|byte| byte.is_ascii_hexdigit());
        if !valid {
            return Err("적립 받을 주소가 올바르지 않습니다.".into());
        }
        return Ok(TransactionAction::GrantAccrual {
            recipient: v.to_ascii_lowercase(),
        });
    }
    if let Some(action) = decode_storage(text)? {
        return Ok(action);
    }
    Err("지원하지 않는 스테이킹 calldata입니다.".into())
}

/// 파일 저장 calldata(프로토콜 v8)입니다. 활성화 여부는 RPC와 블록 검증에서 따로 막습니다.
fn decode_storage(text: &str) -> Result<Option<TransactionAction>, String> {
    use crate::storage_market::{validate_address, validate_group};
    let number = |v: &str| {
        v.parse::<u64>()
            .map_err(|_| "저장 calldata 숫자가 올바르지 않습니다.".to_string())
    };
    if text == "storage-exit" {
        return Ok(Some(TransactionAction::StorageExit));
    }
    if let Some(rest) = text.strip_prefix("storage-register:") {
        let (capacity, group) = rest
            .split_once(':')
            .ok_or("storage-register:<GiB>:<group> 형식이어야 합니다.")?;
        validate_group(group)?;
        return Ok(Some(TransactionAction::StorageRegister {
            capacity_gib: number(capacity)?,
            network_group: group.into(),
        }));
    }
    if let Some(rest) = text.strip_prefix("storage-deal:") {
        let parts: Vec<_> = rest.split(':').collect();
        let [root, size, days, replicas] = parts[..] else {
            return Err("storage-deal:<root>:<bytes>:<days>:<a,b,c> 형식이어야 합니다.".into());
        };
        let replicas: Vec<String> = replicas
            .split(',')
            .map(|r| r.to_ascii_lowercase())
            .collect();
        for replica in &replicas {
            validate_address(replica)?;
        }
        let days = u32::try_from(number(days)?).map_err(|_| "deal 기간이 너무 깁니다.")?;
        return Ok(Some(TransactionAction::StorageDeal {
            merkle_root: root.to_ascii_lowercase(),
            size_bytes: number(size)?,
            days,
            replicas,
        }));
    }
    if let Some(id) = text.strip_prefix("storage-refund:") {
        return Ok(Some(TransactionAction::StorageRefund {
            deal_id: id.to_ascii_lowercase(),
        }));
    }
    Ok(None)
}

pub fn verify_embedded(transaction: &Transaction, expected_chain_id: u64) -> Result<(), String> {
    let raw = transaction
        .signature
        .strip_prefix("ethraw:")
        .ok_or("Ethereum raw transaction 표식이 없습니다.")?;
    let bytes = hex::decode(raw).map_err(|_| "raw transaction이 올바른 hex가 아닙니다.")?;
    let fields = decode_list(&bytes)?;
    if fields.len() != 9 {
        return Err("legacy RLP 거래 필드 수가 9개가 아닙니다.".into());
    }
    let v = value_u64(fields[6], "v")?;
    if v < 35 {
        return Err("EIP-155 체인 ID가 없는 거래입니다.".into());
    }
    let decoded = decode_legacy(raw, expected_chain_id)?;
    if &decoded == transaction {
        Ok(())
    } else {
        Err("raw transaction과 원장 거래 필드가 일치하지 않습니다.".into())
    }
}

/// EVM으로 실행할 거래의 호출 내용입니다. 계약 거래가 아니면 None.
/// 일반 송금(raw)도 받는 주소에 코드가 있으면 EVM으로 실행하므로 Transfer도 내용을 돌려줍니다.
pub fn evm_call(transaction: &Transaction) -> Result<Option<crate::evm::EvmCall>, String> {
    if let TransactionAction::PqEvm {
        data,
        gas_limit,
        gas_price,
    } = &transaction.action
    {
        return pq_evm_call(transaction, data, *gas_limit, *gas_price).map(Some);
    }
    let Some(raw) = transaction.signature.strip_prefix("ethraw:") else {
        if matches!(transaction.action, TransactionAction::Evm) {
            return Err("계약 거래는 Ethereum raw 서명으로만 보낼 수 있습니다.".into());
        }
        return Ok(None);
    };
    if !matches!(
        transaction.action,
        TransactionAction::Evm | TransactionAction::Transfer
    ) {
        return Ok(None);
    }
    let bytes = hex::decode(raw).map_err(|_| "raw transaction이 올바른 hex가 아닙니다.")?;
    let fields = decode_list(&bytes)?;
    if fields.len() != 9 {
        return Err("legacy RLP 거래 필드 수가 9개가 아닙니다.".into());
    }
    let caller = crate::evm::parse_address(&transaction.from)?;
    let to = if fields[3].is_empty() {
        None
    } else {
        Some(revm::primitives::Address::from_slice(fields[3]))
    };
    Ok(Some(crate::evm::EvmCall {
        caller,
        to,
        value: transaction.amount,
        data: fields[5].to_vec(),
        gas_limit: value_u64(fields[2], "gasLimit")?,
        gas_price: u128::from(value_u64(fields[1], "gasPrice")?),
        nonce: transaction.nonce,
    }))
}

/// ieum1 계정의 계약 거래(프로토콜 v11)를 EVM 호출 내용으로 바꿉니다.
/// 호출자(msg.sender)는 [`crate::pq::pq_evm_address`]이고, fee는 gas_limit × gas_price와 같아야 합니다.
fn pq_evm_call(
    transaction: &Transaction,
    data: &str,
    gas_limit: u64,
    gas_price: u64,
) -> Result<crate::evm::EvmCall, String> {
    if !transaction.from.starts_with("ieum1") {
        return Err("PqEvm 거래는 ieum1 계정만 보낼 수 있습니다.".into());
    }
    if data.len() > 2 * MAX_PQ_EVM_DATA_BYTES
        || data.starts_with("0x")
        || data.bytes().any(|byte| byte.is_ascii_uppercase())
    {
        return Err("PqEvm data는 0x 없는 소문자 hex(최대 128KiB)여야 합니다.".into());
    }
    let data = hex::decode(data).map_err(|_| "PqEvm data가 올바른 hex가 아닙니다.")?;
    let to = if transaction.to.is_empty() {
        if data.is_empty() {
            return Err("계약 배포 거래에 바이트코드가 없습니다.".into());
        }
        None
    } else {
        if transaction.to != transaction.to.to_ascii_lowercase() {
            return Err("PqEvm 받는 주소는 소문자 0x 주소여야 합니다.".into());
        }
        Some(crate::evm::parse_address(&transaction.to)?)
    };
    if gas_limit == 0 || gas_limit > crate::evm::BLOCK_GAS_LIMIT {
        return Err("gasLimit은 1 이상, 블록 가스 한도(30,000,000) 이하여야 합니다.".into());
    }
    if u128::from(gas_limit).checked_mul(u128::from(gas_price)) != Some(transaction.fee) {
        return Err("PqEvm 거래의 fee는 gasLimit × gasPrice와 같아야 합니다.".into());
    }
    Ok(crate::evm::EvmCall {
        caller: crate::evm::parse_address(&crate::pq::pq_evm_address(&transaction.from)?)?,
        to,
        value: transaction.amount,
        data,
        gas_limit,
        gas_price: u128::from(gas_price),
        nonce: transaction.nonce,
    })
}

/// ieum1 계약 거래 calldata 최대 크기(계약 배포 한도 24KiB의 여유 있는 상한)입니다.
pub const MAX_PQ_EVM_DATA_BYTES: usize = 128 * 1024;

/// Ethereum 지갑이 계산하는 거래 해시(keccak256(raw))입니다. raw 거래가 아니면 None.
pub fn ethereum_hash(transaction: &Transaction) -> Option<String> {
    let raw = transaction.signature.strip_prefix("ethraw:")?;
    let bytes = hex::decode(raw).ok()?;
    Some(format!("0x{}", hex::encode(Keccak256::digest(bytes))))
}

/// raw legacy 거래의 (v, r, s)를 0x 16진 문자열로 돌려줍니다.
pub fn ethereum_signature_parts(transaction: &Transaction) -> Option<(String, String, String)> {
    let raw = transaction.signature.strip_prefix("ethraw:")?;
    let bytes = hex::decode(raw).ok()?;
    let fields = decode_list(&bytes).ok()?;
    if fields.len() != 9 {
        return None;
    }
    let v = value_u64(fields[6], "v").ok()?;
    let r = padded_scalar(fields[7], "r").ok()?;
    let s = padded_scalar(fields[8], "s").ok()?;
    Some((
        format!("0x{v:x}"),
        format!("0x{}", hex::encode(r)),
        format!("0x{}", hex::encode(s)),
    ))
}

/// Ethereum 조회 응답에서 원본 legacy 거래의 gasPrice/gasLimit을 보존합니다.
///
/// IEUM 자체 서명 거래는 총 수수료만 합의 필드로 가지므로 gas=1,
/// gasPrice=fee로 표현해 두 값의 곱이 실제 차감 수수료와 정확히 일치하게 합니다.
pub fn ethereum_fee_terms(transaction: &Transaction) -> (u128, u128) {
    let Some(raw) = transaction.signature.strip_prefix("ethraw:") else {
        return (transaction.fee, 1);
    };
    let Ok(bytes) = hex::decode(raw) else {
        return (transaction.fee, 1);
    };
    let Ok(fields) = decode_list(&bytes) else {
        return (transaction.fee, 1);
    };
    if fields.len() != 9 {
        return (transaction.fee, 1);
    }
    let (Ok(gas_price), Ok(gas_limit)) = (
        value_u64(fields[1], "gasPrice"),
        value_u64(fields[2], "gasLimit"),
    ) else {
        return (transaction.fee, 1);
    };
    let gas_price = u128::from(gas_price);
    let gas_limit = u128::from(gas_limit);
    if gas_price.checked_mul(gas_limit) == Some(transaction.fee) {
        (gas_price, gas_limit)
    } else {
        (transaction.fee, 1)
    }
}

fn value_u64(value: &[u8], name: &str) -> Result<u64, String> {
    if value.len() > 8 {
        return Err(format!("{name}이 u64 범위를 벗어났습니다."));
    }
    Ok(value
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte)))
}

fn value_u128(value: &[u8], name: &str) -> Result<u128, String> {
    if value.len() > 16 {
        return Err(format!("{name}이 u128 범위를 벗어났습니다."));
    }
    Ok(value
        .iter()
        .fold(0u128, |acc, byte| (acc << 8) | u128::from(*byte)))
}

fn padded_scalar(value: &[u8], name: &str) -> Result<[u8; 32], String> {
    if value.len() > 32 {
        return Err(format!("서명 {name}이 32바이트를 넘습니다."));
    }
    let mut out = [0u8; 32];
    out[32 - value.len()..].copy_from_slice(value);
    Ok(out)
}

fn decode_list(input: &[u8]) -> Result<Vec<&[u8]>, String> {
    let (payload, consumed) = decode_item(input, true)?;
    if consumed != input.len() {
        return Err("RLP 목록 뒤에 불필요한 바이트가 있습니다.".into());
    }
    let mut fields = Vec::new();
    let mut offset = 0;
    while offset < payload.len() {
        let (value, size) = decode_item(&payload[offset..], false)?;
        fields.push(value);
        offset += size;
    }
    Ok(fields)
}

fn decode_item(input: &[u8], require_list: bool) -> Result<(&[u8], usize), String> {
    let prefix = *input.first().ok_or("빈 RLP입니다.")?;
    let (is_list, start, length) = match prefix {
        0x00..=0x7f => (false, 0, 1),
        0x80..=0xb7 => (false, 1, usize::from(prefix - 0x80)),
        0xb8..=0xbf => {
            let width = usize::from(prefix - 0xb7);
            let length = read_length(input, 1, width)?;
            (false, 1 + width, length)
        }
        0xc0..=0xf7 => (true, 1, usize::from(prefix - 0xc0)),
        _ => {
            let width = usize::from(prefix - 0xf7);
            let length = read_length(input, 1, width)?;
            (true, 1 + width, length)
        }
    };
    if require_list != is_list {
        return Err("예상한 RLP 항목 종류와 다릅니다.".into());
    }
    let end = start.checked_add(length).ok_or("RLP 길이가 넘쳤습니다.")?;
    if end > input.len() {
        return Err("RLP 길이가 실제 데이터보다 큽니다.".into());
    }
    Ok((&input[start..end], end))
}

fn read_length(input: &[u8], start: usize, width: usize) -> Result<usize, String> {
    if width == 0 || width > 8 || start + width > input.len() {
        return Err("RLP 길이 필드가 잘못되었습니다.".into());
    }
    Ok(input[start..start + width]
        .iter()
        .fold(0usize, |acc, byte| (acc << 8) | usize::from(*byte)))
}

fn encode_u64(value: u64) -> Vec<u8> {
    if value == 0 {
        return encode_bytes(&[]);
    }
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|byte| *byte != 0).unwrap_or(7);
    encode_bytes(&bytes[first..])
}

fn encode_u128(value: u128) -> Vec<u8> {
    if value == 0 {
        return encode_bytes(&[]);
    }
    let bytes = value.to_be_bytes();
    let first = bytes.iter().position(|byte| *byte != 0).unwrap_or(15);
    encode_bytes(&bytes[first..])
}

fn encode_bytes(value: &[u8]) -> Vec<u8> {
    if value.len() == 1 && value[0] < 0x80 {
        return value.to_vec();
    }
    let mut out = encode_length(value.len(), 0x80, 0xb7);
    out.extend_from_slice(value);
    out
}

fn encode_list(items: &[Vec<u8>]) -> Vec<u8> {
    let payload: Vec<u8> = items.iter().flatten().copied().collect();
    let mut out = encode_length(payload.len(), 0xc0, 0xf7);
    out.extend(payload);
    out
}

fn encode_length(length: usize, short_base: u8, long_base: u8) -> Vec<u8> {
    if length <= 55 {
        return vec![short_base + length as u8];
    }
    let bytes = length.to_be_bytes();
    let first = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len() - 1);
    let encoded = &bytes[first..];
    let mut out = vec![long_base + encoded.len() as u8];
    out.extend_from_slice(encoded);
    out
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn sign_legacy_for_test(
    private_key: [u8; 32],
    to: [u8; 20],
    amount: u128,
    data: &[u8],
    chain_id: u64,
    nonce: u64,
    gas_price: u64,
    gas_limit: u64,
) -> String {
    sign_legacy_raw_for_test(
        private_key,
        &to,
        amount,
        data,
        chain_id,
        nonce,
        gas_price,
        gas_limit,
    )
}

/// 계약 배포(`to` 빈 값)도 서명할 수 있는 테스트용 서명 함수입니다.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn sign_legacy_raw_for_test(
    private_key: [u8; 32],
    to: &[u8],
    amount: u128,
    data: &[u8],
    chain_id: u64,
    nonce: u64,
    gas_price: u64,
    gas_limit: u64,
) -> String {
    use k256::ecdsa::SigningKey;

    let fields = [
        encode_u64(nonce),
        encode_u64(gas_price),
        encode_u64(gas_limit),
        encode_bytes(to),
        encode_u128(amount),
        encode_bytes(data),
        encode_u64(chain_id),
        encode_bytes(&[]),
        encode_bytes(&[]),
    ];
    let signing = encode_list(&fields);
    let key = SigningKey::from_bytes((&private_key).into()).unwrap();
    let (signature, recovery_id) = key
        .sign_digest_recoverable(Keccak256::new_with_prefix(&signing))
        .unwrap();
    let bytes = signature.to_bytes();
    format!(
        "0x{}",
        hex::encode(encode_list(&[
            encode_u64(nonce),
            encode_u64(gas_price),
            encode_u64(gas_limit),
            encode_bytes(to),
            encode_u128(amount),
            encode_bytes(data),
            encode_u64(35 + chain_id * 2 + u64::from(recovery_id.to_byte())),
            encode_bytes(&bytes[..32]),
            encode_bytes(&bytes[32..]),
        ]))
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::ecdsa::SigningKey;

    fn signed_raw(to: [u8; 20], amount: u128, data: &[u8], chain_id: u64) -> String {
        sign_legacy_for_test([1; 32], to, amount, data, chain_id, 0, 1, 50_000)
    }

    #[test]
    fn storage_calldata_decodes() {
        let a = format!("0x{}", "a".repeat(40));
        let deal = format!("storage-deal:{}:10:30:{a},{a},{a}", "C".repeat(64));
        match decode_storage(&deal).unwrap() {
            Some(TransactionAction::StorageDeal {
                merkle_root,
                replicas,
                days,
                ..
            }) => {
                assert_eq!(merkle_root, "c".repeat(64));
                assert_eq!((replicas.len(), days), (3, 30));
            }
            other => panic!("{other:?}"),
        }
        assert!(
            decode_storage("storage-register:100:0123456789abcdef")
                .unwrap()
                .is_some()
        );
        assert!(decode_storage("storage-register:100:10.0.0").is_err());
        assert!(decode_storage("storage-deal:1:2").is_err());
        assert_eq!(
            decode_storage("storage-exit").unwrap(),
            Some(TransactionAction::StorageExit)
        );
        assert_eq!(decode_storage("claim").unwrap(), None);
    }

    #[test]
    fn accrue_calldata_decodes_to_web_grant() {
        let to: [u8; 20] =
            hex::decode(crate::staking::STAKING_SYSTEM_ADDRESS.trim_start_matches("0x"))
                .unwrap()
                .try_into()
                .unwrap();
        let data = b"accrue:0xAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let tx = decode_legacy(&signed_raw(to, 1, data, 21_004), 21_004).unwrap();
        assert_eq!(
            tx.action,
            TransactionAction::GrantAccrual {
                recipient: format!("0x{}", "a".repeat(40))
            }
        );
        let bad = signed_raw(to, 1, b"accrue:0x12", 21_004);
        assert!(decode_legacy(&bad, 21_004).is_err());
    }

    #[test]
    fn staking_calldata_decodes_only_at_system_address() {
        let to: [u8; 20] =
            hex::decode(crate::staking::STAKING_SYSTEM_ADDRESS.trim_start_matches("0x"))
                .unwrap()
                .try_into()
                .unwrap();
        let validator = "11".repeat(32);
        let raw = signed_raw(
            to,
            crate::staking::MINIMUM_DELEGATION,
            format!("delegate:{validator}").as_bytes(),
            21_004,
        );
        let tx = decode_legacy(&raw, 21_004).unwrap();
        assert_eq!(tx.action, TransactionAction::Delegate { validator });
        verify_embedded(&tx, 21_004).unwrap();
    }

    #[test]
    fn eip155_legacy_transfer_recovers_sender_and_fields() {
        let chain_id = 31_337;
        let to = [2u8; 20];
        let signing = encode_list(&[
            encode_u64(0),
            encode_u64(1),
            encode_u64(21_000),
            encode_bytes(&to),
            encode_u64(100),
            encode_bytes(&[]),
            encode_u64(chain_id),
            encode_bytes(&[]),
            encode_bytes(&[]),
        ]);
        let key = SigningKey::from_bytes(
            (&[
                0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                0, 0, 0, 1,
            ])
                .into(),
        )
        .unwrap();
        let (signature, recovery_id) = key
            .sign_digest_recoverable(Keccak256::new_with_prefix(&signing))
            .unwrap();
        let signature_bytes = signature.to_bytes();
        let v = 35 + chain_id * 2 + u64::from(recovery_id.to_byte());
        let raw = encode_list(&[
            encode_u64(0),
            encode_u64(1),
            encode_u64(21_000),
            encode_bytes(&to),
            encode_u64(100),
            encode_bytes(&[]),
            encode_u64(v),
            encode_bytes(&signature_bytes[..32]),
            encode_bytes(&signature_bytes[32..]),
        ]);
        let transaction = decode_legacy(&hex::encode(raw), chain_id).unwrap();

        assert_eq!(
            transaction.from,
            "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf"
        );
        assert_eq!(transaction.to, format!("0x{}", hex::encode(to)));
        assert_eq!(transaction.amount, 100);
        assert_eq!(transaction.fee, 21_000);
        assert_eq!(transaction.nonce, 0);
        verify_embedded(&transaction, chain_id).unwrap();
        assert_eq!(ethereum_fee_terms(&transaction), (1, 21_000));
    }

    #[test]
    fn four_process_raw_fixture_matches_ci_faucet_and_network() {
        let raw = "0xf8698001825208943252b7b65e50b54508974db8d634134b0bd6be9088016345785d8a00008082a43da075c45042269a144a256fd866208f5916e81eb3d8bdd4adec84559f51ad5b0166a03cd6037082115234b573a7b92e775edf6c21d327bd94bafab7cb5d2a9e6a4d1a";
        let transaction = decode_legacy(raw, 21_005).unwrap();
        let faucet = crate::AccountWallet::from_private_key([42; 32])
            .unwrap()
            .address();

        assert_eq!(transaction.from, faucet);
        assert_eq!(transaction.to, "0x3252b7b65e50b54508974db8d634134b0bd6be90");
        assert_eq!(transaction.amount, 100_000_000_000_000_000);
        assert_eq!(transaction.fee, 21_000);
        assert_eq!(transaction.nonce, 0);
        verify_embedded(&transaction, 21_005).unwrap();
    }

    #[test]
    fn native_transaction_fee_terms_preserve_exact_total_fee() {
        let wallet = crate::Wallet::from_seed([9; 32]);
        let transaction = wallet.sign_transfer(
            "0x1111111111111111111111111111111111111111".into(),
            10,
            1_000_000_000_000,
            0,
        );
        assert_eq!(ethereum_fee_terms(&transaction), (1_000_000_000_000, 1));
    }

    #[test]
    fn legacy_transfer_accepts_value_larger_than_u64() {
        let chain_id = 21_004;
        let amount = u128::from(u64::MAX) + 1;
        let to = [3u8; 20];
        let signing = encode_list(&[
            encode_u64(0),
            encode_u64(1),
            encode_u64(21_000),
            encode_bytes(&to),
            encode_u128(amount),
            encode_bytes(&[]),
            encode_u64(chain_id),
            encode_bytes(&[]),
            encode_bytes(&[]),
        ]);
        let key = SigningKey::from_bytes((&[1u8; 32]).into()).unwrap();
        let (signature, recovery_id) = key
            .sign_digest_recoverable(Keccak256::new_with_prefix(&signing))
            .unwrap();
        let signature_bytes = signature.to_bytes();
        let v = 35 + chain_id * 2 + u64::from(recovery_id.to_byte());
        let raw = encode_list(&[
            encode_u64(0),
            encode_u64(1),
            encode_u64(21_000),
            encode_bytes(&to),
            encode_u128(amount),
            encode_bytes(&[]),
            encode_u64(v),
            encode_bytes(&signature_bytes[..32]),
            encode_bytes(&signature_bytes[32..]),
        ]);
        assert_eq!(
            decode_legacy(&hex::encode(raw), chain_id).unwrap().amount,
            amount
        );
    }
}
