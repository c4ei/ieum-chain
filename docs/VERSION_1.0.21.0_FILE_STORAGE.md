# 1.0.21.0 파일 저장(v8) 릴리스와 운영 절차

## 바뀌는 것

- **프로토콜 v8(파일 저장):** 메인넷 활성 높이는 **260**이다.
  - 릴리스 시점 높이는 243이고, 최근에는 하루 7블록 정도 생긴다(2026-12-01~02 기준). 260은 대략 2~3일 뒤다.
  - 이 체인은 거래·정산이 있을 때만 블록을 만들어, 사용량이 늘면 더 빨리 닿을 수 있다.
- **내장 메인넷 업그레이드 일정:** `config/upgrades_mainnet.json`
  - `config/upgrades.json`이 **없는** 일반 노드(지갑 내장 Core 등)만 이 일정을 쓴다.
  - 운영 서버처럼 파일이 **있으면** 파일을 그대로 쓴다. 서버는 운영자가 직접 v8 줄을 넣어야 켜진다.
- **메인 검증자 4대:** 파일을 보관하지 않는다. `--storage-provide`·`--storage-client`는 검증자에서 거절된다.

## 운영 서버 적용 순서 (노드 1~4)

1. **바이너리 교체:** 4대 모두 1.0.21.0으로 바꾸고, 높이가 같고 경고가 없는지 확인한다.
   - 이 단계까지는 v8이 꺼져 있어 동작이 같다.
   - 저장 장부가 비어 있으면 상태 해시도 같다.
2. **v8 추가:** 높이가 260에 닿기 전에, 4대의 `config/upgrades.json`에 **같은 줄**을 넣고 차례로 재시작한다.

```json
{
  "upgrades": [
    { "name": "staking-v1", "activation_height": 23, "protocol_version": 3 },
    { "name": "evm-v1", "activation_height": 122, "protocol_version": 4 },
    { "name": "node-accrual-v5", "activation_height": 175, "protocol_version": 5 },
    { "name": "web-accrual-recovery-v6", "activation_height": 191, "protocol_version": 6 },
    { "name": "accrual-new-address-limit-v7", "activation_height": 207, "protocol_version": 7 },
    { "name": "storage-v8", "activation_height": 260, "protocol_version": 8 }
  ]
}
```

3. **4대 일치 확인:** `md5sum /opt/ieum-node*/config/upgrades.json` 값이 4개 모두 같아야 한다.
4. **활성 확인:** 높이 260 이후 `ieum_storageMarket`의 `active`가 `true`인지 확인한다.

### 260을 넘긴 뒤 적용하게 되면

- v8 전에는 저장 거래가 RPC와 블록 검증에서 모두 거절된다. 그래서 260 이전 블록에는 저장 거래가 없다.
- 늦게 넣어도 과거 블록의 검증 결과는 바뀌지 않는다. 서버가 v8을 켜기 전까지 저장 거래만 거절될 뿐이다.
- 일반 노드가 내장 일정으로 먼저 v8을 켜도, 저장 거래가 없는 블록은 v7과 똑같이 검증된다.

## 지갑

- Normal 지갑 1.0.3.7(내 파일 백업)은 이 Core 릴리스가 나온 **뒤에** 태그한다. 내장 Core가 저장 RPC를 가져야 하기 때문이다.

## 되돌리기

- **v8을 켜기 전:** 이전 바이너리로 바꾸면 된다.
- **v8을 켠 뒤 저장 거래가 들어간 경우:** 이전 바이너리는 그 블록을 검증할 수 없다. 되돌리지 말고 수정 릴리스로 고친다.
