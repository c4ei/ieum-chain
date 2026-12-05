# 1.0.22.0 양자내성암호(PQC) 1차 릴리스

전체 계획: [`PQC_PLAN.md`](PQC_PLAN.md). 이번 릴리스(R1)는 **코드와 P2P 키 교환**을 넣고, 서명 전환은 업그레이드 일정으로 켠다. 2차 릴리스(R2)에서 제네시스를 리셋해 검증자를 ML-DSA로 바꾼다.

## 바뀌는 것

| 항목 | 내용 | 기존 망 영향 |
|---|---|---|
| P2P 키 교환 | QUIC/TLS 1.3에 **X25519MLKEM768**(FIPS 203 + X25519) 우선 사용 | 바로 적용. 구버전 노드와는 X25519로 자동 협상 |
| ML-DSA 서명 | `libcrux-ml-dsa` 0.0.12(FIPS 204). 계정 ML-DSA-44, 검증자 ML-DSA-65 | 없음 |
| PQ 주소 | `ieum1` + bech32m(버전 + SHA3-256(공개키)), 64자 | 없음 |
| PQ 계정 거래 | `ieum1` 계정의 송금·위임 (프로토콜 **v9**부터) | v9 일정 전에는 RPC·블록 검증에서 거절 |
| 기존 서명 일몰 | secp256k1(0x·MetaMask)·Ed25519 사용자 거래 거절 (프로토콜 **v10**부터) | v10 일정 전에는 동작 같음 |
| PQ 검증자 | 검증자 ID로 ML-DSA-65 `ieum1` 주소 허용, 키 파일 `ml-dsa-65:<seed>` | 새 제네시스에서만 의미 있음 |
| 노드 보상 주소 | `reward_link.json`에 `ieum1` 주소와 ML-DSA 서명 허용 | 없음 |
| 지원 프로토콜 | `SUPPORTED_PROTOCOL_VERSION` 8 → 10 | 없음 |

블록·상태 해시, 합의 wire, 기존 거래 형식은 바뀌지 않는다. v9/v10은 `config/upgrades.json`(운영 서버)이나 내장 일정에 줄이 생길 때만 켜진다. **이번 릴리스는 내장 일정에 v9/v10을 넣지 않는다.**

## 새 명령

```bash
# 양자내성 계정(ML-DSA-44) 만들기 → ieum1… 주소 출력
ieum-chain account new --pq

# ieum1 계정에서 송금 (v9 활성 후)
ieum-chain account send --from ieum1... --to ieum1... --amount 1

# 양자내성 검증자 키(ML-DSA-65) 만들기 → R2 제네시스용
ieum-chain validator-key generate --pq --output data/keys/consensus_signing.key
```

- keystore는 기존과 같은 암호화 형식에 32바이트 seed만 저장한다.
- 외부 signer를 PQ 검증자에 쓰면, 프로그램은 hex(공개키 ‖ 서명)을 돌려줘야 한다.

## 서명 형식 (지갑 구현용)

- 서명 대상: 기존과 같은 `Transaction::signing_bytes()`
- 알고리즘: FIPS 204 ML-DSA(pure), context = `ieum-v1`
- `signature` 필드: hex(공개키 ‖ 서명)
  - ML-DSA-44: 1,312 + 2,420 = 3,732바이트 (hex 7,464자)
  - ML-DSA-65: 1,952 + 3,309 = 5,261바이트
- 주소: `bech32m("ieum", [버전] ‖ SHA3-256("IEUM-PQ-ADDR-V1" ‖ [버전] ‖ 공개키))`, 버전 1 = ML-DSA-44, 2 = ML-DSA-65
- 제출: `ieum_sendSignedTransaction`(JSON 거래). `eth_sendRawTransaction`·MetaMask로는 보낼 수 없다.

## 운영 서버 적용 순서 (노드 1~4)

1. **바이너리 교체:** 4대 모두 1.0.22.0으로 바꾸고 높이가 같고 경고가 없는지 확인한다.
   - P2P 연결이 X25519MLKEM768로 바뀐다. 섞여 있어도 X25519로 연결되니 한 대씩 바꿔도 된다.
   - 서명 관련 동작은 v9를 넣기 전까지 그대로다.
2. **(선택) v9 켜기:** 기존 망에서 PQ 계정 거래를 먼저 쓰고 싶을 때만. 4대 `config/upgrades.json`에 **같은 줄**을 넣고 차례로 재시작한다.
   ```json
   { "name": "pq-signatures-v9", "activation_height": <현재 높이 + 여유>, "protocol_version": 9 }
   ```
3. **v10(일몰)은 넣지 않는다.** R2 제네시스 리셋 때 일정과 함께 정한다.

## 롤백

- v9 높이 전: 1.0.21.0 바이너리로 되돌리면 된다(원장 형식 같음).
- v9 이후 `ieum1` 거래가 블록에 들어갔다면 1.0.21.0은 그 블록을 검증하지 못한다. 이 경우 1.0.22.0 이상만 쓴다.

## 시험

- `pq::tests`: BIP-350 bech32m 벡터, 주소 왕복·체크섬, 44/65 서명·검증, 변조·절단·다른 키·다른 방식 거부, 키 파일 형식
- `consensus_runtime::tests`: ML-DSA-65 검증자 4명이 ML-DSA-44 계정 송금 블록을 BFT로 확정, v9 전 거부, v10 후 기존 서명 거부
- `keystore`·`validator_key`: PQ keystore·검증자 키 파일 왕복
- `tests/pq_tls_handshake.rs`: libp2p TLS가 X25519MLKEM768을 협상, X25519 전용 구버전 서버와도 연결
- 실제 4프로세스 BFT 망(`tests/four_process_network.sh`)과 Node 1 재합류 시험을 하이브리드 키 교환 상태로 통과

## 아직 안 된 것 (R2)

- 제네시스 리셋과 ML-DSA-65 검증자 4대 전환, v9/v10 일정 확정
- 릴리스 업데이트 manifest ML-DSA 이중 서명
- ieum-wallet의 ML-DSA 서명 지원 (`@noble/post-quantum` 등, context `ieum-v1`)
- relay 경로(Noise)는 아직 X25519 (검증자 간은 QUIC 직결 권장)
- 바이트당 수수료 (PQ 거래는 약 25~30배 큼)
