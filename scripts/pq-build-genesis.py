#!/usr/bin/env python3
"""R2: 원장 스냅샷과 PQ 공개 ID로 양자내성 메인넷 제네시스(config/genesis.json)를 만든다.

입력(공개 정보만)
  data/pq_snapshot.json     scripts/pq-r2-prepare.sh 결과(잔액·nonce·이전 체인 정보)
  data/pq_validators.pub    "nodeN ieum1…" 4줄 (ML-DSA-65 검증자)
  data/pq_foundation.pub    ieum1… 재단 주소 (ML-DSA-44)

규칙
  - 잔액·nonce는 그대로 이월한다. 이전 재단(0x356456…) 잔액만 PQ 재단 주소로 옮기고 nonce는 남긴다.
  - 높이 1부터 프로토콜 v9(PQ 계정 허용, 기존 기능 전부 활성)을 제네시스에 고정한다. v10(일몰)은 넣지 않는다.
사용: python3 scripts/pq-build-genesis.py <genesis_time(unix초)> [출력경로]
"""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LEGACY_FOUNDATION = "0x356456ff1216b57a6f8891b195b42d296789b67d"


def main() -> None:
    genesis_time = int(sys.argv[1])
    out = Path(sys.argv[2]) if len(sys.argv) > 2 else ROOT / "config/genesis.json"
    snapshot = json.loads((ROOT / "data/pq_snapshot.json").read_text())
    validators = [
        line.split()[1]
        for line in (ROOT / "data/pq_validators.pub").read_text().splitlines()
        if line.strip()
    ]
    foundation = (ROOT / "data/pq_foundation.pub").read_text().strip()
    old = json.loads((ROOT / "config/genesis.json").read_text())

    assert snapshot["chainId"] == 21004, "메인넷 스냅샷이 아닙니다."
    assert len(validators) == 4 and all(v.startswith("ieum1") for v in validators)
    assert foundation.startswith("ieum1")
    assert genesis_time > old["genesis_time"]

    balances = {address: int(value) for address, value in snapshot["balances"]}
    moved = balances.pop(LEGACY_FOUNDATION, 0)
    assert moved > 0, "이전 재단 잔액이 스냅샷에 없습니다."
    assert foundation not in balances
    balances[foundation] = moved
    total = sum(balances.values())
    assert total == int(snapshot["totalBalance"]), "이월 전후 합계가 다릅니다."

    genesis = {
        "chain_id": 21004,
        "network_name": "ieum-mainnet",
        "genesis_time": genesis_time,
        "max_supply": old["max_supply"],
        "initial_balances": [[a, b] for a, b in sorted(balances.items()) if b > 0],
        "locked_addresses": [],
        "validators": [{"id": v, "voting_power": 100} for v in validators],
        "max_block_bytes": old["max_block_bytes"],
        "max_active_block_bytes": old["max_active_block_bytes"],
        "initial_nonces": [[a, n] for a, n in snapshot["nonces"] if n > 0],
        "upgrades": [
            {"name": "pq-genesis-v9", "activation_height": 1, "protocol_version": 9}
        ],
        "predecessor": {
            "genesis_hash": snapshot["genesisHash"].removeprefix("0x"),
            "height": snapshot["height"],
            "block_hash": snapshot["blockHash"].removeprefix("0x"),
            "state_root": (snapshot.get("stateRoot") or "").removeprefix("0x"),
        },
    }
    text = json.dumps(genesis, indent=2, ensure_ascii=False) + "\n"
    out.write_text(text)
    print(f"{out}: 주소 {len(genesis['initial_balances'])}개, nonce {len(genesis['initial_nonces'])}개, 합계 {total}")
    print(f"재단 {LEGACY_FOUNDATION} → {foundation}: {moved}")


if __name__ == "__main__":
    main()
