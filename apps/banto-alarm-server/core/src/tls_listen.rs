//! TLS の待ち受け（P7b-3、設計 §6「P7b で決めたこと」）。
//!
//! 設定の `tls_listen`（IPv4）で、平文の待ち受けと**同じ router** を TLS で包んで開く。身元
//! （鍵と証明書）は [`crate::place::tls::listen_identity`] が確かめて読んだ物
//! （[`CheckedIdentity`]。置き場の `tls\` の自己署名か、設定の `[tls]` の管理者の PEM）。
//! SCADA は証明書の SHA-256 の指紋で固定する（CA の連鎖は確かめない）。
//!
//! ## 書き込みの切り離し（Hub の `tls_listener` と同じ、banto ADR-0035 §9）
//!
//! router を `axum::serve` に直に渡さず、banto の [`banto_server::BoundServer::from_listener`] で
//! 包んで `serve` に通す。平文の口と同じ 1 本のコードを通るので、書き込み（POST・PUT・PATCH・
//! DELETE）は接続から切り離されて最後まで走り、停止の門（停止の後の書き込みは 503）・数え上げ・
//! `ConnectInfo<SocketAddr>`（`accept` が返した相手。ログインの締め出しの鍵）もそのまま掛かる。
//! 平文の口と TLS の口は同じ台帳（[`banto_server::WriteLedger`]）に入れ、同時に走る書き込みの
//! 枠を共有する（口が 2 つになっても上限は増やさない）。止めるのは [`crate::server`] が 2 つの口を
//! 並べて（`RunningServer::stop_all`）。
//!
//! Hub と違い、証明書の更新・失効で待ち受けを作り直す仕組みは持たない（証明書を替えたら
//! 警報サーバーを再起動する）。
//!
//! ## TLS の形
//!
//! - TLS 1.2 と 1.3（rustls の `ring`。安全な既定の暗号だけ）。クライアント証明書は求めない
//!   （利用者の確かめは banto の認証）。
//! - ALPN は `http/1.1` だけ（WebSocket の upgrade が HTTP/1.1 で通るように。ALPN を出さない
//!   クライアントもそのまま受ける）。
//! - SNI に関わらず同じ証明書を返す。
//!
//! ## 接続の上限
//!
//! handshake は [`HANDSHAKE_TIMEOUT`] で打ち切り、同時に handshake 中の接続は
//! [`MAX_PENDING_HANDSHAKES`] まで（越えた分は TCP の受付を待たせる）。LAN の遅い・黙った相手が
//! 受付を塞がないため（Hub の 8723 と同じ形。LAN なので待ちは Hub のループバックより長い）。
//!
//! ## bind
//!
//! Windows では bind の前に `SO_EXCLUSIVEADDRUSE` を付ける（Hub の `bind_exclusive` と同じ）。
//! ワイルドカード（`0.0.0.0`）で待ち受けるとき、別のプロセスがより具体的なアドレス
//! （`192.168.x.x:8726` など）を後から取って接続を先取りするのを断るため。

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::serve::Listener;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

use crate::tls_identity::CheckedIdentity;

/// handshake を待つ上限。
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 同時に handshake 中にしておく接続の上限。
pub const MAX_PENDING_HANDSHAKES: usize = 32;
/// ALPN で受ける物（HTTP/1.1 だけ）。
pub const ALPN_HTTP11: &[u8] = b"http/1.1";

/// SNI に関わらず同じ鍵と証明書を返す。
#[derive(Debug)]
struct OneIdentity(Arc<CertifiedKey>);

impl ResolvesServerCert for OneIdentity {
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// 確かめた身元から rustls の受け手を作る（モジュール doc「TLS の形」）。
pub fn acceptor(identity: &CheckedIdentity) -> Result<TlsAcceptor, String> {
    let mut config =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .map_err(|err| format!("TLS の設定を作れません: {err}"))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(OneIdentity(identity.certified_key.clone())));
    config.alpn_protocols = vec![ALPN_HTTP11.to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// TLS の handshake を済ませた接続を返す listener（banto の `BoundServer::from_listener` に渡す）。
pub struct TlsListener {
    tcp: TcpListener,
    acceptor: TlsAcceptor,
    handshakes: JoinSet<Option<(TlsStream<tokio::net::TcpStream>, SocketAddr)>>,
}

impl TlsListener {
    /// `addr` で待ち受ける（Windows では排他的に。モジュール doc「bind」）。
    pub async fn bind(addr: SocketAddr, identity: &CheckedIdentity) -> io::Result<Self> {
        let acceptor = acceptor(identity).map_err(io::Error::other)?;
        let tcp = bind_exclusive(addr).await?;
        Ok(Self {
            tcp,
            acceptor,
            handshakes: JoinSet::new(),
        })
    }
}

impl Listener for TlsListener {
    type Io = TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            tokio::select! {
                ready = self.handshakes.join_next(), if !self.handshakes.is_empty() => {
                    if let Some(Ok(Some(connection))) = ready {
                        return connection;
                    }
                }
                accepted = self.tcp.accept(), if self.handshakes.len() < MAX_PENDING_HANDSHAKES => {
                    match accepted {
                        Ok((stream, peer)) => {
                            let acceptor = self.acceptor.clone();
                            self.handshakes.spawn(async move {
                                // 黙った相手・失敗した handshake は捨てる（受付を塞がない）。
                                tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream))
                                    .await
                                    .ok()?
                                    .ok()
                                    .map(|tls| (tls, peer))
                            });
                        }
                        // ファイル記述子の不足などの一時的な失敗（axum の serve と同じく少し待つ）。
                        Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                    }
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

/// `addr` を排他的に bind して listen する（Windows は `SO_EXCLUSIVEADDRUSE` 付き）。
#[cfg(windows)]
async fn bind_exclusive(addr: SocketAddr) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};

    let socket = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    // bind の前（握った後に付けても先取りは防げない）。
    set_exclusive_addr_use(&socket)?;
    socket.bind(&addr.into())?;
    // tokio の `TcpListener::bind` と同じ backlog。
    socket.listen(1024)?;
    socket.set_nonblocking(true)?;
    TcpListener::from_std(socket.into())
}

/// `setsockopt(SOL_SOCKET, SO_EXCLUSIVEADDRUSE, 1)`（socket2 0.6 に専用の関数が無い。Hub の
/// `bind_exclusive` と同じ）。
#[cfg(windows)]
fn set_exclusive_addr_use(socket: &socket2::Socket) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        setsockopt, SOCKET, SOCKET_ERROR, SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
    };

    let on: u32 = 1;
    // SAFETY: ソケットは生きており、値は 4 バイトの u32 を指して長さも 4。
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as SOCKET,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const on).cast::<u8>(),
            size_of::<u32>() as i32,
        )
    };
    if rc == SOCKET_ERROR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
async fn bind_exclusive(addr: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(addr).await
}
