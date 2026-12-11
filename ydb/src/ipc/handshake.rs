//! The hub's side of the first message of a connection (docs/ipc-design.md,
//! "Session handshake"): read the `hello`, enter the peer in the directory and
//! answer with `welcome`, or refuse with `error`.

use super::directory::Directory;
use super::session::{
    negotiate, ErrorCode, Failure, HubConfig, Session, Welcome, HANDSHAKE_MAX_FRAME,
};
use super::transport::Remote;
use super::wire::Limits;

/// What the hub does with the first message of a connection.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Accepted {
    /// The peer is in the directory; send `reply` (a `welcome`).
    Welcome { reply: String, welcome: Welcome },
    /// Send `reply` (an `error`) and close the connection.
    Refused { reply: String, failure: Failure },
}

fn refuse(failure: Failure) -> Accepted {
    Accepted::Refused {
        reply: Session::Error(failure.clone()).to_text(),
        failure,
    }
}

/// Handle the first message of a connection. Before the handshake only
/// [`HANDSHAKE_MAX_FRAME`] bytes are accepted and only a `hello` is a valid
/// first message.
pub(crate) fn accept(
    first: &[u8],
    hub: &HubConfig,
    dir: &mut Directory,
    remote: Remote,
) -> Accepted {
    if first.len() > HANDSHAKE_MAX_FRAME {
        return refuse(Failure::new(
            ErrorCode::BadHello,
            "the first message is too large",
        ));
    }
    let Ok(text) = std::str::from_utf8(first) else {
        return refuse(Failure::new(
            ErrorCode::BadHello,
            "the first message is not UTF-8",
        ));
    };
    let limits = Limits {
        bytes: HANDSHAKE_MAX_FRAME,
        ..Limits::default()
    };
    let hello = match Session::from_text(text, &limits) {
        Ok(Session::Hello(h)) => h,
        Ok(_) => {
            return refuse(Failure::new(
                ErrorCode::BadHello,
                "the first message must be hello",
            ))
        }
        Err(e) => {
            // Whatever is wrong with the text, the peer has not said hello.
            return refuse(Failure::new(ErrorCode::BadHello, e.message));
        }
    };
    let lease = hello.lease_ms.unwrap_or(hub.lease_default_ms);
    let id = match dir.add(&hello.name, hello.roles.clone(), lease, remote) {
        Ok(id) => id,
        Err(e) => return refuse(Failure::new(ErrorCode::BadHello, e)),
    };
    match negotiate(&hello, hub, &id) {
        Ok(welcome) => {
            // Keep the lease the hub settled on, not the one asked for.
            dir.set_lease(&id, welcome.lease_ms);
            Accepted::Welcome {
                reply: Session::Welcome(welcome.clone()).to_text(),
                welcome,
            }
        }
        Err(failure) => {
            dir.remove(&id);
            refuse(failure)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::session::{Hello, Range, Role};
    use crate::ipc::transport::{Channel, Limits as TLimits, Queued, StreamChannel};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn remote() -> Remote {
        Remote {
            transport: "unix",
            address: "unix".into(),
            credentials: None,
        }
    }

    fn hello(name: &str) -> Hello {
        Hello {
            proto: Range { min: 1, max: 1 },
            name: name.into(),
            roles: vec![Role::Provider],
            codecs: vec!["yaml".into()],
            lease_ms: Some(10),
            max_frame: 1 << 20,
            features: vec![],
        }
    }

    #[test]
    fn a_good_hello_enters_the_directory_and_gets_a_welcome() {
        let mut dir = Directory::new();
        let text = Session::Hello(hello("fan")).to_text();
        let Accepted::Welcome { reply, welcome } =
            accept(text.as_bytes(), &HubConfig::default(), &mut dir, remote())
        else {
            panic!("refused");
        };
        assert_eq!(dir.len(), 1);
        let rec = dir.get(&welcome.peer_id).unwrap();
        assert_eq!(rec.name, "fan");
        // The directory keeps the lease the hub chose (10 ms was raised to the minimum).
        assert_eq!(rec.lease_ms, 1_000);
        assert_eq!(welcome.lease_ms, 1_000);
        assert_eq!(
            Session::from_text(&reply, &Default::default()).unwrap(),
            Session::Welcome(welcome)
        );
    }

    #[test]
    fn two_peers_with_one_name_both_join() {
        let mut dir = Directory::new();
        let text = Session::Hello(hello("fan")).to_text();
        for _ in 0..2 {
            assert!(matches!(
                accept(text.as_bytes(), &HubConfig::default(), &mut dir, remote()),
                Accepted::Welcome { .. }
            ));
        }
        assert_eq!(dir.find_by_name("fan").len(), 2);
    }

    fn refused(first: &[u8], hub: &HubConfig) -> (ErrorCode, Directory) {
        let mut dir = Directory::new();
        match accept(first, hub, &mut dir, remote()) {
            Accepted::Refused { reply, failure } => {
                assert_eq!(dir.len(), 0, "a refused peer is not in the directory");
                // The reply is a valid error message with the same code.
                match Session::from_text(&reply, &Default::default()).unwrap() {
                    Session::Error(e) => assert_eq!(e, failure),
                    other => panic!("{other:?}"),
                }
                (failure.code, dir)
            }
            Accepted::Welcome { .. } => panic!("accepted"),
        }
    }

    #[test]
    fn a_first_message_that_is_not_a_good_hello_is_refused() {
        let hub = HubConfig::default();
        assert_eq!(refused(b"type: ping\n", &hub).0, ErrorCode::BadHello);
        assert_eq!(refused(b"type: welcome\n", &hub).0, ErrorCode::BadHello);
        assert_eq!(refused(b"hello there", &hub).0, ErrorCode::BadHello);
        assert_eq!(refused(&[0xff, 0xfe, 0x00], &hub).0, ErrorCode::BadHello);
        assert_eq!(refused(b"", &hub).0, ErrorCode::BadHello);
        assert_eq!(
            refused(b"type: hello\nname: x\n", &hub).0,
            ErrorCode::BadHello
        );
        let big = vec![b'#'; HANDSHAKE_MAX_FRAME + 1];
        assert_eq!(refused(&big, &hub).0, ErrorCode::BadHello);
        let nameless = Session::Hello(hello("")).to_text();
        assert_eq!(refused(nameless.as_bytes(), &hub).0, ErrorCode::BadHello);
    }

    #[test]
    fn a_version_or_codec_the_hub_does_not_have_is_refused() {
        let hub = HubConfig {
            proto: Range { min: 2, max: 3 },
            ..HubConfig::default()
        };
        let text = Session::Hello(hello("fan")).to_text();
        assert_eq!(
            refused(text.as_bytes(), &hub).0,
            ErrorCode::UnsupportedVersion
        );
        let mut h = hello("fan");
        h.codecs = vec!["cbor".into()];
        let text = Session::Hello(h).to_text();
        assert_eq!(
            refused(text.as_bytes(), &HubConfig::default()).0,
            ErrorCode::NoCommonCodec
        );
    }

    #[test]
    fn the_handshake_works_over_a_real_channel() {
        let (a, b) = mio::net::UnixStream::pair().unwrap();
        let mut peer = StreamChannel::new(a, remote(), TLimits::default());
        let mut hub_side = StreamChannel::new(b, remote(), TLimits::default());
        let mut dir = Directory::new();

        let wire = |s: Session| -> Arc<[u8]> { s.to_text().into_bytes().into() };
        let read = |ch: &mut StreamChannel<mio::net::UnixStream>| -> Vec<u8> {
            let mut out = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(5);
            while out.is_empty() {
                assert!(Instant::now() < deadline, "no message");
                let _ = ch.receive(&mut out);
                std::thread::sleep(Duration::from_millis(1));
            }
            out.remove(0)
        };

        assert_eq!(
            peer.send(wire(Session::Hello(hello("fan")))).unwrap(),
            Queued::Ok
        );
        peer.flush().unwrap();
        let first = read(&mut hub_side);
        let Accepted::Welcome { reply, welcome } =
            accept(&first, &HubConfig::default(), &mut dir, remote())
        else {
            panic!("refused");
        };
        hub_side.send(reply.into_bytes().into()).unwrap();
        hub_side.flush().unwrap();

        let got = read(&mut peer);
        let Session::Welcome(w) =
            Session::from_text(std::str::from_utf8(&got).unwrap(), &Default::default()).unwrap()
        else {
            panic!("not a welcome");
        };
        assert_eq!(w, welcome);
        assert!(w.peer_id.starts_with("fan."));
        // The peer can now be found by its name.
        assert_eq!(dir.find_one("fan").unwrap().id, w.peer_id);
    }
}
