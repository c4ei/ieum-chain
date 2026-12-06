# 1.0.23.0 양자내성(PQ) 제네시스 전환 (R2)

> **적용 바이너리는 1.0.24.0이다.** 1.0.23.0은 높이 245 스냅샷 뒤 0시 정산 블록(246)이 생겨 폐기했고, 1.0.24.0이 높이 246 스냅샷으로 다시 만든 제네시스를 담는다.

계획: [`PQC_PLAN.md`](PQC_PLAN.md) · 1차: [`VERSION_1.0.22.0_PQC.md`](VERSION_1.0.22.0_PQC.md)

## 바뀌는 것

| 항목 | 이전 (v0.23.9 제네시스) | 1.0.23.0 PQ 제네시스 |
|---|---|---|
| 검증자 4대 서명 | Ed25519 | **ML-DSA-65** (`ieum1…`) |
| 재단 주소 | `0x356456…`(secp256k1) | **`ieum1qxz6nwxy…776y6`**(ML-DSA-44) |
| 노드 간 키 교환 | X25519MLKEM768 (1.0.22.0부터) | 같음 |
| 계정 | 0x(secp256k1)·ieum1(ML-DSA-44) | 같음. 높이 1부터 v9로 ieum1 거래 허용 |
| 0x·MetaMask 선셋(v10) | 없음 | **넣지 않음**. 지갑 ML-DSA 지원 뒤 따로 정한다 |
| 업그레이드 일정 | `config/upgrades.json` | 제네시스에 고정(`pq-genesis-v9`, 높이 1). 파일은 무시 |

### 잔액·nonce 이월

- 이전 체인 높이 **246**(블록 `0x49cc2f0a…846c5e`)의 확정 잔액 18개 주소, 합계 **21,070,099.997 IEUM**를 그대로 옮겼다.
- 이전 재단 잔액 20,999,959.56 IEUM만 PQ 재단 주소로 옮겼다. 이전 재단 0x 주소의 nonce는 남긴다.
- 보낸 적 있는 주소 9개의 **다음 nonce를 이월**했다. 옛 체인에서 서명한 거래를 새 체인에 다시 보내도 nonce가 이미 쓰여 거절된다(리플레이 방지).
- 위임·잠금은 0건이라 옮길 것이 없다. 미지급 적립·이벤트 기록은 초기화된다.
- 옛 Ed25519 검증자 주소에 쌓인 수수료(각 약 10.13 IEUM)도 이월된다. 옛 키(`consensus_signing.ed25519.key`)로 `validator-key transfer`하면 옮길 수 있다.
- 감사용으로 이전 체인 정보가 제네시스 `predecessor`에 들어 있다.

## 적용 (서버, 4대 동시)

```bash
cd /home/dev/www/ieum-chain && git pull
sudo bash scripts/pq-r2-apply.sh --check   # 스냅샷 높이·PQ 키·후보 이미지 점검만
sudo bash scripts/pq-r2-apply.sh           # 적용
```

`pq-r2-apply.sh`가 하는 일:

0. **매일 0시(KST) 정산 블록이 생기므로 스냅샷부터 적용까지 같은 날 끝낸다.**
1. 4노드가 스냅샷 높이(246)·해시 그대로인지 확인한다. 그 뒤 블록이 생겼으면 멈춘다 → `pq-r2-prepare.sh`부터 다시(새 제네시스·새 릴리스 필요).
2. Release 바이너리(sha256 확인)로 후보 이미지를 만들고, 각 노드 PQ 키 파일의 공개 ID가 제네시스와 같은지 확인한다.
3. 4노드 정지 → `backups/pre-pq-<시각>`에 Ed25519 키·초기화 표시·validators.json 백업 → `consensus_signing.key`를 ML-DSA-65 키로 교체(Ed25519는 `consensus_signing.ed25519.key`로 보존) → 초기화 표시의 검증자 공개키 갱신.
4. 새 이미지로 4노드 동시 시작. 바이너리가 옛 원장을 `data/ledger.pre-pq-genesis`로 옮기고, `config/validators.json`을 제네시스 검증자로 다시 만든다(옛 파일은 `validators.pre-pq-genesis.json`).
5. 4노드 Genesis·버전·피어 확인(최대 3분). 실패하면 **자동 롤백**.

수동 롤백: `sudo bash scripts/pq-r2-apply.sh --rollback` (옛 키·원장·이미지 복구, 옛 체인 높이 246에서 다시 시작).

## 일반 노드·지갑 내장 Core

- 1.0.23.0으로 바꾸면 옛 원장을 자동 보존(`ledger.pre-pq-genesis`)하고 새 제네시스로 다시 동기화한다.
- `config/validators.json`이 옛 검증자면 자동으로 PQ 검증자로 바꾼다.
- 0x 계정 잔액·nonce는 그대로라 MetaMask는 계속 쓸 수 있다.

## 시험

- 단위: PQ 제네시스 nonce 이월·재구성, 새 필드가 옛 제네시스 해시를 바꾸지 않음, 중복 nonce·업그레이드 높이 거부, PQ 안전 규칙(재단·predecessor·v9), 번들 제네시스 합계·재단·검증자 방식
- **실제 4프로세스 BFT 망을 ML-DSA-65 검증자 PQ 제네시스로 실행**(`IEUM_TEST_PQ=1 tests/four_process_network.sh`): 송금 확정, 노드 정지·재합류까지 통과. CI에도 추가했다.
- 기존 Ed25519 시험망·Node 1 재합류·운영 기본기 시험 통과

## 남은 것

- 지갑(ieum-wallet) ML-DSA 서명 지원 → 그 뒤 v10(0x 선셋) 높이 결정
- 릴리스 업데이트 manifest ML-DSA 이중 서명
- relay(Noise) 경로 키 교환, 바이트당 수수료
