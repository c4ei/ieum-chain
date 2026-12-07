//! 노드 간 QUIC/TLS 1.3 핸드셰이크가 양자내성 하이브리드 키 교환을 쓰는지 확인합니다.
use libp2p::identity::Keypair;
use libp2p::tls::{IEUM_PQ_KEY_EXCHANGE, make_client_config, make_server_config};
use rustls::{ClientConnection, NamedGroup, ServerConnection};
use std::sync::Arc;

fn handshake(
    client_config: rustls::ClientConfig,
    server_config: rustls::ServerConfig,
) -> (ClientConnection, ServerConnection) {
    let name = rustls::pki_types::ServerName::try_from("l").unwrap();
    let mut client = ClientConnection::new(Arc::new(client_config), name).unwrap();
    let mut server = ServerConnection::new(Arc::new(server_config)).unwrap();
    for _ in 0..10 {
        let mut buffer = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut buffer).unwrap();
        }
        let mut slice = buffer.as_slice();
        while !slice.is_empty() {
            server.read_tls(&mut slice).unwrap();
        }
        server.process_new_packets().unwrap();
        let mut buffer = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut buffer).unwrap();
        }
        let mut slice = buffer.as_slice();
        while !slice.is_empty() {
            client.read_tls(&mut slice).unwrap();
        }
        client.process_new_packets().unwrap();
        if !client.is_handshaking() && !server.is_handshaking() {
            break;
        }
    }
    assert!(!client.is_handshaking() && !server.is_handshaking());
    (client, server)
}

#[test]
fn libp2p_tls_negotiates_x25519_mlkem768() {
    assert_eq!(IEUM_PQ_KEY_EXCHANGE, "X25519MLKEM768");
    let client_key = Keypair::generate_ed25519();
    let server_key = Keypair::generate_ed25519();
    let (client, server) = handshake(
        make_client_config(&client_key, Some(server_key.public().to_peer_id())).unwrap(),
        make_server_config(&server_key).unwrap(),
    );
    for group in [
        client.negotiated_key_exchange_group().unwrap().name(),
        server.negotiated_key_exchange_group().unwrap().name(),
    ] {
        assert_eq!(group, NamedGroup::X25519MLKEM768);
    }
}

#[test]
fn old_x25519_only_peer_still_connects() {
    let client_key = Keypair::generate_ed25519();
    let server_key = Keypair::generate_ed25519();
    let mut old_server = make_server_config(&server_key).unwrap();
    // 패치 전 노드처럼 X25519만 지원하는 서버를 흉내 냅니다.
    let mut provider = rustls::crypto::ring::default_provider();
    provider.cipher_suites = old_server.crypto_provider().cipher_suites.clone();
    provider.kx_groups = vec![rustls::crypto::ring::kx_group::X25519];
    let resolver = old_server.cert_resolver.clone();
    old_server = rustls::ServerConfig::builder_with_provider(provider.into())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    old_server.alpn_protocols = vec![b"libp2p".to_vec()];
    let (client, _) = handshake(
        make_client_config(&client_key, Some(server_key.public().to_peer_id())).unwrap(),
        old_server,
    );
    assert_eq!(
        client.negotiated_key_exchange_group().unwrap().name(),
        NamedGroup::X25519
    );
}

/// 릴레이 회선처럼 QUIC이 아닌 스트림 위에서도 libp2p TLS 업그레이드가 연결·인증되는지 확인합니다.
#[tokio::test]
async fn tls_upgrade_over_stream_transport_authenticates_peers() {
    use futures::StreamExt;
    use libp2p::core::transport::{DialOpts, ListenerId, MemoryTransport, PortUse, TransportEvent};
    use libp2p::core::{Endpoint, Transport, upgrade::Version};

    fn transport(
        key: &Keypair,
    ) -> libp2p::core::transport::Boxed<(libp2p::PeerId, libp2p::core::muxing::StreamMuxerBox)>
    {
        MemoryTransport::default()
            .upgrade(Version::V1)
            .authenticate(libp2p::tls::Config::new(key).unwrap())
            .multiplex(libp2p::yamux::Config::default())
            .boxed()
    }
    let (server_key, client_key) = (Keypair::generate_ed25519(), Keypair::generate_ed25519());
    let mut server = transport(&server_key);
    let mut client = transport(&client_key);
    let addr: libp2p::Multiaddr = format!(
        "/memory/{}",
        rand_core::RngCore::next_u64(&mut rand_core::OsRng) | 1
    )
    .parse()
    .unwrap();
    server.listen_on(ListenerId::next(), addr.clone()).unwrap();
    let dial = client
        .dial(
            addr,
            DialOpts {
                role: Endpoint::Dialer,
                port_use: PortUse::New,
            },
        )
        .unwrap();
    let accept = async {
        loop {
            if let TransportEvent::Incoming { upgrade, .. } = server.select_next_some().await {
                return upgrade.await.unwrap();
            }
        }
    };
    let ((seen_by_client, _), (seen_by_server, _)) =
        futures::join!(async { dial.await.unwrap() }, accept);
    assert_eq!(seen_by_client, server_key.public().to_peer_id());
    assert_eq!(seen_by_server, client_key.public().to_peer_id());
}
