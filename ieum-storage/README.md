# ieum-storage (S1 시제품)

IEUM 파일 저장 서비스의 제공자 프로그램 시제품입니다. 설계: `../docs/STORAGE_SERVICE_DESIGN.md`

> 메인 노드(검증자) 서버에는 설치하지 않습니다. Core(`ieum-chain`) 바이너리와 별도로 빌드되며 Core에 파일 저장 코드를 넣지 않습니다.

## S1 범위

- 파일을 1 MiB 조각으로 나눠 보관하고 Merkle root 계산 (잎/내부 노드 접두어 분리, 짝 없는 노드는 그대로 올림)
- 블록 해시·deal·PeerId로 확인할 조각 번호 결정
- 조각 + 형제 해시로 응답, 검증자는 메모리에서만 검증
- 제공 용량 상한, 빈 파일 거부, root 경로 검사(폴더 밖 접근 차단), 손상 자체 점검, 원본 복원

암호화는 Wallet이 올리기 전에 합니다(S4). 네트워크 전송·체인 연동은 다음 단계입니다.

## 사용 예

```bash
ieum-storage import    --store ./store --capacity-gib 100 --file backup.enc
ieum-storage challenge --root <ROOT> --chunks 4 --block-hash 0xaa --deal d1 --peer p1
ieum-storage respond   --store ./store --root <ROOT> --index 3 > resp.json
ieum-storage verify    --root <ROOT> --size 3500000 --index 3 --response resp.json
ieum-storage export    --store ./store --root <ROOT> --out restored.enc
```

## 검증

```bash
cd ieum-storage
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```
