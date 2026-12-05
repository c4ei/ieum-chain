#!/usr/bin/env bash
# R2 준비: 메인 검증자 4대용 ML-DSA-65 키를 각 노드 keys 폴더에 "새 파일"로 만든다.
# - 기존 consensus_signing.key, 실행 중인 노드, Docker 설정은 건드리지 않는다.
# - 개인키는 서버 밖으로 나가지 않는다. 공개 ID(ieum1…)만 OUT_PUB에 모은다.
# 사용: sudo bash scripts/pq-validator-keygen.sh
#       (이미 받은 바이너리가 있으면) sudo BIN=/경로/ieum-chain bash scripts/pq-validator-keygen.sh
set -euo pipefail

VERSION="${VERSION:-v1.0.22.0}"
BIN="${BIN:-}"
NODES="${NODES:-1 2 3 4}"
OUT_PUB="${OUT_PUB:-/home/dev/www/ieum-chain/data/pq_validators.pub}"
KEY_NAME="consensus_signing.pq.key"

if [[ -z "$BIN" ]]; then
  tmp="$(mktemp -d)"
  BIN="$tmp/ieum-chain-linux-x86_64"
  base="https://github.com/c4ei/ieum-chain/releases/download/$VERSION"
  curl -fsSL -o "$BIN" "$base/ieum-chain-linux-x86_64"
  curl -fsSL -o "$BIN.sha256" "$base/ieum-chain-linux-x86_64.sha256"
  (cd "$tmp" && sha256sum -c ieum-chain-linux-x86_64.sha256)
  chmod +x "$BIN"
fi

"$BIN" --version
if ! "$BIN" validator-key generate --help | grep -q -- '--pq'; then
  echo "이 바이너리는 --pq를 지원하지 않습니다. 1.0.22.0 이상이 필요합니다." >&2
  exit 1
fi

mkdir -p "$(dirname "$OUT_PUB")"
: > "$OUT_PUB.tmp"
for i in $NODES; do
  dir="/opt/ieum-node$i/data/keys"
  key="$dir/$KEY_NAME"
  if [[ ! -d "$dir" ]]; then
    echo "노드 $i: $dir 없음" >&2
    exit 1
  fi
  if [[ -e "$key" ]]; then
    echo "노드 $i: $KEY_NAME 이미 있음 → 새로 만들지 않고 공개 ID만 읽습니다."
  else
    "$BIN" validator-key generate --pq --output "$key" >/dev/null
    chown --reference="$dir/consensus_signing.key" "$key"
    chmod 600 "$key"
    echo "노드 $i: $KEY_NAME 생성"
  fi
  id="$("$BIN" validator-key public --key "$key")"
  [[ "$id" == ieum1* ]] || { echo "노드 $i: 공개 ID 형식 오류" >&2; exit 1; }
  echo "node$i $id" >> "$OUT_PUB.tmp"
done
mv "$OUT_PUB.tmp" "$OUT_PUB"
chmod 644 "$OUT_PUB"
echo "공개 ID 저장: $OUT_PUB"
cat "$OUT_PUB"
