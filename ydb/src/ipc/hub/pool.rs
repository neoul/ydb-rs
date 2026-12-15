//! Threads that do jobs for the hub (docs/hub-threads-design.md, "Jobs").
//!
//! The thread of the hub has the sockets and the state. It gives three kinds of work to
//! the threads of the pool: read the YAML of a message, write the YAML of some messages,
//! and write the records of the saved datastores. Each thread takes the next job that
//! waits, so no connection belongs to a thread.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use mio::Waker;

use super::persist::{write_batch, Job, Written};
use super::{read_message, Make};
use crate::ipc::message::Message;
use crate::ipc::session::ErrorCode;

/// A job. `seq` is the place of its result in the order of its connection.
pub(super) enum Work {
    /// Read a message after the handshake. `limit` is the largest message.
    Read {
        conn: u64,
        seq: u64,
        bytes: Vec<u8>,
        limit: usize,
    },
    /// Make the bytes of some messages.
    Make { conn: u64, seq: u64, make: Make },
    /// Write the records of the saved datastores.
    Save(Vec<Job>),
}

/// The result of a job.
pub(super) enum Done {
    Read {
        conn: u64,
        seq: u64,
        read: Result<Message, (ErrorCode, String)>,
    },
    Made {
        conn: u64,
        seq: u64,
        bytes: Vec<Arc<[u8]>>,
    },
    Saved(Vec<Written>),
}

pub(super) struct Pool {
    work: Option<Sender<Work>>,
    done: Receiver<Done>,
    threads: Vec<JoinHandle<()>>,
}

impl Pool {
    /// Start `count` threads. Each wakes `hub` after a job.
    pub(super) fn start(count: usize, hub: &Arc<Waker>) -> io::Result<Pool> {
        let (work, todo) = channel::<Work>();
        let todo = Arc::new(Mutex::new(todo));
        let (tell, done) = channel();
        // the datastores with a write that failed
        let broken = Arc::new(Mutex::new(HashSet::new()));
        let mut threads = Vec::new();
        for n in 0..count {
            let (todo, tell, hub, broken) =
                (todo.clone(), tell.clone(), hub.clone(), broken.clone());
            let run = move || loop {
                // the lock is free while the thread does the job
                let next = todo.lock().map(|t| t.recv());
                let Ok(Ok(work)) = next else { return };
                let done = match work {
                    Work::Read {
                        conn,
                        seq,
                        bytes,
                        limit,
                    } => Done::Read {
                        conn,
                        seq,
                        read: read_message(&bytes, limit),
                    },
                    Work::Make { conn, seq, make } => Done::Made {
                        conn,
                        seq,
                        bytes: make(),
                    },
                    Work::Save(jobs) => match broken.lock() {
                        Ok(mut broken) => Done::Saved(write_batch(&mut broken, jobs)),
                        Err(_) => return,
                    },
                };
                if tell.send(done).is_err() {
                    return;
                }
                let _ = hub.wake();
            };
            let thread = std::thread::Builder::new()
                .name(format!("ydb-hub-job-{n}"))
                .spawn(run)?;
            threads.push(thread);
        }
        Ok(Pool {
            work: Some(work),
            done,
            threads,
        })
    }

    pub(super) fn give(&self, work: Work) {
        if let Some(w) = &self.work {
            let _ = w.send(work);
        }
    }

    /// The next result, if one waits.
    pub(super) fn done(&self) -> Option<Done> {
        self.done.try_recv().ok()
    }
}

impl Drop for Pool {
    /// Wait until the threads did the jobs that wait.
    fn drop(&mut self) {
        self.work = None;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// The things of one connection in one direction, in their order. A job makes some of
/// them, and the jobs do not end in their order.
pub(super) struct Lane<T> {
    /// The place of the next new thing.
    next: u64,
    /// The place of the next thing to take.
    expect: u64,
    ready: BTreeMap<u64, T>,
}

impl<T> Default for Lane<T> {
    fn default() -> Self {
        Lane {
            next: 0,
            expect: 0,
            ready: BTreeMap::new(),
        }
    }
}

impl<T> Lane<T> {
    /// A place for a thing that is not ready.
    pub(super) fn place(&mut self) -> u64 {
        self.next += 1;
        self.next - 1
    }

    /// The thing of the place `seq` is ready.
    pub(super) fn put(&mut self, seq: u64, thing: T) {
        self.ready.insert(seq, thing);
    }

    /// A new thing that is ready.
    pub(super) fn add(&mut self, thing: T) {
        let seq = self.place();
        self.put(seq, thing);
    }

    /// The next thing, if it is ready.
    pub(super) fn take(&mut self) -> Option<T> {
        let thing = self.ready.remove(&self.expect)?;
        self.expect += 1;
        Some(thing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lane_gives_its_things_in_the_order_of_their_places() {
        let mut lane = Lane::default();
        let (a, b) = (lane.place(), lane.place());
        lane.add("c");
        // the job of the second place ends first
        lane.put(b, "b");
        assert_eq!(lane.take(), None);
        lane.put(a, "a");
        assert_eq!(lane.take(), Some("a"));
        assert_eq!(lane.take(), Some("b"));
        assert_eq!(lane.take(), Some("c"));
        assert_eq!(lane.take(), None);
    }

    #[test]
    fn a_lane_gives_nothing_before_the_first_thing_is_ready() {
        let mut lane = Lane::default();
        let first = lane.place();
        lane.add(2);
        assert_eq!(lane.take(), None);
        lane.put(first, 1);
        assert_eq!(lane.take(), Some(1));
    }

    #[test]
    fn the_pool_does_each_kind_of_job() {
        let poll = mio::Poll::new().unwrap();
        let waker = Arc::new(Waker::new(poll.registry(), mio::Token(0)).unwrap());
        let pool = Pool::start(2, &waker).unwrap();
        let op = crate::ipc::op::Operation::Get {
            datastore: "main".into(),
            path: "/a".into(),
        };
        let request = Message::Request {
            id: Some(1),
            from: None,
            op,
        };
        let bytes = request.to_bytes().to_vec();
        pool.give(Work::Read {
            conn: 3,
            seq: 0,
            bytes,
            limit: 1 << 20,
        });
        pool.give(Work::Read {
            conn: 3,
            seq: 1,
            bytes: b"\xff".to_vec(),
            limit: 1 << 20,
        });
        let make: Make = Box::new(|| vec![Arc::from(&b"made"[..])]);
        pool.give(Work::Make {
            conn: 4,
            seq: 7,
            make,
        });
        pool.give(Work::Save(Vec::new()));
        let (mut read, mut bad, mut made, mut saved) = (0, 0, 0, 0);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while read + bad + made + saved < 4 && std::time::Instant::now() < end {
            match pool.done() {
                Some(Done::Read {
                    conn: 3,
                    seq: 0,
                    read: r,
                }) => read += usize::from(r.is_ok()),
                Some(Done::Read {
                    conn: 3,
                    seq: 1,
                    read: r,
                }) => bad += usize::from(r.is_err()),
                Some(Done::Made {
                    conn: 4,
                    seq: 7,
                    bytes,
                }) => made += bytes.len(),
                Some(Done::Saved(w)) => saved += usize::from(w.is_empty()),
                Some(_) => panic!("another result"),
                None => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        }
        assert_eq!((read, bad, made, saved), (1, 1, 1, 1));
    }
}
