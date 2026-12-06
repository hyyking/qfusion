use super::{
    FREEPLAY_SCRIPT, GametypeWire, LossProfile, SyntheticWorld, VirtualNet,
    encode_client_handshake, test_match,
};
use qf_protocol::codec::decode_header;
use qf_protocol::messages::handshake::{HandshakeMsg, RejectReason, decode_handshake};
use qf_protocol::{
    BoundedDatagram, MonoTime, ProtocolError,
    types::{HEADER_LEN, MAX_DATAGRAM},
};
use qf_server::net::ServerCore;

const NONCE: u64 = 0x1020_3040_5060_7080;

fn server() -> ServerCore {
    VirtualNet::new(
        test_match(FREEPLAY_SCRIPT, &[], &[], SyntheticWorld::default(), 1),
        1,
        LossProfile::CLEAN,
        false,
        GametypeWire::Freeplay,
    )
    .core
}

fn legacy_hello(version: u8, name: &str) -> Vec<u8> {
    let mut bytes = encode_client_handshake(&HandshakeMsg::Hello {
        client_nonce: NONCE,
        version,
        name: name.into(),
    });
    bytes[4] = version;
    bytes
}

fn reply(core: &mut ServerCore, request: &[u8]) -> Option<BoundedDatagram> {
    let addr = "127.0.0.1:31000".parse().unwrap();
    core.handle_datagram(MonoTime::ZERO, addr, request).unwrap();
    core.poll_transmit(MonoTime::ZERO).unwrap().map(|packet| {
        assert_eq!(packet.addr, addr);
        packet.datagram
    })
}

#[test]
fn legacy_hello_gets_readable_version_rejection_without_amplification() {
    let mut core = server();
    let request = legacy_hello(2, "legacy-client-name-long-enough");
    let response = reply(&mut core, &request).unwrap();
    let bytes = response.as_slice();
    assert!(bytes.len() <= request.len());
    assert!(bytes.len() <= MAX_DATAGRAM);
    assert_eq!(
        usize::from(u16::from_be_bytes([bytes[6], bytes[7]])),
        bytes.len() - HEADER_LEN
    );
    let short_request = legacy_hello(2, "player");
    let short_reply = reply(&mut core, &short_request).unwrap();
    assert_eq!(short_reply.as_slice().len(), short_request.len());
    assert_eq!(
        decode_handshake(&short_reply.as_slice()[HEADER_LEN..]).unwrap(),
        HandshakeMsg::ConnectRejected {
            client_nonce: NONCE,
            reason: RejectReason::VersionMismatch,
            message: "Use v6".into(),
        }
    );
    assert_eq!(bytes[4], 2);
    assert_eq!(
        decode_header(bytes),
        Err(ProtocolError::UnsupportedVersion(2))
    );
    assert_eq!(
        decode_handshake(&bytes[HEADER_LEN..]).unwrap(),
        HandshakeMsg::ConnectRejected {
            client_nonce: NONCE,
            reason: RejectReason::VersionMismatch,
            message: "Server requires QFNP v6".into(),
        }
    );

    let mut malformed = legacy_hello(2, "bad-length");
    malformed[HEADER_LEN + 10..HEADER_LEN + 12].copy_from_slice(&0_u16.to_be_bytes());
    assert!(reply(&mut core, &malformed).is_none());
    let mut invalid_token = legacy_hello(2, "valid-name");
    invalid_token[20..24].copy_from_slice(&1_u32.to_be_bytes());
    assert!(reply(&mut core, &invalid_token).is_none());
}

#[test]
fn legacy_v3_and_v4_hellos_get_v6_version_rejection() {
    let mut core = server();
    for version in [3, 4] {
        let request = legacy_hello(version, "v3-client-name-long-enough");
        let response = reply(&mut core, &request).unwrap();
        assert!(response.as_slice().len() <= request.len());
        assert_eq!(response.as_slice()[4], version);
        assert_eq!(
            decode_handshake(&response.as_slice()[HEADER_LEN..]).unwrap(),
            HandshakeMsg::ConnectRejected {
                client_nonce: NONCE,
                reason: RejectReason::VersionMismatch,
                message: "Server requires QFNP v6".into(),
            }
        );
    }
}
