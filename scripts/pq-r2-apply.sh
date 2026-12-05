#!/usr/bin/env bash
# R2 적용: 메인 노드 4대를 양자내성(PQ) 제네시스로 동시에 전환한다 (Docker, /opt/ieum-node1~4).
#
#   sudo bash scripts/pq-r2-apply.sh --check     바꾸지 않고 사전 점검만
#   sudo bash scripts/pq-r2-apply.sh             적용
#   sudo bash scripts/pq-r2-apply.sh --rollback  적용 전 상태(옛 제네시스·Ed25519 키·옛 이미지)로 복구
#
# 적용 순서
#   1. 4노드가 스냅샷(data/pq_snapshot.json) 높이·해시 그대로인지 확인 (그 뒤 새 블록이 생겼으면 중단)
#   2. Release 바이너리(sha256 확인)로 후보 이미지 빌드, 버전·PQ 제네시스 확인
#   3. 4노드 정지 → 노드별 백업(backups/pre-pq-<시각>) → 검증자 키 교체(Ed25519 보존) → 초기화 표시 갱신
#   4. 새 이미지로 4노드 동시 시작. 옛 원장은 바이너리가 data/ledger.pre-pq-genesis로 옮기고,
#      config/validators.json은 바이너리가 제네시스 검증자로 다시 만든다(옛 파일 보존).
#   5. 4노드 Genesis·버전·피어 확인. 실패하면 자동 롤백.
# 키 내용은 출력하지 않는다.
set -Eeuo pipefail

TARGET_VERSION="${TARGET_VERSION:-1.0.23.0}"
REPO="${REPO:-/home/dev/www/ieum-chain}"
STACK_DIR="${IEUM_STACK_DIR:-/opt/ieum-docker-four-node}"
COMPOSE_FILE="$STACK_DIR/compose.yml"
LATEST_IMAGE="ieum-chain-local:latest"
PRE_PQ_IMAGE="ieum-chain-local:pre-pq"
services=(node1 node2 node3 node4)
containers=(ieum-node1 ieum-node2 ieum-node3 ieum-node4)
rpc_ports=(8989 8990 8991 8992)
MODE="${1:-apply}"

die() { echo "[중단] $*" >&2; exit 1; }
step() { echo; echo "== $*"; }
[[ "${EUID}" -eq 0 ]] || die "sudo bash $0 로 실행하세요."
for c in curl docker python3 sha256sum; do command -v "$c" >/dev/null || die "$c 명령이 없습니다."; done
# shellcheck disable=SC1091
source "$STACK_DIR/.env"
RPC_HOST="${IEUM_RPC_HOST:?IEUM_RPC_HOST가 .env에 없습니다}"

rpc() {
  curl -fs --max-time 5 -H 'content-type: application/json' \
    --data "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$2\",\"params\":${3:-[]}}" \
    "http://$RPC_HOST:$1"
}
json_get() { python3 -c "import json,sys; d=json.load(sys.stdin).get('result') or {}; print(d$1)"; }

pq_id() { awk -v n="node$1" '$1==n {print $2}' "$REPO/data/pq_validators.pub"; }

rollback() {
  trap - ERR
  set +e
  step "롤백: 옛 제네시스·Ed25519 키·옛 이미지로 복구"
  docker compose -f "$COMPOSE_FILE" stop -t 30 "${services[@]}" || true
  for i in 1 2 3 4; do
    local node="/opt/ieum-node$i" backup
    backup="$(ls -d "$node"/backups/pre-pq-* 2>/dev/null | sort | tail -1 || true)"
    [[ -n "$backup" ]] || { echo "노드 $i: pre-pq 백업 없음, 건너뜀"; continue; }
    cp -p "$backup/consensus_signing.key" "$node/data/keys/consensus_signing.key"
    cp -p "$backup/.ieum-initialized" "$node/data/.ieum-initialized"
    cp -p "$backup/validators.json" "$node/config/validators.json"
    if [[ -d "$node/data/ledger.pre-pq-genesis" ]]; then
      [[ -d "$node/data/ledger" ]] && mv -n "$node/data/ledger" "$node/data/ledger.pq-failed-$(date +%s)"
      mv -n "$node/data/ledger.pre-pq-genesis" "$node/data/ledger"
    fi
    rm -f "$node/data/.ieum-mainnet-genesis-v1.0.23-pq-genesis-ledger"
    rm -f "$node/config/validators.pre-pq-genesis.json"
    echo "노드 $i 복구: $backup"
  done
  docker image inspect "$PRE_PQ_IMAGE" >/dev/null 2>&1 && docker tag "$PRE_PQ_IMAGE" "$LATEST_IMAGE"
  docker compose -f "$COMPOSE_FILE" up -d --force-recreate "${services[@]}"
  echo "롤백 완료. 4노드 높이·Genesis를 확인하세요."
}

if [[ "$MODE" == "--rollback" ]]; then rollback; exit 0; fi

step "1. 입력 파일과 스냅샷 높이 확인"
for f in pq_snapshot.json pq_validators.pub pq_foundation.pub; do
  [[ -s "$REPO/data/$f" ]] || die "$REPO/data/$f 없음"
done
read -r SNAP_HEIGHT SNAP_HASH OLD_GENESIS < <(python3 -c "
import json; s=json.load(open('$REPO/data/pq_snapshot.json'))
print(s['height'], s['blockHash'].lower(), s['genesisHash'].lower())")
for idx in 0 1 2 3; do
  port="${rpc_ports[$idx]}"
  height=$(( $(rpc "$port" eth_blockNumber | json_get "") ))
  hash="$(rpc "$port" eth_getBlockByNumber "[\"$(printf '0x%x' "$height")\",false]" | json_get "['hash']" | tr 'A-F' 'a-f')"
  [[ "$height" == "$SNAP_HEIGHT" && "$hash" == "$SNAP_HASH" ]] ||
    die "노드 $((idx + 1)) 높이 $height(스냅샷 $SNAP_HEIGHT) — 스냅샷 뒤 블록이 생겼습니다. prepare를 다시 실행해 새 제네시스가 필요합니다."
  [[ -s "/opt/ieum-node$((idx + 1))/data/keys/consensus_signing.pq.key" ]] || die "노드 $((idx + 1)) PQ 키 없음"
  [[ "$(pq_id $((idx + 1)))" == ieum1* ]] || die "노드 $((idx + 1)) PQ 공개 ID 없음"
done
echo "4노드 모두 높이 $SNAP_HEIGHT · $SNAP_HASH"

step "2. Release v$TARGET_VERSION 후보 이미지"
ctx="$(mktemp -d)"
trap 'rm -rf "$ctx"' EXIT
cp -- "$STACK_DIR/Dockerfile" "$STACK_DIR/entrypoint.sh" "$ctx/"
base="https://github.com/c4ei/ieum-chain/releases/download/v$TARGET_VERSION"
curl -fsSL --retry 3 -o "$ctx/ieum-chain-linux-x86_64" "$base/ieum-chain-linux-x86_64"
curl -fsSL --retry 3 -o "$ctx/ieum-chain-linux-x86_64.sha256" "$base/ieum-chain-linux-x86_64.sha256"
(cd "$ctx" && sha256sum -c ieum-chain-linux-x86_64.sha256 && chmod 755 ieum-chain-linux-x86_64)
for i in 1 2 3 4; do
  actual="$("$ctx/ieum-chain-linux-x86_64" validator-key public --key "/opt/ieum-node$i/data/keys/consensus_signing.pq.key")"
  [[ "$actual" == "$(pq_id "$i")" ]] || die "노드 $i PQ 키와 공개 ID가 다릅니다."
done
candidate="ieum-chain-local:candidate-$TARGET_VERSION"
docker build --pull -q -t "$candidate" "$ctx" >/dev/null
version="$(docker run --rm --entrypoint /image/ieum-chain "$candidate" --version | awk '{print $NF}')"
[[ "$version" == "$TARGET_VERSION" ]] || die "후보 이미지 버전 $version"
echo "후보 이미지: $candidate ($version), PQ 키 4개와 공개 ID 일치"

if [[ "$MODE" == "--check" ]]; then echo; echo "점검 통과. 적용하려면 옵션 없이 실행하세요."; exit 0; fi

step "3. 4노드 정지·백업·키 교체"
docker tag "$LATEST_IMAGE" "$PRE_PQ_IMAGE"
docker compose -f "$COMPOSE_FILE" stop -t 30 "${services[@]}"
trap 'echo "[오류] 적용 실패 → 자동 롤백"; rollback' ERR
stamp="$(date +%Y%m%d-%H%M%S)"
for i in 1 2 3 4; do
  node="/opt/ieum-node$i"
  backup="$node/backups/pre-pq-$stamp"
  mkdir -p "$backup"
  chmod 700 "$backup"
  cp -p "$node/data/keys/consensus_signing.key" "$backup/"
  cp -p "$node/data/.ieum-initialized" "$backup/"
  cp -p "$node/config/validators.json" "$backup/"
  cp -p "$node/config/upgrades.json" "$backup/" 2>/dev/null || true
  [[ -e "$node/data/keys/consensus_signing.ed25519.key" ]] ||
    cp -p "$node/data/keys/consensus_signing.key" "$node/data/keys/consensus_signing.ed25519.key"
  cp -p "$node/data/keys/consensus_signing.pq.key" "$node/data/keys/consensus_signing.key"
  ID="$(pq_id "$i")" MARKER="$node/data/.ieum-initialized" python3 - <<'PY'
import os
path = os.environ["MARKER"]
lines = open(path).read().splitlines()
lines = [f"validator_public_key={os.environ['ID']}" if l.startswith("validator_public_key=") else l for l in lines]
with open(path, "r+") as f:
    f.seek(0); f.write("\n".join(lines) + "\n"); f.truncate()
PY
  echo "노드 $i: 백업 $backup, 검증자 키 → ML-DSA-65"
done

step "4. 새 이미지로 4노드 동시 시작"
docker tag "$candidate" "$LATEST_IMAGE"
docker compose -f "$COMPOSE_FILE" up -d --force-recreate "${services[@]}"

step "5. 확인 (최대 3분)"
ok=false
for _ in $(seq 1 36); do
  sleep 5
  genesis_set=(); ready=0
  for idx in 0 1 2 3; do
    port="${rpc_ports[$idx]}"
    g="$(rpc "$port" ieum_networkIdentity | json_get "['genesisHash']" 2>/dev/null || true)"
    p="$(rpc "$port" ieum_nodeStatus | json_get "['peers']" 2>/dev/null || echo 0)"
    v="$(rpc "$port" ieum_protocolVersion | json_get "['nodeVersion']" 2>/dev/null || true)"
    [[ -n "$g" && "${p:-0}" -ge 2 && "${v//-/.}" == "$TARGET_VERSION" ]] && ready=$((ready + 1))
    genesis_set+=("${g,,}")
  done
  unique="$(printf '%s\n' "${genesis_set[@]}" | sort -u | wc -l)"
  echo "준비 $ready/4 · Genesis 종류 $unique"
  if [[ "$ready" == 4 && "$unique" == 1 && "${genesis_set[0]}" != "$OLD_GENESIS" ]]; then ok=true; break; fi
done
$ok || false
trap - ERR
echo
echo "PQ 제네시스 전환 완료: ${genesis_set[0]}"
echo "이전 체인 원장: /opt/ieum-nodeN/data/ledger.pre-pq-genesis · 키 백업: /opt/ieum-nodeN/backups/pre-pq-$stamp"
