//! Windows デスクトップで cargo run -p banto-kiosk-window --example lan_smoke。
//! WebView2 を実際に開く。証明書・試験サーバーともこのプロセスだけで使う。

#[cfg(not(windows))]
fn main() {
    eprintln!("この試験には Windows と WebView2 が必要です");
}

#[cfg(windows)]
fn main() {
    std::process::exit(smoke::run());
}

#[cfg(windows)]
mod smoke {
    use banto_kiosk_window::lan::{self, LanClient, LanConfig};
    use rcgen::{CertificateParams, CertifiedIssuer, IsCa, KeyPair};
    use rustls::{pki_types::PrivatePkcs8KeyDer, ServerConfig};
    use sha2::{Digest, Sha256};
    use std::{
        net::TcpListener,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::Duration,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        time::timeout,
    };
    use tokio_rustls::TlsAcceptor;

    const HTML: &str = r#"<!doctype html><meta charset="utf-8"><title>LAN smoke</title>
<body>WebView2 接続確認中<script src="./panel.js"></script></body>"#;
    // 別ポートへの試行が拒否された後も同じページが実行され続けることを、
    // API で取得した文字列を使う確認 GET で判定する。
    const JS: &str = r#"(async () => {
        const unavailable = await fetch('/api');
        if (unavailable.status !== 503 || (await unavailable.arrayBuffer()).byteLength !== 0) return;
        const retry = await fetch('/api?retry=503');
        if (retry.status !== 200) return;
        const phase = await retry.text();
        document.title = 'LAN ' + phase;
        const other = 'https://127.0.0.1:PORT/';
        fetch(other + 'fetch').catch(() => {});
        window.open(other + 'new');
        const frame = document.createElement('iframe');
        frame.src = other + 'frame';
        document.body.append(frame);
        const link = document.createElement('a');
        link.href = other + 'link';
        document.body.append(link);
        link.click();
        await new Promise(done => setTimeout(done, 700));
        await fetch('/done?phase=' + phase);
        if (phase !== 'restored') await fetch('/probe');
    })().catch(() => {});"#;

    fn site(ca: &CertifiedIssuer<'_, KeyPair>, serial: u64) -> (TlsAcceptor, String) {
        let mut params = CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
        params.serial_number = Some(serial.into());
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let key = KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, ca).unwrap();
        let server =
            ServerConfig::builder_with_provider(Arc::new(banto_tls_provider::ring_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert.der().clone()],
                    PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
                )
                .unwrap();
        (
            TlsAcceptor::from(Arc::new(server)),
            hex::encode(Sha256::digest(cert.der())),
        )
    }

    async fn serve(
        listener: tokio::net::TcpListener,
        js: String,
        a: TlsAcceptor,
        b: TlsAcceptor,
    ) -> Result<(), String> {
        let mut switch = false;
        let mut phase = "first";
        let mut script = false;
        let mut retry_pending = false;
        let mut api = false;
        loop {
            let (tcp, _) = listener.accept().await.map_err(|e| e.to_string())?;
            if switch {
                if phase == "first" {
                    // 同じ CA・接続名で指紋だけ異なる。TLS 成立自体を失敗とする。
                    if b.accept(tcp).await.is_ok() {
                        return Err("証明書 B で TLS が成立しました".into());
                    }
                    eprintln!("証明書 B の TLS を拒否、HTTP 0 件。証明書 A に戻します");
                    phase = "again";
                } else {
                    // A での再表示を確認後、次の TCP 接続だけ TLS の開始前に切る。
                    drop(tcp);
                    eprintln!("TCP 接続を 1 回切断。証明書 A での再表示を待ちます");
                    phase = "restored";
                }
                switch = false;
                script = false;
                api = false;
                continue;
            }
            let mut stream = a.accept(tcp).await.map_err(|e| e.to_string())?;
            let mut request = vec![];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut buf = [0; 1024];
                let n = stream.read(&mut buf).await.map_err(|e| e.to_string())?;
                if n == 0 || request.len() + n > 8192 {
                    return Err("HTTP 要求を読み取れません".into());
                }
                request.extend_from_slice(&buf[..n]);
            }
            let path = std::str::from_utf8(&request)
                .ok()
                .and_then(|r| r.strip_prefix("GET "))
                .and_then(|r| r.split_once(' '))
                .map(|(p, _)| p)
                .ok_or("GET 以外の要求")?;
            eprintln!("A GET {path}");
            let mut done = false;
            let mut status = "200 OK";
            let (mime, body) = match path {
                "/panel" => ("text/html", HTML),
                "/panel.js" if !script => {
                    script = true;
                    ("application/javascript", js.as_str())
                }
                // エラー本文を含む 503 を返す。同じ JS が空の本文と 503 を確認した
                // ときだけ再試行する。途中で窓を作り直すと JS の再取得で失敗する。
                "/api" if script && !retry_pending && !api => {
                    retry_pending = true;
                    status = "503 Service Unavailable";
                    ("text/plain", "server-only diagnostic")
                }
                "/api?retry=503" if retry_pending => {
                    retry_pending = false;
                    api = true;
                    ("text/plain", phase)
                }
                _ if api && path.strip_prefix("/done?phase=") == Some(phase) => {
                    done = phase == "restored";
                    switch = !done;
                    ("text/plain", "ok")
                }
                _ => return Err(format!("想定外の要求 {path}")),
            };
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: {mime}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            stream
                .write_all(reply.as_bytes())
                .await
                .map_err(|e| e.to_string())?;
            let _ = stream.shutdown().await;
            if done {
                tokio::time::sleep(Duration::from_secs(1)).await;
                return Ok(());
            }
        }
    }

    pub fn run() -> i32 {
        // UI スレッドが起動・終了途中で止まっても試験を放置しない。
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(80));
            eprintln!("FAIL WebView2 試験の制限時間を超過");
            std::process::exit(1);
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let forbidden = TcpListener::bind("127.0.0.1:0").unwrap();
        let js = JS.replace("PORT", &forbidden.local_addr().unwrap().port().to_string());
        let mut params = CertificateParams::default();
        params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "LAN smoke CA");
        let ca = CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap();
        let (a, pin) = site(&ca, 1);
        let (b, _) = site(&ca, 2);
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let mut config = LanConfig::new(&origin, "/panel", &pin).unwrap();
        config = config.allow_api("/api").unwrap();
        for path in ["/panel.js", "/done", "/probe"] {
            config = config.allow_path(path).unwrap();
        }
        let client = LanClient::with_trusted_pem(config, ca.pem().as_bytes()).unwrap();
        let app = tauri::Builder::default()
            .plugin(lan::init(client))
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap();
        let handle = app.handle().clone();
        let passed = Arc::new(AtomicBool::new(false));
        let success = passed.clone();
        tauri::async_runtime::spawn(async move {
            listener.set_nonblocking(true).unwrap();
            forbidden.set_nonblocking(true).unwrap();
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let forbidden = tokio::net::TcpListener::from_std(forbidden).unwrap();
            let result = tokio::select! {
                biased;
                _ = forbidden.accept() => Err("別ポートへの接続を検出".to_string()),
                r = timeout(Duration::from_secs(60), serve(listener, js, a, b)) =>
                    r.unwrap_or_else(|_| Err("画面の表示または再接続がタイムアウト".into())),
            };
            match result {
                Ok(()) => {
                    success.store(true, Ordering::Release);
                    handle.exit(0);
                }
                Err(reason) => {
                    eprintln!("FAIL {reason}");
                    handle.exit(1);
                }
            }
        });
        let code = app.run_return(|_, _| {});
        if code == 0 && passed.load(Ordering::Acquire) {
            eprintln!("PASS WebView2 表示・相対 JS・API・別ポート接続 0 件・証明書 A/B/A・TCP 切断後の復帰");
            0
        } else {
            eprintln!("FAIL WebView2 試験未完了");
            1
        }
    }
}
