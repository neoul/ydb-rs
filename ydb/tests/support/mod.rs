//! What the tests of an owner share: the answer to the first `get`
//! of the hub, and the answer to the change of
//! another peer (docs/owner-load-design.md).
#![allow(dead_code)]

use std::time::{Duration, Instant};

use ydb::{Incoming, Peer, Registration};

/// Register `path` as an owner that has no data, and wait until the hub has its answer
/// to the first `get`. Then the path is open for the other peers.
pub fn own(p: &mut Peer, datastore: &str, path: &str, r: Registration) -> u64 {
    own_with(p, datastore, path, r, None)
}

/// [`own`] for an owner with `data`: one tree from the root, as YAML.
pub fn own_with(
    p: &mut Peer,
    datastore: &str,
    path: &str,
    r: Registration,
    data: Option<&str>,
) -> u64 {
    let reg = p.register(datastore, path, r).unwrap();
    assert_eq!(give(p, data), None);
    reg
}

/// Answer the next `get` of the hub with `data`, and wait for its result: the error of the
/// hub, if it did not take the data. The other events of that time are lost.
pub fn give(p: &mut Peer, data: Option<&str>) -> Option<(String, String)> {
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < end, "no result of the load");
        for i in p.poll(Duration::from_millis(20)).unwrap() {
            match i {
                Incoming::Get(get) => p.respond_get(&get, data).unwrap(),
                Incoming::LoadResult { error, .. } => return error.map(|e| (e.code, e.message)),
                _ => {}
            }
        }
    }
}

/// Run `write` of another peer. The owner `owner` gets the change as `check` and `apply`,
/// and it accepts or refuses each of them.
pub fn with_owner<T: Send>(owner: &mut Peer, accept: bool, write: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| {
        let t = s.spawn(write);
        while !t.is_finished() {
            for i in owner.poll(Duration::from_millis(10)).unwrap() {
                let (Incoming::Check(c) | Incoming::Apply(c)) = i else {
                    continue;
                };
                let done = match accept {
                    true => owner.respond(&c.request, None),
                    false => owner.respond_error(&c.request, "denied", "only the owner writes"),
                };
                done.unwrap();
            }
        }
        t.join().unwrap()
    })
}
