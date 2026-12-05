#!/usr/bin/env bash
# R2(PQ 제네시스 리셋) 준비. 아무 노드도 멈추거나 바꾸지 않는다.
#   1) 양자내성 재단 계정(ML-DSA-44, ieum1…)을 서버 전용 keystore에 만든다. 개인키·암호는 서버 밖으로 나가지 않는다.
#   2) 현재 원장의 잔액·nonce를 노드 RPC로 읽어 스냅샷 JSON을 만든다(공개 체인 데이터).
# 결과(공개 정보만): data/pq_foundation.pub, data/pq_snapshot.json
# 사용: sudo bash scripts/pq-r2-prepare.sh
set -euo pipefail

REPO="${REPO:-/home/dev/www/ieum-chain}"
STACK_DIR="${IEUM_STACK_DIR:-/opt/ieum-docker-four-node}"
FOUNDATION_DIR="${FOUNDATION_DIR:-/home/dev/ieum-foundation-pq}"
VERSION="${VERSION:-v1.0.22.0}"
OLD_FOUNDATION="0x356456ff1216b57a6f8891b195b42d296789b67d"
RPC_PORTS=(8989 8990 8991 8992)

die() { echo "[중단] $*" >&2; exit 1; }
[[ "${EUID}" -eq 0 ]] || die "sudo bash $0 로 실행하세요."
for c in curl python3 sha256sum; do command -v "$c" >/dev/null || die "$c 명령이 없습니다."; done
# shellcheck disable=SC1091
source "$STACK_DIR/.env"
RPC_HOST="${IEUM_RPC_HOST:?IEUM_RPC_HOST가 .env에 없습니다}"
mkdir -p "$REPO/data"

echo "== 1. 양자내성 재단 계정"
if [[ -s "$REPO/data/pq_foundation.pub" ]]; then
  echo "이미 있음: $(cat "$REPO/data/pq_foundation.pub") (새로 만들지 않습니다)"
else
  tmp="$(mktemp -d)"
  chmod 755 "$tmp"  # 재단 계정은 dev 사용자로 만들므로 dev가 바이너리를 실행할 수 있어야 함
  bin="$tmp/ieum-chain-linux-x86_64"
  base="https://github.com/c4ei/ieum-chain/releases/download/$VERSION"
  curl -fsSL -o "$bin" "$base/ieum-chain-linux-x86_64"
  curl -fsSL -o "$bin.sha256" "$base/ieum-chain-linux-x86_64.sha256"
  (cd "$tmp" && sha256sum -c ieum-chain-linux-x86_64.sha256 >/dev/null)
  chmod +x "$bin"
  install -d -m 700 -o dev -g dev "$FOUNDATION_DIR"
  address="$(cd "$FOUNDATION_DIR" && sudo -u dev "$bin" account new --pq \
    --keystore-dir "$FOUNDATION_DIR/keystore" \
    --password-file "$FOUNDATION_DIR/account.password" | tail -1)"
  [[ "$address" == ieum1* ]] || die "재단 주소 생성 실패"
  echo "$address" > "$REPO/data/pq_foundation.pub"
  chmod 644 "$REPO/data/pq_foundation.pub"
  rm -rf "$tmp"
  echo "재단 PQ 주소: $address"
  echo "keystore·암호 파일: $FOUNDATION_DIR (외부 매체에 백업하세요. 저장소·대화에 올리지 마세요)"
fi

echo "== 2. 원장 스냅샷 (노드 RPC $RPC_HOST)"
RPC_HOST="$RPC_HOST" PORTS="${RPC_PORTS[*]}" OLD_FOUNDATION="$OLD_FOUNDATION" \
OUT="$REPO/data/pq_snapshot.json" python3 - <<'PY'
import json, os, urllib.request

host = os.environ["RPC_HOST"]
ports = os.environ["PORTS"].split()

def rpc(port, method, params=None):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params or []}).encode()
    req = urllib.request.Request(f"http://{host}:{port}", body, {"content-type": "application/json"})
    data = json.load(urllib.request.urlopen(req, timeout=10))
    if "error" in data:
        raise SystemExit(f"[중단] {method}: {data['error']}")
    return data["result"]

# 4노드가 같은 높이·해시인지 확인
tips = []
for port in ports:
    height = int(rpc(port, "eth_blockNumber"), 16)
    block = rpc(port, "eth_getBlockByNumber", [hex(height), False])
    tips.append((height, block["hash"], block.get("stateRoot")))
if len(set(tips)) != 1:
    raise SystemExit(f"[중단] 4노드 높이·해시가 다릅니다: {tips}")
height, block_hash, state_root = tips[0]
port = ports[0]
identity = rpc(port, "ieum_networkIdentity")

balances, offset = {}, 0
while True:
    page = rpc(port, "ieum_addressBalances", [offset, 1000])
    for entry in page["accounts"]:
        balances[entry["address"]] = int(entry["balance"])
    offset += len(page["accounts"])
    if not page["accounts"] or offset >= int(page["total"]):
        break

nonces = {}
for number in range(1, height + 1):
    block = rpc(port, "eth_getBlockByNumber", [hex(number), True])
    for tx in block["transactions"]:
        sender, nonce = tx["from"], int(tx["nonce"], 16)
        nonces[sender] = max(nonces.get(sender, 0), nonce + 1)

supply = rpc(port, "ieum_supplyStatus")
total = sum(balances.values())
if total != int(supply["Bal_All"]):
    raise SystemExit(f"[중단] 잔액 합계 {total} != Bal_All {supply['Bal_All']}")
staking = rpc(port, "ieum_stakingStatus", [])
snapshot = {
    "chainId": int(identity["chainId"]),
    "genesisHash": identity["genesisHash"],
    "height": height,
    "blockHash": block_hash,
    "stateRoot": state_root,
    "totalBalance": str(total),
    "stakingLocked": supply.get("stakingLocked"),
    "delegations": len(staking.get("delegations", [])),
    "oldFoundation": os.environ["OLD_FOUNDATION"],
    "balances": [[a, str(b)] for a, b in sorted(balances.items())],
    "nonces": [[a, n] for a, n in sorted(nonces.items())],
}
with open(os.environ["OUT"], "w") as f:
    json.dump(snapshot, f, indent=1)
print(f"높이 {height} · 주소 {len(balances)}개 · nonce {len(nonces)}개 · 합계 {total} wei")
print(f"위임 {snapshot['delegations']}건 · 스테이킹 잠금 {snapshot['stakingLocked']}")
PY
chmod 644 "$REPO/data/pq_snapshot.json"
echo "저장: $REPO/data/pq_snapshot.json , $REPO/data/pq_foundation.pub"
