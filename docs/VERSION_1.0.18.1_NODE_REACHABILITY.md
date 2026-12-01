# IEUM Chain 1.0.18.1 · 노드 공개 접근성 RPC

## 목적
Normal Wallet 내장 노드가 외부에서 접속 가능한 공개 노드인지, 보상이 어느 주소로 쌓이는지 Wallet 화면에 보여 주기 위한 읽기 전용 RPC 확장입니다.

## 변경
- `ieum_nodeStatus` 응답에 필드 3개 추가
  - `reachability`: AutoNAT 판정 결과 `public` / `private` / `unknown`(시작 직후 기본값)
  - `publicAddress`: `public`일 때 외부에서 확인된 주소, 아니면 `null`
  - `rewardAddress`: 이 노드의 보상 주소(`data/keys/node_wallet.keystore`)
- P2P 작업이 AutoNAT 상태 변화를 `NetworkEvent::ReachabilityChanged`로 노드 코어에 전달하고, 코어가 RPC 상태에 기록합니다.

## 영향 범위
- 합의, 프로토콜 버전, genesis, 블록·상태 해시, P2P 메시지 형식은 바뀌지 않습니다.
- 메인 검증자 4대는 업그레이드할 필요가 없습니다. 업그레이드해도 동작은 같고 RPC 필드만 늘어납니다.
- 기존 RPC 사용자(Manager 등)는 추가 필드를 무시하므로 영향이 없습니다.

## 검증
```bash
cargo fmt --all --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all --locked node_status_reports_reachability_and_reward_address
cargo test --all --locked
```

## 롤백
이전 태그 `v1.0.18.0` 바이너리로 되돌리면 추가 필드만 사라집니다. 원장·설정 변경은 없습니다.
