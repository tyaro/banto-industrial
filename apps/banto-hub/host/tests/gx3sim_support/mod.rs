//! gx3sim（gx3-scan-monitor の模擬 PLC）の子プロセスの補助。`native_slmp_clock.rs`・
//! `native_slmp_labels.rs` が `#[path]` で読む（#1501 段 ②-c1）。
//!
//! 起動は `gx3sim --monitor <sample> --slmp <port>`。`--monitor` では標準出力に
//! `SCAN-monitor http://127.0.0.1:<port>` が出て、`GET /api/v1/projects/current` の JSON に
//! 原本の読み込みが終わった後だけ `slmp_address`（`<ip>:<port>`）が入る。ここではそれを待つ
//! （単独の SLMP モードの「待受開始」の行は出ない）。自分が渡したポートの `slmp_address` が
//! 見えるまで待つので、同じポートを別のプロセスが使っていても成功扱いにならない。
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 環境変数 `BANTO_GX3SIM_EXE` と `sample_var` を読む。無ければ（`#[ignore]` の試験は明示して
/// 走らせるので）黙って返らず、足りない変数の名前を出して panic する。
pub fn env_or_panic(sample_var: &str) -> (String, String) {
    let exe = std::env::var("BANTO_GX3SIM_EXE");
    let sample = std::env::var(sample_var);
    match (exe, sample) {
        (Ok(exe), Ok(sample)) => (exe, sample),
        (exe, sample) => {
            let mut missing = Vec::new();
            if exe.is_err() {
                missing.push("BANTO_GX3SIM_EXE");
            }
            if sample.is_err() {
                missing.push(sample_var);
            }
            panic!(
                "gx3sim の試験に要る環境変数が無い: {}（--ignored で明示して走らせた試験は黙って成功にしない）",
                missing.join(", ")
            );
        }
    }
}

/// gx3sim の子プロセス。Drop で必ず kill・wait する。出力の行は別スレッドが `lines` に貯める。
pub struct Gx3sim {
    child: std::process::Child,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Drop for Gx3sim {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Gx3sim {
    /// `gx3sim --monitor <sample> --slmp <port> <extra...>` を起動し、stdout・stderr を行ごとに読む
    /// スレッドを立てる。
    pub fn spawn(exe: &str, sample: &str, port: u16, extra: &[&str]) -> Self {
        use std::io::BufRead;
        let mut child = std::process::Command::new(exe)
            .arg("--monitor")
            .arg(sample)
            .args(["--slmp", &port.to_string()])
            .args(extra)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn gx3sim");
        let lines = Arc::new(Mutex::new(Vec::new()));
        let out = child.stdout.take().expect("stdout");
        let err = child.stderr.take().expect("stderr");
        for stream in [
            Box::new(out) as Box<dyn std::io::Read + Send>,
            Box::new(err) as Box<dyn std::io::Read + Send>,
        ] {
            let lines = lines.clone();
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(stream);
                let mut buf = Vec::new();
                while reader.read_until(b'\n', &mut buf).unwrap_or(0) > 0 {
                    let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                    lines.lock().unwrap().push(line);
                    buf.clear();
                }
            });
        }
        Self { child, lines }
    }

    /// 出力の末尾（診断用）。
    pub fn tail(&self) -> String {
        let lines = self.lines.lock().unwrap();
        let from = lines.len().saturating_sub(10);
        lines[from..].join("\n")
    }

    /// 子がまだ生きていること。終わっていれば `Err`（出力の末尾つき）。
    pub fn ensure_alive(&mut self) -> Result<(), String> {
        match self.child.try_wait() {
            Ok(None) => Ok(()),
            Ok(Some(status)) => Err(format!(
                "gx3sim exited ({status}); output tail:\n{}",
                self.tail()
            )),
            Err(err) => Err(format!("try_wait failed: {err}")),
        }
    }

    /// 出力から監視の URL（`SCAN-monitor http://host:port`）の `host:port` を取る。
    fn monitor_authority(&self) -> Option<String> {
        self.lines.lock().unwrap().iter().find_map(|l| {
            let url = l.strip_prefix("SCAN-monitor ")?.trim();
            Some(
                url.strip_prefix("http://")?
                    .trim_end_matches('/')
                    .to_string(),
            )
        })
    }

    /// 監視の URL が出て、`/api/v1/projects/current` の `slmp_address` が `:<port>` で終わる
    /// （＝原本を読み込み終えて、自分が渡したポートで SLMP を待ち受けている）まで待つ（上限 20 秒）。
    /// 待つ間に子が終わったら `Err`。SLMP のポートには触れない（使用中の別プロセスに接続しない）。
    pub async fn wait_ready(&mut self, port: u16) -> Result<(), String> {
        let suffix = format!(":{port}");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let mut last = String::from("(監視の URL がまだ出ていない)");
        loop {
            if let Some(authority) = self.monitor_authority() {
                match http_get_json(&authority, "/api/v1/projects/current").await {
                    Ok(body) => {
                        let address = body["slmp_address"].as_str().unwrap_or("");
                        if address.ends_with(&suffix) {
                            return Ok(());
                        }
                        last = format!("slmp_address={address:?}");
                    }
                    Err(e) => last = format!("projects/current: {e}"),
                }
            }
            self.ensure_alive()?;
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "gx3sim was not ready on :{port} ({last}); output tail:\n{}",
                    self.tail()
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

/// 素の HTTP/1.0 の GET（ループバックの gx3sim の監視用。HTTP クライアントの依存を足さない）。
async fn http_get_json(authority: &str, path: &str) -> Result<serde_json::Value, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let work = async {
        let mut stream = tokio::net::TcpStream::connect(authority)
            .await
            .map_err(|e| format!("connect: {e}"))?;
        let request = format!("GET {path} HTTP/1.0\r\nHost: {authority}\r\n\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| format!("write: {e}"))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .await
            .map_err(|e| format!("read: {e}"))?;
        let text = String::from_utf8_lossy(&raw);
        let (head, body) = text
            .split_once("\r\n\r\n")
            .ok_or_else(|| format!("no header end: {text:?}"))?;
        if !head.starts_with("HTTP/1.0 200") && !head.starts_with("HTTP/1.1 200") {
            return Err(format!("status: {}", head.lines().next().unwrap_or("")));
        }
        serde_json::from_str(body).map_err(|e| format!("json: {e}"))
    };
    tokio::time::timeout(Duration::from_secs(3), work)
        .await
        .map_err(|_| "timeout".to_string())?
}
