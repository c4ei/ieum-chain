# IEUM Chain README 옛 버전 안내 (v0.22 ~ v1.0.8)

> 2026-12-30에 첫 화면 README를 정리하면서 옮긴 옛 버전 안내입니다. 최신 변경은 [CHANGELOG.md](../CHANGELOG.md)를 보세요.

# IEUM Chain v1.0.8.0 메인넷 실행 안내

최신 릴리스와 배포 절차는 [`docs/VERSION_1.0.8.0_RELEASE.md`](VERSION_1.0.8.0_RELEASE.md)를,
snapshot 체크포인트 보호 변경은
[`docs/VERSION_1.0.7.2_RESTART_SNAPSHOT_GUARD.md`](VERSION_1.0.7.2_RESTART_SNAPSHOT_GUARD.md)를
참고하세요.


v0.23.12는 Wallet의 중복 nonce 전송을 막기 위해 pending nonce 조회를 보완합니다.
자세한 내용은 [`docs/VERSION_0.23.12_PENDING_NONCE.md`](VERSION_0.23.12_PENDING_NONCE.md)를
참고하세요. v0.23.11은 확정 전 mempool 거래 조회와 운영 진단 스크립트를 추가했습니다.
[`docs/VERSION_0.23.11_PENDING_TRANSACTION_DIAGNOSTICS.md`](VERSION_0.23.11_PENDING_TRANSACTION_DIAGNOSTICS.md)를
참고하세요. v0.23.10은 검증자가 잠긴 값의 `valid_round` 증명을 runtime 캐시에서 잃더라도
검증 완료된 prevote 기록에서 다시 구성합니다. 증명이 불완전하면 충돌 블록을
제안하지 않고 거래를 보존합니다. 운영 복구와 배포 순서는
[`docs/VERSION_0.23.10_BFT_VALID_ROUND_RECONSTRUCTION.md`](VERSION_0.23.10_BFT_VALID_ROUND_RECONSTRUCTION.md)를
따르세요.

v0.23.9는 최대 발행량 210,000,000 IEUM과 재단 최초 배분량 21,000,000 IEUM을
제네시스 합의 규칙으로 고정합니다. 기존 운영 원장은 백업 후 새 제네시스로 전환해야 합니다.
전환 순서는 [`docs/VERSION_0.23.9_FOUNDATION_GENESIS.md`](VERSION_0.23.9_FOUNDATION_GENESIS.md)를
따르세요.

v0.23.8은 MetaMask legacy raw 거래의 `gasPrice`·`gas` 조회 표시를 바로잡고,
확정 거래의 잔액·nonce·영수증이 RPC 재시작 뒤에도 동일하게 복원되는지 자동
검증합니다. 배포와 검증 절차는
[`docs/VERSION_0.23.8_TRANSACTION_RESTART_BASICS.md`](VERSION_0.23.8_TRANSACTION_RESTART_BASICS.md)를
참고하세요.

v0.23.7은 검증 노드가 서로 다른 블록에 잠긴 뒤 라운드만 증가하던 교착을 해소하도록
서명된 `valid_round` prevote 인증서, 안전한 잠금 전환, 합의 wire v2를 추가합니다.
배포·검증 절차는
[`docs/VERSION_0.23.7_BFT_VALID_ROUND_RECOVERY.md`](VERSION_0.23.7_BFT_VALID_ROUND_RECOVERY.md)를
참고하세요.

v0.23.0은 실제 잠금형 `delegate / undelegate / claim`, 합의 시각 기준 7일 해제 대기,
위임자별 일일 보상, 이중투표 증거 기반 5% 페널티와 상태·스냅샷 회계를 추가합니다.
운영 활성화 전 반드시 [`docs/VERSION_0.23.0.md`](VERSION_0.23.0.md)의
프로토콜 v3 공동 전환 절차를 따르세요.

v0.23.5의 메인넷 Genesis, 최초 배분 공개 절차, 일반 보유·최초 참여 보상 및
장애·이중서명·키 탈취 훈련은
[`docs/VERSION_0.23.5_MAINNET_TOKENOMICS_AND_DRILLS.md`](VERSION_0.23.5_MAINNET_TOKENOMICS_AND_DRILLS.md)를 참고하세요.

v0.22.6은 연결 유지 중 놓친 확정 블록을 5초 주기로 다시 동기화합니다. 자세한 내용은
[`docs/VERSION_0.22.6_PERIODIC_SYNC_BALANCE_FIX.md`](VERSION_0.22.6_PERIODIC_SYNC_BALANCE_FIX.md)를 참고하세요.

v0.22.7은 릴레이를 거친 sync 응답도 실제 작성자별 독립 quorum으로 집계합니다.
[`docs/VERSION_0.22.7_SYNC_QUORUM_ORIGIN_FIX.md`](VERSION_0.22.7_SYNC_QUORUM_ORIGIN_FIX.md)를 참고하세요.

설치, systemd, 계정, 백업, 자동 업데이트와 익스플로러 연동은
[`docs/IEUM_USER_MANUAL_FIRST_RELEASE.md`](IEUM_USER_MANUAL_FIRST_RELEASE.md)에,
이번 운영 관측 변경과 배포·태그 절차는
[`docs/VERSION_0.22.4.md`](VERSION_0.22.4.md)에 정리되어 있습니다.

v0.22.5의 검증자 2/3 인증 스냅샷, 최근 6개 보관, 악성 snapshot 피어 차단과
운영 적용 순서는 [`docs/VERSION_0.22.5.md`](VERSION_0.22.5.md)를 참고하세요.

