//! BoundServer は書込みを切り離し、ルーターには接続元 (ConnectInfo) を渡す。
//! 待受ごとに I/O の寿命を記録し、DB 登録だけが切断を購読する。
//! 他の書込みの切り離し・終了待ち・接続元の値には手を加えない。
use axum::{serve::Listener, Extension, Router};
use banto_server::{WriteBudget, WriteLedger};
use std::{
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::watch,
};

// 切り離し済みでまだハンドラに届いていない旧要求を、新しい同一 peer に
// 結びつけない。台帳が空になるまで退役済みの peer を保持し、上限時は
// 次に空になるまで新規接続での DB 登録だけを拒否する。
const MAX_RETIRED: usize = 4096;

#[derive(Default)]
struct State {
    budget: Option<WriteBudget>,
    live: HashMap<SocketAddr, Peer>,
    retired: HashSet<SocketAddr>,
    severed: bool,
}

struct Peer {
    count: usize,
    open: Option<watch::Sender<()>>,
}

#[derive(Clone, Default)]
pub(crate) struct Connections(Arc<Mutex<State>>);

impl Connections {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn listener<L>(&self, inner: L) -> Tracked<L> {
        Tracked {
            inner,
            connections: self.clone(),
        }
    }

    pub(crate) fn attach(&self, app: Router, writes: &WriteLedger) -> Router {
        self.state().budget = Some(writes.budget());
        app.layer(Extension(self.clone()))
    }

    pub(crate) fn subscribe(&self, peer: SocketAddr) -> Option<watch::Receiver<()>> {
        self.state()
            .live
            .get(&peer)?
            .open
            .as_ref()
            .map(watch::Sender::subscribe)
    }

    pub(crate) fn sever(&self) {
        let mut state = self.state();
        state.severed = true;
        state.live.clear();
    }

    fn register(&self, peer: SocketAddr) {
        let mut state = self.state();
        if state.severed {
            return;
        }
        if let Some(active) = state.live.get_mut(&peer) {
            // 同じ接続元を同時に持つ場合はどちらの接続か判別できない。
            active.open = None;
            active.count += 1;
            return;
        }
        if !state.retired.is_empty()
            && state
                .budget
                .as_ref()
                .is_some_and(|budget| budget.running() == 0)
        {
            state.retired.clear();
        }
        let known = state.retired.len() < MAX_RETIRED && !state.retired.contains(&peer);
        state.live.insert(
            peer,
            Peer {
                count: 1,
                open: known.then(|| watch::channel(()).0),
            },
        );
    }

    fn release(&self, peer: SocketAddr) {
        let mut state = self.state();
        if let Some(active) = state.live.get_mut(&peer) {
            active.count -= 1;
            if active.count == 0 {
                state.live.remove(&peer);
                if state
                    .budget
                    .as_ref()
                    .is_some_and(|budget| budget.running() == 0)
                {
                    state.retired.clear();
                } else if state.retired.len() < MAX_RETIRED {
                    state.retired.insert(peer);
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn test_peer(peer: SocketAddr) -> Self {
        let connections = Self::default();
        connections.register(peer);
        connections
    }
}

pub(crate) struct Tracked<L> {
    inner: L,
    connections: Connections,
}

impl<L: Listener<Addr = SocketAddr>> Listener for Tracked<L> {
    type Io = ConnectionIo<L::Io>;
    type Addr = SocketAddr;
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    async fn accept(&mut self) -> (Self::Io, SocketAddr) {
        let (inner, peer) = self.inner.accept().await;
        self.connections.register(peer);
        (
            ConnectionIo {
                inner,
                peer,
                connections: self.connections.clone(),
            },
            peer,
        )
    }
}

pub(crate) struct ConnectionIo<T> {
    inner: T,
    peer: SocketAddr,
    connections: Connections,
}

impl<T> ConnectionIo<T> {
    fn disconnect(&self) {
        if let Some(active) = self.connections.state().live.get_mut(&self.peer) {
            active.open = None;
        }
    }
}

impl<T> Drop for ConnectionIo<T> {
    fn drop(&mut self) {
        self.connections.release(self.peer);
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for ConnectionIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.remaining();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(ref status) = result {
            if status.is_err() || (before != 0 && before == buf.remaining()) {
                self.disconnect();
            }
        }
        result
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for ConnectionIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        if matches!(result, Poll::Ready(Err(_))) {
            self.disconnect()
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_flush(cx);
        if matches!(result, Poll::Ready(Err(_))) {
            self.disconnect()
        }
        result
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.disconnect();
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write_vectored(cx, bufs);
        if matches!(result, Poll::Ready(Err(_))) {
            self.disconnect()
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    fn peer(port: u16) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], port))
    }

    #[tokio::test]
    async fn eof_and_drop_close_only_the_matching_listener_subscription() {
        let addr = peer(1234);
        let other = Connections::test_peer(addr);
        let other_watch = other.subscribe(addr).unwrap();
        for read_eof in [true, false] {
            let connections = Connections::test_peer(addr);
            let mut io = ConnectionIo {
                inner: tokio::io::empty(),
                peer: addr,
                connections: connections.clone(),
            };
            let watch = connections.subscribe(addr).unwrap();
            if read_eof {
                assert_eq!(io.read(&mut [0]).await.unwrap(), 0);
                assert!(watch.has_changed().is_err());
                assert!(connections.subscribe(addr).is_none());
            }
            drop(io);
            assert!(watch.has_changed().is_err());
            assert!(connections.subscribe(addr).is_none());
            assert!(other_watch.has_changed().is_ok());
        }
        other.sever();
        assert!(other_watch.has_changed().is_err());
        other.register(addr);
        assert!(other.subscribe(addr).is_none());
    }

    #[test]
    fn ambiguous_peer_is_rejected_until_writes_are_drained() {
        let addr = peer(1234);
        let connections = Connections::test_peer(addr);
        let watch = connections.subscribe(addr).unwrap();
        connections.register(addr);
        assert!(watch.has_changed().is_err());
        connections.release(addr);
        assert!(connections.subscribe(addr).is_none());
        connections.release(addr);
        // 台帳未設定は空と判断できないため、同じ接続元を拒否する。
        connections.register(addr);
        assert!(connections.subscribe(addr).is_none());
        connections.release(addr);
        connections.state().budget = Some(WriteLedger::new().budget());
        connections.register(addr);
        assert!(connections.subscribe(addr).is_some());
    }

    #[test]
    fn retired_peers_are_bounded_and_fail_closed_until_idle() {
        let connections = Connections::default();
        for port in 0..=MAX_RETIRED as u16 {
            connections.register(peer(port));
            connections.release(peer(port));
        }
        assert_eq!(connections.state().retired.len(), MAX_RETIRED);
        connections.register(peer(u16::MAX));
        assert!(connections.subscribe(peer(u16::MAX)).is_none());
        connections.state().budget = Some(WriteLedger::new().budget());
        connections.release(peer(u16::MAX));
        assert!(connections.state().retired.is_empty());
        connections.register(peer(u16::MAX));
        assert!(connections.subscribe(peer(u16::MAX)).is_some());
    }
}
