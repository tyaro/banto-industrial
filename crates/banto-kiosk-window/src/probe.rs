//! 到達の確認（既定の probe）と、無操作の測定。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

use tauri::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(1000);
const IO_TIMEOUT: Duration = Duration::from_millis(1500);

/// 既定の probe。
///
/// - **http**: TCP で接続し、`GET` を送って `HTTP/` で始まる応答が返れば到達。
///   状態コードは問わない（401・404・500 でもサーバーは生きている。画面の
///   中身の誤りは設定の URL の側の話）。
/// - **https**: **TCP の接続だけ**を見る。自己署名の証明書（Hub などのループ
///   バックの TLS）を検証せずに握手するには TLS の依存と「検証しない」設定が
///   要り、足す割に得るものが小さいため（ポートが開いていてプロセスが
///   待ち受けていれば、サービスの停止・再起動は検出できる）。
///   中身まで確かめたいアプリは `KioskConfig::with_probe` で差し替える。
pub fn default_probe(url: &Url) -> bool {
    // 解決した候補を IPv4 優先で順に試し、最初に繋がった stream で続ける。
    let Some(mut stream) = resolve(url)
        .into_iter()
        .find_map(|addr| TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).ok())
    else {
        return false;
    };
    if url.scheme() != "http" {
        return true;
    }
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let host = url.host_str().unwrap_or("localhost");
    let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0u8; 5];
    stream.read_exact(&mut head).is_ok() && &head == b"HTTP/"
}

/// 解決した全候補。IPv4 を先に（`localhost` は待受が 127.0.0.1 のことが多い）。
/// `::1` だけで待ち受ける場合にも届くよう、IPv6 も捨てずに後ろへ残す。
fn resolve(url: &Url) -> Vec<SocketAddr> {
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return Vec::new();
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let mut addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map(|i| i.collect())
        .unwrap_or_default();
    addrs.sort_by_key(|a| a.is_ipv6());
    addrs
}

/// OS の最終入力からの経過時間。測れない OS（Windows 以外）・失敗では `None`
/// （= 無操作では戻さない）。
pub fn idle_time() -> Option<Duration> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `info` は有効な LASTINPUTINFO で `cbSize` を設定済み。
        if unsafe { GetLastInputInfo(&mut info) } == 0 {
            return None;
        }
        // SAFETY: 引数なし。
        let now = unsafe { GetTickCount() };
        // どちらも 32 ビットのミリ秒（約 49.7 日で一周）。引き算は wrapping。
        Some(Duration::from_millis(u64::from(
            now.wrapping_sub(info.dwTime),
        )))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn http_probe_needs_an_http_response() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let url: Url = format!("http://127.0.0.1:{port}/").parse().unwrap();
        let t = std::thread::spawn(move || {
            // 1 回目: HTTP で答える。2 回目: 答えずに閉じる。
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 64];
            let _ = s.read(&mut b);
            s.write_all(b"HTTP/1.1 500 x\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            drop(s);
            let (s, _) = l.accept().unwrap();
            drop(s);
        });
        assert!(default_probe(&url), "500 でも応答なら到達");
        assert!(!default_probe(&url), "応答なしで閉じたら不達");
        t.join().unwrap();
        assert!(!default_probe(&url), "待受が無ければ不達");
    }

    #[test]
    fn https_probe_is_tcp_only() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let url: Url = format!("https://127.0.0.1:{port}/").parse().unwrap();
        assert!(default_probe(&url));
        drop(l);
        assert!(!default_probe(&url));
    }

    #[test]
    fn localhost_reaches_an_ipv6_only_listener() {
        let Ok(l) = TcpListener::bind("[::1]:0") else {
            return; // ::1 に bind できない環境では飛ばす。
        };
        let port = l.local_addr().unwrap().port();
        let url: Url = format!("http://localhost:{port}/").parse().unwrap();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut b = [0u8; 64];
            let _ = s.read(&mut b);
            s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });
        assert!(default_probe(&url), "::1 だけの待受でも到達");
        t.join().unwrap();
    }
}
