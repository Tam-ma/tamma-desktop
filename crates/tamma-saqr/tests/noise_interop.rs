//! Wire interoperability of the hand-written Noise IK against the `snow` reference
//! implementation (dev-only dependency), in both directions.
#![allow(clippy::disallowed_types)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use tamma_saqr::noise::{prologue, Initiator, Responder};
use tamma_saqr::util::random_bytes;
use x25519_dalek::{PublicKey, StaticSecret};

const NAME: &str = "Noise_IK_25519_ChaChaPoly_SHA256";

fn statik() -> (StaticSecret, [u8; 32]) {
    let s = StaticSecret::from(random_bytes::<32>());
    let p = PublicKey::from(&s).to_bytes();
    (s, p)
}

#[test]
fn saqr_initiator_talks_to_snow_responder() {
    let (host_s, host_p) = statik();
    let (dev_s, _) = statik();
    let pro = prologue("host_0123456789abcdef");
    let mut snow_r = snow::Builder::new(NAME.parse().unwrap())
        .local_private_key(&host_s.to_bytes())
        .unwrap()
        .prologue(&pro)
        .unwrap()
        .build_responder()
        .unwrap();
    let mut ours = Initiator::new(&dev_s, host_p, &pro);
    let m1 = ours.write_message1(b"pair me").unwrap();
    let mut buf = vec![0u8; 65_535];
    let n = snow_r.read_message(&m1, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"pair me");
    assert_eq!(
        snow_r.get_remote_static().unwrap(),
        PublicKey::from(&dev_s).as_bytes()
    );
    let n = snow_r.write_message(b"pending", &mut buf).unwrap();
    let (payload, mut t) = ours.read_message2(&buf[..n]).unwrap();
    assert_eq!(payload, b"pending");
    assert_eq!(snow_r.get_handshake_hash(), t.handshake_hash());
    let mut snow_t = snow_r.into_transport_mode().unwrap();
    let c = t.encrypt(b"device->host").unwrap();
    let n = snow_t.read_message(&c, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"device->host");
    let n = snow_t.write_message(b"host->device", &mut buf).unwrap();
    assert_eq!(t.decrypt(&buf[..n]).unwrap(), b"host->device");
}

#[test]
fn snow_initiator_talks_to_saqr_responder() {
    let (host_s, host_p) = statik();
    let (dev_s, dev_p) = statik();
    let pro = prologue("host_0123456789abcdef");
    let mut snow_i = snow::Builder::new(NAME.parse().unwrap())
        .local_private_key(&dev_s.to_bytes())
        .unwrap()
        .remote_public_key(&host_p)
        .unwrap()
        .prologue(&pro)
        .unwrap()
        .build_initiator()
        .unwrap();
    let mut buf = vec![0u8; 65_535];
    let n = snow_i.write_message(b"session please", &mut buf).unwrap();
    let mut ours = Responder::new(&host_s, &pro);
    let (payload, rs) = ours.read_message1(&buf[..n]).unwrap();
    assert_eq!((payload.as_slice(), rs), (&b"session please"[..], dev_p));
    let (m2, mut t) = ours.write_message2(b"granted").unwrap();
    let n = snow_i.read_message(&m2, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"granted");
    assert_eq!(snow_i.get_handshake_hash(), t.handshake_hash());
    let mut snow_t = snow_i.into_transport_mode().unwrap();
    for i in 0..3u8 {
        let n = snow_t.write_message(&[i; 100], &mut buf).unwrap();
        assert_eq!(t.decrypt(&buf[..n]).unwrap(), vec![i; 100]);
        let c = t.encrypt(&[i + 10; 50]).unwrap();
        let n = snow_t.read_message(&c, &mut buf).unwrap();
        assert_eq!(&buf[..n], &[i + 10; 50][..]);
    }
}
