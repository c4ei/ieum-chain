# IEUM Chain 1.0.25.0 — 업데이트 manifest ML-DSA 이중 서명

합의·거래 규칙 변경 없음. 운영 노드는 이 버전으로 바로 올릴 필요가 없습니다.

## 왜

자동 업데이트는 `update-manifest.json`의 Ed25519 서명만 믿고 실행 파일을 바꿉니다. 양자 컴퓨터가 공개된 Ed25519 릴리스 공개키에서 개인키를 계산하면 가짜 업데이트를 배포할 수 있습니다. 그래서 ML-DSA-65(FIPS 204) 서명을 **함께** 요구할 수 있게 했습니다.

## 형식

```
payload      = 서명 필드를 뺀 compact JSON (기존 Ed25519 서명 대상과 같은 바이트)
signature    = Ed25519(payload)                                        # 기존
pq_signature = hex(ML-DSA-65 공개키 ‖ ML-DSA-65.Sign("IEUM-RELEASE-MANIFEST-V1" ‖ payload, ctx="ieum-v1"))
```

- 검증 키는 `Ed25519hex` 또는 `Ed25519hex,ieum1…`. ieum1 주소가 있으면 두 서명이 모두 맞아야 설치합니다.
- `config/update.json`의 `release_pq_address`가 그 ieum1 주소입니다. 없으면 지금처럼 Ed25519만 확인합니다.
- 이전 버전 노드는 `pq_signature` 필드를 무시하므로 함께 배포해도 문제없습니다.

## 새 명령

```bash
ieum-chain release-key generate-pq --out <파일>     # ML-DSA-65 키(0600) 생성, ieum1 주소 출력
ieum-chain release-key sign-pq --key-file <파일> --unsigned-manifest <json>
ieum-chain release-key verify --manifest <json> --release-keys "<Ed25519hex>[,ieum1…]"
ieum-chain update --manifest-url … --release-public-key "<Ed25519hex>,ieum1…"
```

## 켜는 순서 (운영자)

1. 1.0.25.0 릴리스 바이너리로 키를 만듭니다(노드 데이터 폴더 밖, 예: 홈 폴더).
   `ieum-chain release-key generate-pq --out ~/ieum-release-pq.key` → 출력된 ieum1 주소를 적어 둡니다.
2. 키 파일 내용을 GitHub secret으로 넣고, 서버의 키 파일은 오프라인 백업 후 지웁니다.
   `gh secret set IEUM_RELEASE_PQ_KEY -R c4ei/ieum-chain < ~/ieum-release-pq.key`
3. 다음 릴리스부터 CI가 `pq_signature`를 붙입니다(secret만 있고 주소 고정 전이면 Ed25519만 검증).
4. `config/update.json`에 `"release_pq_address": "ieum1…"`를 넣어 릴리스합니다. 이후 CI는 secret이 없거나 키가 다르면 릴리스를 중단하고, 그 설정을 받은 노드는 ML-DSA 서명이 없는 manifest를 설치하지 않습니다.

## 한계

- `scripts/make-node-package.sh`(수동 패키지)는 아직 Ed25519만 서명합니다. `release_pq_address`를 고정한 노드에는 CI 릴리스 manifest를 쓰세요.
- 지갑(Tauri) 자동 업데이트 서명은 Tauri가 정한 minisign(Ed25519)이라 이번 범위 밖입니다.
