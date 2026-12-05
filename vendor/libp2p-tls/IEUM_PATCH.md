# IEUM 패치본 libp2p-tls 0.6.2

원본: https://github.com/libp2p/rust-libp2p (MIT License, Copyright Protocol Labs 외)

변경 사항
- `src/pq_kx.rs` 추가: TLS 1.3 X25519MLKEM768 하이브리드 키 교환(FIPS 203 ML-KEM-768 + X25519, 순수 Rust libcrux-ml-kem)
- `src/lib.rs`: 클라이언트·서버 설정의 `kx_groups`를 [X25519MLKEM768, X25519] 순서로 지정
- 테스트·개발 의존성 제거(저장소 크기 절감)

상대가 X25519MLKEM768을 모르면 rustls가 X25519로 자동 협상하므로 기존 노드와 호환됩니다.
업스트림이 PQ 키 교환을 지원하면 이 패치를 제거하고 `Cargo.toml`의 `[patch.crates-io]`를 지웁니다.
