//! 警報サーバー 1 台分の設定。ホストごとに 1 つの受け口を持ち、REST と
//! デスクトップからの変更を直列化する。受理した変更は HTTP の切断でも中断しない。
#[cfg(not(test))]
use crate::identity::credential;
use crate::{alarm_poll, audit::AuditLogService, instance_lock::ChronoGazerHost};
use banto_core::{BantoError, FieldError};
use banto_historian::events::{EventRejection, EventStore, EventStoreError};
use banto_server::routes::{record_write_as, AuditActor};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::{path::PathBuf, sync::Arc};
use tokio::sync::{mpsc, oneshot, watch};
use zeroize::Zeroizing;

// 試験では Windows の実資格に触れない。スロットは試験ごとの一時 DB の絶対パスに束縛し、
// 同一試験内のエンジンの再起動をまたぐ。
#[cfg(test)]
mod credential {
    use super::*;
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
    };

    type Slots = HashMap<(bool, String), Zeroizing<String>>;
    static SLOTS: LazyLock<Mutex<Slots>> = LazyLock::new(Mutex::default);

    pub(super) fn store(slot: &str, desktop: bool, secret: &str) -> Result<(), BantoError> {
        SLOTS
            .lock()
            .unwrap()
            .insert((desktop, slot.into()), Zeroizing::new(secret.into()));
        Ok(())
    }

    pub(super) fn load(slot: &str, desktop: bool) -> Result<Zeroizing<String>, BantoError> {
        SLOTS
            .lock()
            .unwrap()
            .get(&(desktop, slot.into()))
            .cloned()
            .ok_or_else(key_error)
    }

    pub(super) fn remove(slot: &str, desktop: bool) -> Result<(), BantoError> {
        SLOTS.lock().unwrap().remove(&(desktop, slot.into()));
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input {
    enabled: bool,
    producer: String,
    base_url: String,
    ca_pem: String,
    api_key: Option<String>,
}

#[derive(Clone, Default, sqlx::FromRow)]
struct Config {
    enabled: bool,
    producer: String,
    base_url: String,
    ca_pem: String,
    key_digest: String,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    pub state: &'static str,
    pub last_success_ms: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    enabled: bool,
    producer: String,
    base_url: String,
    ca_pem: String,
    has_key: bool,
    #[serde(flatten)]
    progress: Progress,
}

fn invalid(field: &str, message: &str) -> BantoError {
    BantoError::Validation {
        field_errors: vec![FieldError {
            field: field.into(),
            message: message.into(),
        }],
    }
}

fn unavailable() -> BantoError {
    BantoError::Other("警報サーバーの接続設定を処理できません。".into())
}

fn key_error() -> BantoError {
    invalid(
        "apiKey",
        "Windows の保護された保存先を確認し、警報の読み取り専用キーを入力してください。",
    )
}

fn valid_key(key: &str) -> bool {
    key.len() == 55
        && key.starts_with("al_")
        && key.as_bytes()[11] == b'_'
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn digest(key: &str) -> String {
    crate::identity::hex(&Sha256::digest(key.as_bytes()))
}

impl Config {
    fn validate(&self) -> Result<(), BantoError> {
        // 読み戻す欄へのキーの貼り間違いも拒否する。
        for field in [&self.producer, &self.base_url, &self.ca_pem] {
            if field
                .match_indices("al_")
                .any(|(i, _)| field.get(i..i + 55).is_some_and(valid_key))
            {
                return Err(key_error());
            }
        }
        if !(1..=64).contains(&self.producer.len())
            || self.producer.eq_ignore_ascii_case("local")
            || !self
                .producer
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(invalid(
                "producer",
                "設備 ID は local を除き英数字・.・_・- の 1〜64 字です。",
            ));
        }
        alarm_poll::validate(&self.base_url, &self.ca_pem).map_err(|msg| invalid("baseUrl", msg))
    }

    fn updated(&self, input: Input) -> Result<(Self, Option<Zeroizing<String>>), BantoError> {
        let new_key = input.api_key.map(Zeroizing::new).filter(|s| !s.is_empty());
        let key_digest = match &new_key {
            Some(key) if valid_key(key) => digest(key),
            None if self.producer == input.producer
                && self.base_url == input.base_url
                && self.ca_pem == input.ca_pem =>
            {
                self.key_digest.clone()
            }
            _ => return Err(key_error()),
        };
        let next = Self {
            enabled: input.enabled,
            producer: input.producer,
            base_url: input.base_url,
            ca_pem: input.ca_pem,
            key_digest,
        };
        next.validate()?;
        Ok((next, new_key))
    }

    // 資格の名前は DB パスと接続先・信頼する CA・キーに固定。バックアップの書き換えで
    // 他の接続先に元のキーを送ったり、共通認証の資格を指定したりできないようにする。
    fn slot(&self, path: &std::path::Path) -> String {
        let mut hash = Sha256::new();
        for bytes in [
            b"chronogazer-alarm-feed/v1".as_slice(),
            path.as_os_str().as_encoded_bytes(),
            self.producer.as_bytes(),
            self.base_url.as_bytes(),
            self.ca_pem.as_bytes(),
            self.key_digest.as_bytes(),
        ] {
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        crate::identity::hex(&hash.finalize())
    }

    async fn persist(&self, pool: &SqlitePool) -> Result<(), BantoError> {
        sqlx::query("INSERT INTO alarm_feed(id,enabled,producer,base_url,ca_pem,key_digest)
            VALUES(1,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET enabled=excluded.enabled,
            producer=excluded.producer,base_url=excluded.base_url,ca_pem=excluded.ca_pem,key_digest=excluded.key_digest")
            .bind(self.enabled).bind(&self.producer).bind(&self.base_url).bind(&self.ca_pem)
            .bind(&self.key_digest).execute(pool).await.map_err(|_| unavailable())?;
        Ok(())
    }
}

pub(crate) struct Change {
    pub input: Input,
    pub audit: AuditLogService,
    pub actor: AuditActor,
    pub origin: &'static str,
}

struct Request {
    change: Option<Change>,
    reply: oneshot::Sender<Result<Status, BantoError>>,
}

#[derive(Clone, Default)]
pub struct Service(Option<mpsc::Sender<Request>>);

impl Service {
    pub(crate) async fn request(&self, change: Option<Change>) -> Result<Status, BantoError> {
        let (reply, rx) = oneshot::channel();
        self.0
            .as_ref()
            .ok_or_else(unavailable)?
            .send(Request { change, reply })
            .await
            .map_err(|_| unavailable())?;
        rx.await.map_err(|_| unavailable())?
    }
}

pub(crate) struct Controller {
    rx: mpsc::Receiver<Request>,
    path: PathBuf,
    desktop: bool,
}

pub(crate) fn channel(path: PathBuf, host: ChronoGazerHost) -> (Service, Controller) {
    let (tx, rx) = mpsc::channel(8);
    let desktop = matches!(host, ChronoGazerHost::Desktop | ChronoGazerHost::Serve);
    (Service(Some(tx)), Controller { rx, path, desktop })
}

struct Worker {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Worker {
    async fn stop(worker: Option<Self>) {
        if let Some(worker) = worker {
            worker.stop.send_replace(true);
            let _ = worker.task.await;
        }
    }
}

struct Connection {
    config: Config,
    store: Option<Arc<EventStore>>,
    path: Option<PathBuf>,
    desktop: bool,
    progress: watch::Receiver<Progress>,
    worker: Option<Worker>,
    has_key: bool,
}

impl Connection {
    fn status(&self) -> Status {
        let mut progress = *self.progress.borrow();
        if progress.state != "config_error"
            && self.worker.as_ref().is_some_and(|w| w.task.is_finished())
        {
            progress.state = "unavailable";
        }
        Status {
            enabled: self.config.enabled,
            producer: self.config.producer.clone(),
            base_url: self.config.base_url.clone(),
            ca_pem: self.config.ca_pem.clone(),
            has_key: self.has_key,
            progress,
        }
    }

    async fn load(&self, cfg: &Config) -> Result<Zeroizing<String>, BantoError> {
        let slot = cfg.slot(self.path.as_ref().ok_or_else(key_error)?);
        let desktop = self.desktop;
        let key = tokio::task::spawn_blocking(move || credential::load(&slot, desktop))
            .await
            .map_err(|_| key_error())?
            .map_err(|_| key_error())?;
        if !valid_key(&key) || digest(&key) != cfg.key_digest {
            return Err(key_error());
        }
        Ok(key)
    }

    fn start(&mut self, key: Option<Zeroizing<String>>) {
        let cfg = &self.config;
        self.has_key = key.is_some();
        let state = if !cfg.enabled {
            "disabled"
        } else if !self.has_key || cfg.validate().is_err() {
            "config_error"
        } else if self.store.is_none() {
            "storage_error"
        } else {
            "connecting"
        };
        let (tx, rx) = watch::channel(Progress {
            state,
            last_success_ms: None,
        });
        self.progress = rx;
        if state == "connecting" {
            if let (Some(store), Some(key)) = (self.store.clone(), key) {
                let (stop, signal) = watch::channel(false);
                let task = tokio::spawn(alarm_poll::run(
                    store,
                    cfg.producer.clone(),
                    cfg.base_url.clone(),
                    cfg.ca_pem.clone(),
                    key,
                    tx,
                    signal,
                ));
                self.worker = Some(Worker { stop, task });
            }
        }
    }

    async fn save(&self, pool: &SqlitePool, next: &Config) -> Result<(), BantoError> {
        if self.config.enabled
            && !self.config.producer.eq_ignore_ascii_case("local")
            && (!next.enabled || next.producer != self.config.producer)
        {
            let store = self.store.as_ref().ok_or_else(unavailable)?;
            match store.retire_producer(&self.config.producer).await {
                Ok(()) | Err(EventStoreError::Rejected(EventRejection::UnknownProducer(_))) => (),
                Err(_) => return Err(unavailable()),
            }
        }
        next.persist(pool).await
    }

    async fn apply(&mut self, pool: &SqlitePool, change: Change) -> Result<(), BantoError> {
        let (next, supplied) = self.config.updated(change.input)?;
        let desktop = self.desktop;
        let path = self.path.as_ref().ok_or_else(key_error)?;
        let old_slot = self.config.slot(path);
        let new_slot = next.slot(path);
        let replaced = supplied.is_some();
        let key = if let Some(key) = supplied {
            let slot = new_slot.clone();
            Some(
                tokio::task::spawn_blocking(move || {
                    credential::store(&slot, desktop, &key).map_err(|_| key_error())?;
                    Ok::<_, BantoError>(key)
                })
                .await
                .map_err(|_| key_error())??,
            )
        } else if next.enabled {
            Some(self.load(&next).await?)
        } else {
            self.load(&next).await.ok()
        };
        Worker::stop(self.worker.take()).await;
        let saved = self.save(pool, &next).await;
        if old_slot != new_slot {
            let remove = if saved.is_ok() {
                (!self.config.key_digest.is_empty()).then_some(old_slot)
            } else {
                Some(new_slot)
            };
            if let Some(slot) = remove {
                if !matches!(
                    tokio::task::spawn_blocking(move || credential::remove(&slot, desktop)).await,
                    Ok(Ok(()))
                ) {
                    eprintln!("警報サーバーの旧資格を削除できませんでした。");
                }
            }
        }
        if let Err(error) = saved {
            let old = self.load(&self.config).await.ok();
            self.start(old);
            return Err(error);
        }
        self.config = next;
        self.start(key);
        record_write_as(
            &change.audit,
            Some(&change.actor),
            change.origin,
            "configure",
            crate::rest::alarm_feed::RESOURCE,
            None,
            Some(json!({"enabled":self.config.enabled,"keyReplaced":replaced})),
        )
        .await;
        Ok(())
    }
}

impl Controller {
    pub(crate) async fn run(
        mut self,
        pool: SqlitePool,
        store: Option<Arc<EventStore>>,
        mut stop: watch::Receiver<bool>,
    ) {
        let Ok(saved) = sqlx::query_as::<_, Config>(
            "SELECT enabled,producer,base_url,ca_pem,key_digest FROM alarm_feed WHERE id=1",
        )
        .fetch_optional(&pool)
        .await
        else {
            eprintln!("警報サーバーの接続設定を読み取れませんでした。");
            return;
        };
        let mut connection = Connection {
            config: saved.unwrap_or_default(),
            store,
            path: std::fs::canonicalize(self.path).ok(),
            desktop: self.desktop,
            progress: watch::channel(Progress {
                state: "disabled",
                last_success_ms: None,
            })
            .1,
            worker: None,
            has_key: false,
        };
        if !connection.config.key_digest.is_empty() || connection.config.enabled {
            let key = connection.load(&connection.config).await.ok();
            connection.start(key);
        }
        while !*stop.borrow() && stop.has_changed().is_ok() {
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                request = self.rx.recv() => {
                    let Some(Request {change, reply}) = request else {break};
                    let result = match change {
                        Some(change) => connection.apply(&pool, change).await,
                        None => Ok(()),
                    };
                    let _ = reply.send(result.map(|()| connection.status()));
                }
            }
        }
        Worker::stop(connection.worker).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> Input {
        Input {
            enabled: true,
            producer: "line-1.a".into(),
            base_url: "http://127.0.0.1:8723".into(),
            ca_pem: String::new(),
            api_key: Some(format!("al_abcdefgh_{}", "x".repeat(43))),
        }
    }

    #[test]
    fn missing_event_store_reports_storage_error() {
        let (config, key) = Config::default().updated(input()).unwrap();
        let mut connection = Connection {
            config,
            store: None,
            path: None,
            desktop: false,
            progress: watch::channel(Progress {
                state: "disabled",
                last_success_ms: None,
            })
            .1,
            worker: None,
            has_key: false,
        };
        connection.start(key);
        assert_eq!(connection.status().progress.state, "storage_error");
    }

    #[test]
    fn credentials_are_bound_to_the_database_and_destination() {
        let (saved, secret) = Config::default().updated(input()).unwrap();
        let db = std::path::Path::new("profile-A");
        let original = saved.slot(db);
        assert_ne!(original, saved.slot(std::path::Path::new("profile-B")));
        assert_ne!(saved.key_digest, secret.unwrap().as_str());
        let disabled = Input {
            enabled: false,
            api_key: None,
            ..input()
        };
        let (same, _) = saved.updated(disabled).unwrap();
        assert_eq!(original, same.slot(db));
        for changed in [
            Input {
                producer: "line-2".into(),
                api_key: None,
                ..input()
            },
            Input {
                base_url: "http://127.0.0.1:8999".into(),
                api_key: None,
                ..input()
            },
            Input {
                ca_pem: "other".into(),
                api_key: None,
                ..input()
            },
        ] {
            assert!(saved.updated(changed).is_err());
        }
        for producer in ["local", "LOCAL", "a/b", "日本語", "", &"a".repeat(65)] {
            assert!(saved
                .updated(Input {
                    producer: producer.into(),
                    ..input()
                })
                .is_err());
        }
        let leaked = input().api_key.unwrap();
        assert!(saved
            .updated(Input {
                producer: leaked,
                ..input()
            })
            .is_err());
    }

    #[tokio::test]
    async fn persisted_config_contains_only_a_digest_and_status_omits_it() {
        let pool = crate::db::init_db_memory().await.unwrap();
        let (saved, secret) = Config::default().updated(input()).unwrap();
        saved.persist(&pool).await.unwrap();
        let hash: String = sqlx::query_scalar("SELECT key_digest FROM alarm_feed")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(hash, digest(&secret.unwrap()));
        let (service, controller) = channel("".into(), ChronoGazerHost::Serve);
        let (stop, signal) = watch::channel(false);
        let task = tokio::spawn(controller.run(pool, None, signal));
        let status = serde_json::to_value(service.request(None).await.unwrap()).unwrap();
        assert_eq!(status["state"], "config_error");
        assert_eq!(status["hasKey"], false);
        assert!(!status.to_string().contains(&hash));
        assert!(status.get("apiKey").is_none());
        stop.send_replace(true);
        task.await.unwrap();
        assert!(service.request(None).await.is_err());
    }
}
