# IEUM Chain 양자내성암호(PQC) 전환 계획

- 표준: NIST FIPS 204 (ML-DSA, 서명), FIPS 203 (ML-KEM, 키 교환)
- 상태: **R1(v1.0.22.0)·R2(v1.0.23.0)·지갑 ieum1(wallet 1.0.4.0)·manifest PQ 서명(v1.0.25.0)·v10 선셋(높이 10, v1.0.26.0)·v11 ieum1 계약 호출(높이 20, v1.0.27.0)·지갑 계약 기능 ieum1 전환(wallet 1.0.6.0)·relay 경로 TLS 하이브리드(v1.0.29.0)·바이트당 가변 수수료와 0x EVM 종료(높이 100, v1.0.30.0) 완료** — 검증자 ML-DSA-65, 재단 PQ, P2P 하이브리드 키 교환. 남은 것: relay의 Noise 호환 경로 제거
- 릴리스 묶음
  - R1 v1.0.22.0: 서명 추상화, ML-DSA 계정·검증자 지원, PQ 주소, v9/v10 규칙(비활성), P2P X25519MLKEM768 → [`VERSION_1.0.22.0_PQC.md`](VERSION_1.0.22.0_PQC.md)
  - R2 v1.0.23.0: PQ 제네시스(잔액·nonce 이월, 검증자 ML-DSA-65, 재단 ML-DSA-44, v9 높이 1) → [`VERSION_1.0.23.0_PQ_GENESIS.md`](VERSION_1.0.23.0_PQ_GENESIS.md)
- 배경: 2026-12 미국 NSA·CISA·ONCD의 PQC 전환 가속 권고. 블록 300개 미만·실사용자 없음 → 제네시스 리셋으로 처음부터 PQC 기반 전환이 가능한 시점

## 1. 현재 암호 사용 위치

| 구분 | 알고리즘 | 위치 |
|---|---|---|
| 사용자 계정(0x) | secp256k1 (k256) | `account.rs` (서명 129B = 공개키 65B + 서명 64B) |
| MetaMask raw 거래 | secp256k1 복원 | `raw_transaction.rs` (EIP-155, `ethraw:`) |
| 노드 보상 지갑 | secp256k1 | `node_wallet_keystore.rs`, `network.rs` `NodeRewardRegistration` |
| EVM | ecrecover 프리컴파일 | revm |
| 검증자·합의 | Ed25519 | `wallet.rs`, `consensus.rs`, `consensus_era.rs`, `signer.rs` |
| validator.key | Ed25519 시드 | `validator_key.rs`, 길이 검사 `validator_policy.rs`, `genesis.rs` |
| P2P 신원(server.node.key) | libp2p Ed25519 → PeerId | `node_key.rs`, `network.rs` |
| P2P 전송(UDP 7001) | QUIC/TLS1.3(X25519) + Noise(X25519, relay) | rustls + libp2p-tls(ring), snow |
| 릴리스 업데이트 | Ed25519 | `updater.rs` |
| 해시 | SHA-256, Keccak | 유지 |

교체 난이도: **중**. 거래 검증은 `wallet::verify_transaction` 한 곳에서 주소 접두사로 분기하고 서명·주소가 hex `String`이라 스키마 변경이 쉽다. 반면 공통 trait이 없고, 32B/64B 길이·주소 형식 판별이 14개 파일 33곳에 흩어져 있다. libp2p는 ML-DSA 신원 키를 지원하지 않는다.

## 2. 결정 사항 (제안)

| 항목 | 제안 |
|---|---|
| 계정 방식 | **B. 하이브리드** — ML-DSA 기본, secp256k1은 선셋 높이 이후 거부 |
| 계정 서명 | ML-DSA-44 (공개키 1,312B / 서명 2,420B) |
| 검증자 서명 | ML-DSA-65 (공개키 1,952B / 서명 3,309B) |
| P2P 키 교환 | X25519MLKEM768 하이브리드 (rustls + aws-lc-rs) |
| PQ 주소 | bech32m `ieum1…`, 버전 바이트 + SHA3-256(공개키) 32B, EVM 별칭은 하위 20B |
| 서명 크레이트 | `libcrux-ml-dsa` ≥ 0.0.9 (RUSTSEC-2026-0125/0126 수정판), 대안 RustCrypto `ml-dsa` |

## 3. 단계별 구현

### 0단계: 서명 추상화 (선행, 동작 변화 없음)

```rust
// src/crypto/sig.rs
pub enum SigScheme { Ed25519, Secp256k1, MlDsa44, MlDsa65 }

pub trait SignerKey {
    fn scheme(&self) -> SigScheme;
    fn public_key(&self) -> Vec<u8>;
    fn sign(&self, msg: &[u8]) -> Vec<u8>;
}

pub fn verify(scheme: SigScheme, pk: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), String>;
pub fn expected_lengths(scheme: SigScheme) -> (usize /*pk*/, usize /*sig*/);
```

- 흩어진 32B/64B 검사와 주소 판별을 `crypto::sig`, `crypto::address`로 모은다.
- 검증자 키 타입 `Wallet` → `ValidatorKey`로 분리 (계정 `AccountWallet`과 혼동 제거).
- 서명 직렬화는 hex 대신 `serde_bytes` 바이너리 (크기 절반).

### 1단계: 검증자·합의 키 Ed25519 → ML-DSA-65

- 대상: `consensus*`, `signer.rs`(외부 signer 프로토콜 v2), `validator_key.rs`, `genesis.rs`, `validator_policy.rs`, `evm.rs` coinbase 매핑.
- validator.key 형식 v2: `{"version":2,"scheme":"ml-dsa-65","seed":"<hex>"}` (키는 32B 시드에서 결정적 생성).
- PeerId는 libp2p Ed25519 유지. `ValidatorRegistration`에 ML-DSA 서명을 넣어 검증자 키 ↔ PeerId를 묶는다.
- 합의 wire v3, 제네시스 리셋.

### 2단계: P2P 키 교환 X25519 + ML-KEM

- libp2p-tls가 ring 제공자를 쓰므로 aws-lc-rs 제공자로 바꾸는 패치(포크)가 필요하다. 업스트림 지원 여부 먼저 확인.
- Noise(relay)에는 ML-KEM이 없으므로 검증자 간은 relay 없이 QUIC 직결만 허용.
- v1.0.29.0: relay 회선도 TLS 1.3(X25519MLKEM768)을 먼저 협상하고, 옛 노드와는 Noise로 내려갑니다. 옛 노드가 사라지면 Noise를 뺍니다.
- 합의·블록 데이터는 공개 데이터라 HNDL 실익이 낮아 우선순위는 3단계 뒤로 미뤄도 된다.

### 3단계: 계정 서명 (B안)

- `verify_transaction`에 `ieum1…` 주소 분기 추가 (ML-DSA-44).
- 키 이관 거래 `KeyMigration { from_secp, to_pq, sig_secp, sig_pq }` — 두 키 모두 서명.
- 선셋: 높이 X부터 secp256k1 신규 거래 거부(이관 거래만 허용).
- 노드 보상 지갑·`NodeRewardRegistration`도 같은 방식으로 전환.
- 바이트당 수수료 도입 (PQ 거래는 약 25~30배 큼). → v1.0.30.0(v12): 가변 기본 요금 + 스테이킹 할인, [`VERSION_1.0.30.0_FEE_MARKET.md`](VERSION_1.0.30.0_FEE_MARKET.md)
- ieum-wallet에 ML-DSA 서명 추가. PQ 계정은 MetaMask 사용 불가.

### 4단계: 주소 형식

- PQ: `ieum1` + bech32m(버전 0x01 + SHA3-256(pk) 32B).
- 기존: `0x` 40자리(secp256k1), 64자리 hex(구 Ed25519)와 문자열로 구분.
- EVM 내부 주소는 하위 20B 별칭, 원장은 32B 원주소 기준(20B 주소의 양자 충돌 탐색 약 2^53 회피).

### 별도: 릴리스 서명

- `updater.rs`, `release-public.pem`을 Ed25519 + ML-DSA 이중 서명으로 전환. 공격 효과가 크고 작업은 작다.

## 4. 테스트 계획

| 구분 | 내용 |
|---|---|
| 표준 벡터 | NIST ACVP ML-DSA keyGen/sigGen/sigVer 벡터로 선택 크레이트 검증 |
| 교차 검증 | libcrux ↔ RustCrypto `ml-dsa` 서명 상호 검증 |
| 거부 케이스 | 잘린 서명, 길이 불일치, 다른 scheme 공개키, 노름 초과 서명(RUSTSEC 사례) |
| 회귀 | 기존 Ed25519·secp256k1·ethraw 경로 테스트 전부 통과(0단계 동작 불변) |
| 합의 | 4검증자 로컬 네트워크에서 ML-DSA-65 투표로 블록 확정, 이중서명 증거 검증 |
| 이관 | secp → PQ 이관 거래, 선셋 높이 전후 거부 동작 |
| 성능 | 서명·검증 시간, 블록/거래 크기, 높이당 합의 트래픽 측정 |

테스트 키는 `[1u8; 32]` 같은 무의미한 더미 시드만 사용한다. 실제 키·비밀번호는 코드와 문서에 쓰지 않는다.

## 5. 크레이트 후보

| 크레이트 | 방식 | 검증 | 라이선스 | no_std | 용도 |
|---|---|---|---|---|---|
| libcrux-ml-dsa / -ml-kem | 순수 Rust, 일부 형식 검증 | ≥0.0.9 필수 | Apache-2.0 | O | 서명 1순위 |
| RustCrypto ml-dsa / ml-kem | 순수 Rust | 독립 감사 미확인, pre-1.0 | Apache-2.0/MIT | O | 예비 |
| aws-lc-rs | C 바인딩 | ML-KEM FIPS 경로, ML-DSA는 unstable | ISC/Apache-2.0 | X | TLS 키 교환 |
| pqcrypto | PQClean FFI | 표준 벡터 | MIT/Apache-2.0 | 사실상 X | 비추천 |

모든 크레이트는 `crypto::sig` trait 뒤에 두어 교체 가능하게 한다.
