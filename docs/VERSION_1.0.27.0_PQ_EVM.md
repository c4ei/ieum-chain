# 1.0.27.0 — ieum1 계약 호출(v11) · 선셋 빈틈 막기

메인넷(제네시스 `0x4c7eded0…fff4ee`) **높이 20**부터 프로토콜 v11이 켜집니다. `POST_GENESIS_UPGRADES`에 내장되어 있어 `upgrades.json`을 바꿀 필요가 없습니다.

## 1. ieum1 계정의 계약 배포·호출

`ieum_sendSignedTransaction`에 아래 거래를 보냅니다.

```json
{
  "from": "ieum1…", "to": "0x계약주소(배포는 \"\")",
  "amount": "보낼 값(wei)", "fee": "gas_limit × gas_price",
  "nonce": 0,
  "action": { "type": "pq_evm", "data": "소문자 hex(0x 없음)", "gas_limit": 200000, "gas_price": 1000 },
  "signature": "hex(공개키 ‖ ML-DSA 서명)"
}
```

- 서명 바이트: 송금 바이트 ‖ `"IEUM-TX-ACTION-V1"` ‖ `0x0a` ‖ u64be(len)‖data ‖ u64be(gas_limit) ‖ u64be(gas_price). 거래 ID는 기존과 같이 `sha256(서명 바이트 ‖ 서명 문자열)`입니다.
- 계약 안의 `msg.sender`는 별칭 0x 주소입니다: `keccak256("IEUM-PQ-EVM-V1" ‖ 주소 버전 1바이트 ‖ 주소 해시 32바이트)`의 뒤 20바이트. 대응하는 secp256k1 개인키가 없어 ieum1 키로만 움직입니다.
- 잔액은 ieum1 계정 하나에만 둡니다. 실행 동안만 별칭으로 옮겼다가 끝나면 별칭 잔액 전부(다른 사람이 별칭으로 보낸 코인 포함)를 ieum1로 모읍니다. nonce도 ieum1 nonce 하나를 씁니다.
- `ieum_pqEvmAddress(ieum1주소)` → `{ evmAddress, pendingAliasBalance, pqEvmActive }`.
- 계약이 토큰·이름을 별칭에 주면 그 소유자는 ieum1 키 보유자입니다. eth_call은 `from`에 별칭을 넣어 조회합니다.
- 제한: calldata 최대 128KiB, gas_limit ≤ 30,000,000. ieum1의 일반 송금(`to`=계약)은 계약 코드를 실행하지 않으니 계약에 보낼 때는 `pq_evm`(data 빈 값)을 쓰세요.

## 2. 선셋 빈틈 막기

v10은 0x 서명의 `Evm` 거래를 모두 받아, calldata만 붙이면 코드 없는 0x 주소로도 송금할 수 있었습니다. v11부터 0x·Ed25519 서명의 EVM 거래는

- 계약 배포(`to` 비어 있음), 또는
- **현재 코드가 있는 주소** 호출

만 받습니다. 같은 블록에서 막 배포된 계약을 0x 서명으로 바로 부르는 거래는 다음 블록으로 미뤄집니다.

## 3. 노드 보상을 ieum1로

Core는 이미 `data/keys/reward_link.json`의 ieum1 주소를 받습니다. 이번에 서명 도구를 지갑에 넣었습니다(지갑 1.0.5.0).

- Normal 지갑 "내 노드": **내 ieum1 계정으로 받기**.
- 서버 노드: 지갑 "양자내성 계정 → 계약용 주소 · 서버 노드 보상"에 노드 PeerId를 넣고 연결 파일을 만든 뒤, 노드의 `data/keys/reward_link.json`에 넣고 재시작합니다. 서명은 지갑 기기에서만 하며 서버에는 서명된 파일만 갑니다.
- 주의: 연결 전 노드 지갑에 쌓인 잠긴 적립·담보 진행은 새 주소로 옮겨지지 않습니다.

## 4. 운영 스크립트

`scripts/diagnose-ieum-server.sh`가 `-H`가 없으면 Compose `.env`의 `IEUM_RPC_HOST`를 씁니다. 4노드 Compose는 RPC를 127.0.0.1에 열지 않아 기존 기본값으로는 연결이 거부됐습니다.

## 시험

- `evm::tests::pq_account_deploys_and_calls_contract_through_alias` — ieum1 배포·호출, 별칭 잔액 합치기, nonce, fee 불일치 블록 거부
- `pq::tests::v11_pq_evm_and_legacy_calldata_rules`, `pq_evm_address_is_stable_and_distinct`
- `tests/wallet_signing_vectors.rs` — 지갑이 만든 PqEvm 거래·ieum1 보상 연결을 Core가 검증
