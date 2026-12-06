//! Ref moves (P7.B6): a stream's HEAD or refs moved — a commit, a
//! checkout, a fetch — heard on the VCS watcher's own channel. The
//! backend's listeners (the commit indexer, the branch reconciler, a
//! stream's git-refs snapshot take) subscribe here; the renderer hears
//! the same move as `OxplowEvent::VcsRefsChanged` on the UI push bus.
//! Backend work never listens to the in-memory event bus.
//!
//! The channel is bounded: a listener that falls behind loses moves, and
//! hears [`Moved::Missed`] instead — any stream may have moved. Every
//! listener's work is idempotent, so it does it as if its stream(s) did.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use oxplow_domain::StreamId;
use tokio::sync::broadcast;

use crate::events::{EventBus, OxplowEvent};

/// The channel. A cheap handle: clone it.
#[derive(Clone)]
pub struct RefMoves {
    tx: broadcast::Sender<StreamId>,
    /// A stream's index or working tree moved by a VCS write (stage,
    /// discard, …) without its refs moving.
    index_tx: broadcast::Sender<StreamId>,
    /// What each stream's next working-files relist needs to look at.
    working: Arc<Mutex<HashMap<StreamId, WorkingMove>>>,
    events: EventBus,
}

/// What a stream's working-files relist needs to look at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkingMove {
    /// Only these paths changed, as far as anyone heard.
    Paths(BTreeSet<String>),
    /// Anything may have: look at the whole tree.
    Full,
}

impl RefMoves {
    pub fn new(events: EventBus) -> Self {
        let (tx, _) = broadcast::channel(256);
        let (index_tx, _) = broadcast::channel(256);
        Self {
            tx,
            index_tx,
            working: Arc::default(),
            events,
        }
    }

    fn working(&self) -> std::sync::MutexGuard<'_, HashMap<StreamId, WorkingMove>> {
        self.working.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `paths` of `stream`'s working tree changed, and the watch heard all of
    /// it: a relist can look at them alone.
    pub fn paths_moved(&self, stream: StreamId, paths: impl IntoIterator<Item = String>) {
        {
            let mut working = self.working();
            let entry = working
                .entry(stream)
                .or_insert_with(|| WorkingMove::Paths(BTreeSet::new()));
            if let WorkingMove::Paths(held) = entry {
                held.extend(paths);
                if held.len() > crate::trees::MAX_PATHS_ASKED {
                    *entry = WorkingMove::Full;
                }
            }
        }
        let _ = self.index_tx.send(stream);
    }

    /// What `stream`'s next relist needs to look at, once: the whole tree
    /// unless only paths were heard of.
    pub fn take_working(&self, stream: StreamId) -> WorkingMove {
        self.working().remove(&stream).unwrap_or(WorkingMove::Full)
    }

    /// `stream`'s index or working tree changed through a VCS write (a
    /// stage, a discard), whether or not its refs moved: the backend that
    /// lists the working tree's files hears it here. The UI has
    /// `WorkspaceChanged` for these.
    pub fn index_moved(&self, stream: StreamId) {
        self.working().insert(stream, WorkingMove::Full);
        let _ = self.index_tx.send(stream);
    }

    /// The listener for [`Self::index_moved`].
    pub fn subscribe_index(&self) -> Listener {
        Listener {
            rx: self.index_tx.subscribe(),
        }
    }

    /// `stream`'s refs moved: the backend hears it here, the UI as
    /// `VcsRefsChanged`.
    pub fn moved(&self, stream: StreamId) {
        self.working().insert(stream, WorkingMove::Full);
        let _ = self.tx.send(stream);
        self.events
            .emit(OxplowEvent::VcsRefsChanged { stream_id: stream });
    }

    pub fn subscribe(&self) -> Listener {
        Listener {
            rx: self.tx.subscribe(),
        }
    }
}

/// What a [`Listener`] hears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// This stream's refs moved.
    Stream(StreamId),
    /// The listener fell behind and moves were dropped: any stream's refs
    /// may have moved.
    Missed,
}

impl Moved {
    /// Whether `stream`'s refs may have moved.
    pub fn may_concern(self, stream: StreamId) -> bool {
        match self {
            Moved::Stream(s) => s == stream,
            Moved::Missed => true,
        }
    }
}

/// One listener's end of the channel.
pub struct Listener {
    rx: broadcast::Receiver<StreamId>,
}

impl Listener {
    /// The moves already waiting, without waiting for more.
    pub fn pending(&mut self) -> Vec<Moved> {
        let mut out = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(stream) => out.push(Moved::Stream(stream)),
                Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "a ref-moves listener fell behind");
                    out.push(Moved::Missed);
                }
                Err(_) => return out,
            }
        }
    }

    /// The next burst: waits for a move, then takes what else is already
    /// waiting (one commit is heard once per stream watching the
    /// repository). `false` once the channel closes.
    pub async fn burst(&mut self) -> bool {
        if self.recv().await.is_none() {
            return false;
        }
        self.pending();
        true
    }

    /// The next move; `None` once the channel closes.
    pub async fn recv(&mut self) -> Option<Moved> {
        match self.rx.recv().await {
            Ok(stream) => Some(Moved::Stream(stream)),
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                tracing::warn!(skipped, "a ref-moves listener fell behind");
                Some(Moved::Missed)
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Paths accumulate until taken; anything that isn't a heard path makes
    /// the next relist look at everything, and stays that way until taken.
    #[test]
    fn a_relist_looks_at_paths_only_when_only_paths_were_heard() {
        let moves = RefMoves::new(EventBus::new());
        let stream = StreamId::new(1);
        let set = |p: &[&str]| WorkingMove::Paths(p.iter().map(|p| p.to_string()).collect());
        assert_eq!(
            moves.take_working(stream),
            WorkingMove::Full,
            "nothing heard"
        );

        moves.paths_moved(stream, ["a".to_string()]);
        moves.paths_moved(stream, ["b".to_string()]);
        assert_eq!(moves.take_working(stream), set(&["a", "b"]));
        assert_eq!(moves.take_working(stream), WorkingMove::Full, "once");

        moves.paths_moved(stream, ["a".to_string()]);
        moves.index_moved(stream);
        moves.paths_moved(stream, ["b".to_string()]);
        assert_eq!(moves.take_working(stream), WorkingMove::Full, "a VCS write");

        moves.paths_moved(stream, ["a".to_string()]);
        moves.moved(stream);
        assert_eq!(moves.take_working(stream), WorkingMove::Full, "refs moved");

        moves.paths_moved(
            stream,
            (0..=crate::trees::MAX_PATHS_ASKED).map(|i| i.to_string()),
        );
        assert_eq!(moves.take_working(stream), WorkingMove::Full, "too many");
    }

    /// One commit is announced by each of N streams' watches: a listener
    /// that does a full refresh per move would do it N times. A burst takes
    /// them all.
    #[tokio::test]
    async fn a_burst_takes_every_move_already_waiting() {
        let moves = RefMoves::new(EventBus::new());
        let mut rx = moves.subscribe();
        for stream in 1..=3 {
            moves.moved(StreamId::new(stream));
        }
        assert!(rx.burst().await);
        assert!(rx.pending().is_empty(), "the burst took them all");
        drop(moves);
        assert!(!rx.burst().await, "closed");
    }

    #[tokio::test]
    async fn a_move_reaches_its_listeners_and_the_ui() {
        let bus = EventBus::new();
        let mut ui = bus.subscribe_ui();
        let moves = RefMoves::new(bus);
        let mut rx = moves.subscribe();
        moves.moved(StreamId::new(3));
        assert_eq!(rx.recv().await, Some(Moved::Stream(StreamId::new(3))));
        assert!(matches!(
            ui.try_recv().unwrap(),
            OxplowEvent::VcsRefsChanged { stream_id } if stream_id == StreamId::new(3)
        ));
    }

    /// P7 review: a listener that fell behind hears that it
    /// missed moves — which may concern any stream — then the rest.
    #[tokio::test]
    async fn a_listener_that_fell_behind_hears_it_missed_moves() {
        let moves = RefMoves::new(EventBus::new());
        let mut rx = moves.subscribe();
        for _ in 0..300 {
            moves.moved(StreamId::new(1));
        }
        let missed = rx.recv().await.unwrap();
        assert_eq!(missed, Moved::Missed);
        assert!(missed.may_concern(StreamId::new(7)));
        assert_eq!(rx.recv().await, Some(Moved::Stream(StreamId::new(1))));
    }
}
