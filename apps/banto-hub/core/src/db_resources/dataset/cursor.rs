//! 最終行の値は返さず、Hub ごとのメモリにだけ保存する。
use super::{DatasetError, Duration, Instant, Mutex, Value};
use std::{collections::VecDeque, sync::Arc};

#[cfg(test)]
mod tests;

const LIFETIME: Duration = Duration::from_secs(300);
const PER_KEY: usize = 32;
const TOTAL: usize = 512;
const BYTES: usize = 32 * 1024 * 1024;

pub(super) struct Scope {
    pub key_id: i64,
    pub conditions: Box<[u8]>,
}

struct Entry {
    token: Box<str>,
    scope: Scope,
    after: Box<[u8]>,
    until: Instant,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.token.len()
            + self.scope.conditions.len()
            + self.after.len()
            + std::mem::size_of::<Self>()
    }
}

#[derive(Default)]
struct Cache {
    entries: VecDeque<Entry>,
    sweeping: bool,
}

impl Cache {
    fn prune(&mut self) {
        let now = Instant::now();
        self.entries.retain(|e| e.until > now);
    }

    fn insert(&mut self, entry: Entry, budget: usize) -> Result<(), DatasetError> {
        if entry.bytes() > budget {
            return Err(DatasetError::TooLarge);
        }
        self.prune();
        let mut same_key = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.scope.key_id == entry.scope.key_id);
        if let Some((index, _)) = same_key.nth_back(PER_KEY - 1) {
            self.entries.remove(index);
        }
        let mut bytes = self.entries.iter().map(Entry::bytes).sum::<usize>() + entry.bytes();
        while self.entries.len() >= TOTAL || bytes > budget {
            bytes -= self
                .entries
                .pop_front()
                .ok_or(DatasetError::Storage)?
                .bytes();
        }
        self.entries.push_back(entry);
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct PageCursors(Arc<Mutex<Cache>>);

impl PageCursors {
    #[cfg(test)]
    pub(crate) fn clear(&self) {
        self.0.lock().unwrap().entries.clear();
    }

    pub(super) fn read(&self, token: &str, scope: &Scope) -> Result<Vec<Value>, DatasetError> {
        let mut cache = self.0.lock().map_err(|_| DatasetError::Storage)?;
        cache.prune();
        let entries = &mut cache.entries;
        let i = entries
            .iter()
            .position(|e| e.token.as_ref() == token)
            .ok_or(DatasetError::CursorExpired)?;
        let entry = &entries[i];
        if entry.scope.key_id != scope.key_id || entry.scope.conditions != scope.conditions {
            return Err(DatasetError::Invalid);
        }
        let values = serde_json::from_slice(&entry.after).map_err(|_| DatasetError::Storage)?;
        // 最終利用順だけを変更し、発行時からの有効期限は延ばさない。
        let entry = entries.remove(i).ok_or(DatasetError::Storage)?;
        entries.push_back(entry);
        Ok(values)
    }

    pub(super) fn save(
        &self,
        token: String,
        scope: Scope,
        after: Box<[u8]>,
    ) -> Result<(), DatasetError> {
        let mut cache = self.0.lock().map_err(|_| DatasetError::Storage)?;
        let until = Instant::now() + LIFETIME;
        cache.insert(
            Entry {
                token: token.into_boxed_str(),
                scope,
                after,
                until,
            },
            BYTES,
        )?;
        if !cache.sweeping {
            cache.sweeping = true;
            let weak = Arc::downgrade(&self.0);
            // 参照が途絶えても期限が来た値を破棄する。Hub 自体の寿命は延ばさない。
            tokio::spawn(async move {
                let mut next = until;
                loop {
                    tokio::time::sleep_until(next).await;
                    let Some(owner) = weak.upgrade() else { break };
                    let Ok(mut cache) = owner.lock() else { break };
                    cache.prune();
                    let Some(expiry) = cache.entries.iter().map(|e| e.until).min() else {
                        cache.sweeping = false;
                        break;
                    };
                    next = expiry;
                }
            });
        }
        Ok(())
    }
}
