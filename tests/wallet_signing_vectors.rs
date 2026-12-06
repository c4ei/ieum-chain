//! ieum-wallet(src/pq.ts)이 만든 서명이 Core 검증을 그대로 통과하는지 확인합니다.
use ieum_chain::model::Transaction;
use ieum_chain::pq::{PqKey, SigScheme, check_transaction_protocol};
use ieum_chain::wallet::verify_transaction;
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/wallet_signing_vectors.json")).unwrap()
}

fn transaction(value: &Value) -> Transaction {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn wallet_pq_address_matches_core_derivation() {
    let key = PqKey::from_seed(SigScheme::MlDsa44, [7u8; 32]).unwrap();
    assert_eq!(key.address(), vectors()["address"].as_str().unwrap());
}

#[test]
fn wallet_pq_transfer_verifies_in_core() {
    let vectors = vectors();
    let tx = transaction(&vectors["pq"]);
    verify_transaction(&tx).unwrap();
    assert_eq!(format!("0x{}", tx.id()), vectors["pqId"].as_str().unwrap());
    check_transaction_protocol(&tx, 9).unwrap();
    assert!(check_transaction_protocol(&tx, 8).is_err());

    let mut tampered = tx.clone();
    tampered.amount += 1;
    assert!(verify_transaction(&tampered).is_err());
}

#[test]
fn wallet_legacy_transfer_to_pq_address_verifies_in_core() {
    let vectors = vectors();
    let tx = transaction(&vectors["legacy"]);
    assert_eq!(tx.to, vectors["address"].as_str().unwrap());
    verify_transaction(&tx).unwrap();
    assert_eq!(
        format!("0x{}", tx.id()),
        vectors["legacyId"].as_str().unwrap()
    );
    check_transaction_protocol(&tx, 9).unwrap();
}

#[test]
fn wallet_pq_evm_call_verifies_in_core() {
    let vectors = vectors();
    let tx = transaction(&vectors["pqEvm"]);
    verify_transaction(&tx).unwrap();
    assert_eq!(
        format!("0x{}", tx.id()),
        vectors["pqEvmId"].as_str().unwrap()
    );
    let call = ieum_chain::raw_transaction::evm_call(&tx).unwrap().unwrap();
    assert_eq!(
        ieum_chain::evm::address_key(call.caller),
        vectors["pqEvmAddress"].as_str().unwrap()
    );
    assert_eq!(
        ieum_chain::pq::pq_evm_address(&tx.from).unwrap(),
        vectors["pqEvmAddress"].as_str().unwrap()
    );
    assert_eq!(call.data, hex::decode("a9059cbb").unwrap());
    assert_eq!(
        (call.gas_limit, call.gas_price, call.value),
        (200_000, 1_000, 5)
    );
    check_transaction_protocol(&tx, 11).unwrap();
    assert!(check_transaction_protocol(&tx, 10).is_err());
}

#[test]
fn wallet_pq_reward_link_verifies_in_core() {
    let link: ieum_chain::reward_link::RewardLink =
        serde_json::from_value(vectors()["rewardLink"].clone()).unwrap();
    link.verify("12D3KooWAbCdEfGhJkLmNpQrStUvWxYz123456789aBcDeFgHi")
        .unwrap();
    assert!(link.verify("12D3KooWOtherPeer").is_err());
}
