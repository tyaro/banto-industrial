//! **仮の**定義の読み込み（#1439 P3a。P5 の適用の API〔設計 §5〕で消す）。
//!
//! 判定する警報の定義を、データのフォルダの `alarm-definitions.json` から読む。P5 で
//! temp-scada の「警報サーバーへ適用」が `applied_definitions` に版（Project の id・
//! revision・hash）つきで書くようになったら、このファイルと読み込みを消す。それまでの
//! 試験と手元の確かめのためだけのもので、版・hash・定義の変更で condition を終える規則
//! （§5.2）は持たない。
//!
//! ```json
//! {
//!   "alarms": {
//!     "alarm-1": {
//!       "source": { "kind": "bit", "tag": "Line1.Fault", "activeWhen": true },
//!       "onDelayMs": 0,
//!       "offDelayMs": 0,
//!       "ackMode": "manual"
//!     }
//!   }
//! }
//! ```
//!
//! 各警報は `banto_alarm::ConditionSpec` の serde の形のまま（上下限の `threshold` も
//! 受けるが、第 1 段階の受入は警報ビットだけ。§4.3）。定義は `hub_id`（設定ファイル）に
//! 結ぶので、定義があるのに `hub_id` が無ければ起動しない（[`crate::server::start`]）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use banto_alarm::ConditionSpec;
use serde::Deserialize;

/// データのフォルダに置く仮の定義のファイル。
pub const DEFINITIONS_FILE_NAME: &str = "alarm-definitions.json";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DefinitionsFile {
    alarms: BTreeMap<String, ConditionSpec>,
}

#[derive(Debug, thiserror::Error)]
pub enum DefinitionsError {
    #[error("定義のファイル {path} を読めません: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("定義のファイル {path} の書式が正しくありません: {message}")]
    Parse { path: PathBuf, message: String },
}

/// `<data_dir>/alarm-definitions.json` を読む。ファイルが無ければ `None`（未適用）。
pub fn load(data_dir: &Path) -> Result<Option<BTreeMap<String, ConditionSpec>>, DefinitionsError> {
    let path = data_dir.join(DEFINITIONS_FILE_NAME);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(DefinitionsError::Read { path, source }),
    };
    let file: DefinitionsFile =
        serde_json::from_str(&raw).map_err(|err| DefinitionsError::Parse {
            path,
            message: err.to_string(),
        })?;
    Ok(Some(file.alarms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_not_applied_and_a_bad_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).unwrap().is_none());

        std::fs::write(
            dir.path().join(DEFINITIONS_FILE_NAME),
            r#"{"alarms":{"a1":{"source":{"kind":"bit","tag":"T1","activeWhen":true},"ackMode":"manual"}}}"#,
        )
        .unwrap();
        let specs = load(dir.path()).unwrap().unwrap();
        assert_eq!(specs["a1"].source.tag(), "T1");

        std::fs::write(dir.path().join(DEFINITIONS_FILE_NAME), r#"{"alarm":{}}"#).unwrap();
        assert!(matches!(
            load(dir.path()),
            Err(DefinitionsError::Parse { .. })
        ));
    }
}
