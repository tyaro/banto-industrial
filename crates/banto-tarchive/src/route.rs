//! 読み分けの判断（設計書 §6）と、tstore のファイルを消してよいかの判定（§8）。
//!
//! どちらも「その元に、**今も有効な印**があるか」という 1 つの述語（[`valid_manifest`]）で
//! 決める。有効とは:
//!
//! 1. 同じ元の印（ファイル名と id が同じ。[`SourceRef::same_source`]）で、
//! 2. 一覧のファイルがそろっていて（[`CheckedManifest::is_complete`]）、
//! 3. tstore のファイルが残っていれば、印の元の版が**今の版と一致**する
//!    （[`TstoreFile::is_at`]）。
//!
//! tstore のファイルが消えた後は Parquet が正で、3 の代わりに次の決まりにする。その元の
//! **一番新しい世代の印**（そろっていなくても）の元の版が正しい版で、使えるのは、その版と
//! 同じ版の、そろった世代だけ。版の違う古い世代へは黙って戻らず、欠測（[`Tier::Missing`]）に
//! する（新しい世代が置き換えた補正前の値を返さないため）。
//!
//! **読めなかった印**（最終の名前はあるが壊れていて `manifests` に入れられないもの）は、呼ぶ側が
//! 一覧で拾い、名前だけをほどいて `unreadable` に渡す（[`crate::naming::parse_manifest_file_name`]。
//! 一時の名前は拾わない）。tstore が消えた後で、一番新しい世代が読めない印なら、その版は確かめ
//! られないので古い世代へ戻らず欠測にする。tstore が残っていれば読み先は変わらないが、読めない
//! 新しい世代がある間は消さない（消すと欠測になるため）。読めない印だけで元の `SourceRef` が
//! 無い元は [`route_sources`] に出ない（呼ぶ側が欠測として扱う）。
//!
//! 有効な印が複数の世代にあれば、世代の一番大きいものを使う。
//!
//! ここは純関数だけ。tstore のファイルの列挙・版の読み出し・印の読み込みと確かめは呼ぶ側が
//! 済ませて渡す。

use std::collections::BTreeMap;

use crate::manifest::SourceVersion;
use crate::naming::ManifestName;
use crate::source::{cmp_write_order, SourceRef};
use crate::verify::CheckedManifest;

/// いま置き場にある tstore のファイル 1 つの姿。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TstoreFile {
    pub source: SourceRef,
    /// 今の `TsReader::data_version`。版の数を持たない古いファイルは `None`。
    pub data_version: Option<i64>,
    /// 版の数を持たない古いファイルの、**今の**中身のハッシュ（書き出しのときと同じ作り方）。
    /// 読み直して作る重い値なので、要るときだけ呼ぶ側が入れる。`None` のままなら、古い
    /// ファイルの印は「一致を確かめられない」ので有効としない（1 段目から読み、消さない）。
    pub content_hash: Option<String>,
}

impl TstoreFile {
    /// このファイルが、印の書き出しのときの版のままか。
    pub fn is_at(&self, version: &SourceVersion) -> bool {
        match version {
            SourceVersion::DataVersion(version) => self.data_version == Some(*version),
            // 版の数を持つファイルは数で比べる。ハッシュの印とは一致させない。
            SourceVersion::ContentHash(hash) => {
                self.data_version.is_none() && self.content_hash.as_deref() == Some(hash.as_str())
            }
        }
    }
}

/// `source` の今も有効な印（モジュール冒頭の 1〜3）。`tstore` はその元のファイルが残って
/// いれば渡す（`source` と同じ元であること）。
pub fn valid_manifest<'a>(
    source: &SourceRef,
    tstore: Option<&TstoreFile>,
    manifests: &'a [CheckedManifest],
    unreadable: &[ManifestName],
) -> Option<&'a CheckedManifest> {
    debug_assert!(tstore.is_none_or(|file| file.source.same_source(source)));
    let same_source = || {
        manifests
            .iter()
            .filter(|checked| checked.manifest().source.same_source(source))
    };
    let newest_unreadable = newest_unreadable_generation(source, unreadable);
    let current = |checked: &&CheckedManifest| match tstore {
        Some(file) => file.is_at(&checked.manifest().source_version),
        None => {
            // tstore が消えた後: 一番新しい世代（そろっていなくても）の版だけが正しい版。
            // 読めない印が一番新しければ、版を確かめられないので使えない。
            same_source()
                .max_by_key(|newest| newest.manifest().generation)
                .is_some_and(|newest| {
                    newest_unreadable.is_none_or(|g| g < newest.manifest().generation)
                        && newest.manifest().source_version == checked.manifest().source_version
                })
        }
    };
    same_source()
        .filter(|checked| checked.is_complete() && current(checked))
        .max_by_key(|checked| checked.manifest().generation)
}

/// `source` の読めなかった印のうち、一番新しい世代。
fn newest_unreadable_generation(source: &SourceRef, unreadable: &[ManifestName]) -> Option<u32> {
    unreadable
        .iter()
        .filter(|name| name.names(source))
        .map(|name| name.generation)
        .max()
}

/// 元 1 つをどこから読むか（設計書 §6 の 1〜3）。使う元は必ず 1 つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier<'a> {
    /// 2 段目（この印の成果物）。
    Archive(&'a CheckedManifest),
    /// 1 段目（tstore の SQLite）。
    Tstore,
    /// 欠測。元があった証拠（無効な印）はあるが、読める物が無い。
    Missing,
}

/// 長く残す対象から外したタグ（§6 の例外、§8 の「外す印」）を、その元のどこから読むか。
/// 扱い（どのタグが外れているか）は後の段。ここは判断の口だけ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExcludedTagTier {
    /// tstore のファイルが残っている間は、そのタグだけ SQLite から読む。
    Tstore,
    /// tstore のファイルが消えた後は欠測。
    Missing,
}

/// 元 1 つの読み分けの結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceRoute<'a> {
    pub source: &'a SourceRef,
    /// 置き場に残っている tstore のファイル（消えていれば `None`）。
    pub tstore: Option<&'a TstoreFile>,
    pub tier: Tier<'a>,
}

impl SourceRoute<'_> {
    /// 外す印のタグの読み先。2 段目から読む元でも、tstore が残っていればそこから読む。
    pub fn excluded_tag_tier(&self) -> ExcludedTagTier {
        match self.tstore {
            Some(_) => ExcludedTagTier::Tstore,
            None => ExcludedTagTier::Missing,
        }
    }
}

/// 元ごとの読み分け（設計書 §6）。
///
/// 元は、tstore のファイルの一覧と、印の一覧（tstore のファイルが消えた後も残る）を合わせて
/// 知る。名前が同じでも id が違えば別の元として別々に返す（§7）。結果は「後から書かれた方」が
/// 後ろに来る順（[`cmp_write_order`]）なので、同じ時刻の値は後ろの元のものを使えばよい。
///
/// `tstore_files` に同じ元を 2 度入れない（入れたら最初の 1 つを使う）。日付では絞らない
/// （渡した全部の元について答える。読む日 D の値は前後の日のファイルにもありうるので、呼ぶ側は
/// D の `ptime` が入りうる窓のファイル、つまり名前の日付 ±1 日に限らず、ファイルの `ptime` の
/// 範囲が D に届くものを渡す）。
pub fn route_sources<'a>(
    tstore_files: &'a [TstoreFile],
    manifests: &'a [CheckedManifest],
    unreadable: &[ManifestName],
) -> Vec<SourceRoute<'a>> {
    type Key<'a> = (&'a str, Option<&'a str>);
    let key = |source: &'a SourceRef| -> Key<'a> { (source.file_name(), source.file_id()) };
    let mut sources: BTreeMap<Key<'a>, (&'a SourceRef, Option<&'a TstoreFile>)> = BTreeMap::new();
    for file in tstore_files {
        sources
            .entry(key(&file.source))
            .or_insert((&file.source, Some(file)));
    }
    for checked in manifests {
        let source = &checked.manifest().source;
        sources.entry(key(source)).or_insert((source, None));
    }
    let mut routes: Vec<SourceRoute<'a>> = sources
        .into_values()
        .map(|(source, tstore)| {
            let tier = match (
                valid_manifest(source, tstore, manifests, unreadable),
                tstore,
            ) {
                (Some(manifest), _) => Tier::Archive(manifest),
                (None, Some(_)) => Tier::Tstore,
                (None, None) => Tier::Missing,
            };
            SourceRoute {
                source,
                tstore,
                tier,
            }
        })
        .collect();
    routes.sort_by(|a, b| cmp_write_order(a.source, b.source));
    routes
}

/// tstore のファイルを保持の期限で消してよいか（設計書 §8）。**今の版と一致する有効な印が
/// あるときだけ**真。印が無い・一覧が欠けている・版が古い（作り直しが済んでいない）ファイルは、
/// 唯一の新しい元なので残す。
///
/// 約束: `file` の版を読むところからファイルを消すところまでを、**tstore の書き手のロックの下で
/// 続けて**行う（確かめてから消すまでの間に元が変わらないように。`TsWriter::prune_files` と同じ
/// 場所。配線は段 3）。`manifests` もその場で確かめ直したもの（[`CheckedManifest::check`]）を渡す。
/// 版の数を持たない古いファイルは、`content_hash` を入れない限り偽。
///
/// 有効な印より新しい世代に読めない印（`unreadable`）があるときも偽（消すと、その印のせいで
/// 欠測になるため）。
pub fn may_delete_tstore_file(
    file: &TstoreFile,
    manifests: &[CheckedManifest],
    unreadable: &[ManifestName],
) -> bool {
    valid_manifest(&file.source, Some(file), manifests, unreadable).is_some_and(|valid| {
        newest_unreadable_generation(&file.source, unreadable)
            .is_none_or(|g| g < valid.manifest().generation)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::testing::{manifest, source};
    use crate::verify::testing::{complete, incomplete};

    const NAME: &str = "20261205-001.sqlite3";
    const GROUPS: &[(&str, u32, i64, i64)] = &[("g", 1, 0, 9)];

    fn file(source: &SourceRef, data_version: Option<i64>) -> TstoreFile {
        TstoreFile {
            source: source.clone(),
            data_version,
            content_hash: None,
        }
    }

    fn at(source: &SourceRef, generation: u32, version: i64) -> crate::manifest::Manifest {
        manifest(
            source,
            generation,
            SourceVersion::DataVersion(version),
            GROUPS,
        )
    }

    fn tiers<'a>(routes: &[SourceRoute<'a>]) -> Vec<Tier<'a>> {
        routes.iter().map(|route| route.tier).collect()
    }

    /// 元 1 つについての総当たり: tstore の有無・版 × 印の状態。
    #[test]
    fn single_source_decision_table() {
        let src = source(NAME, Some("aa"), 0);
        enum M {
            None,
            Complete(i64),
            Incomplete(i64),
        }
        enum Want {
            Archive,
            Tstore,
            Missing,
            /// 元そのものが一覧に出ない。
            Absent,
        }
        let table = [
            // (tstore の今の版, 印, 読み先, 消してよいか)
            (Some(7), M::Complete(7), Want::Archive, true),
            // 版が合わない印は無効で 1 段目。作り直すまで消さない。
            (Some(8), M::Complete(7), Want::Tstore, false),
            // 一覧が欠けた印は無効。
            (Some(7), M::Incomplete(7), Want::Tstore, false),
            (Some(7), M::None, Want::Tstore, false),
            // tstore が消えた後は Parquet が正（版は比べる相手が無い）。
            (None, M::Complete(7), Want::Archive, false),
            (None, M::Incomplete(7), Want::Missing, false),
            (None, M::None, Want::Absent, false),
        ];
        for (i, (current, m, want, deletable)) in table.into_iter().enumerate() {
            let files: Vec<TstoreFile> = current.map(|v| file(&src, Some(v))).into_iter().collect();
            let manifests: Vec<CheckedManifest> = match m {
                M::None => vec![],
                M::Complete(v) => vec![complete(at(&src, 1, v))],
                M::Incomplete(v) => vec![incomplete(at(&src, 1, v))],
            };
            let routes = route_sources(&files, &manifests, &[]);
            match want {
                Want::Absent => assert!(routes.is_empty(), "行 {i}"),
                Want::Archive => {
                    assert_eq!(tiers(&routes), [Tier::Archive(&manifests[0])], "行 {i}")
                }
                Want::Tstore => assert_eq!(tiers(&routes), [Tier::Tstore], "行 {i}"),
                Want::Missing => assert_eq!(tiers(&routes), [Tier::Missing], "行 {i}"),
            }
            if let Some(f) = files.first() {
                assert_eq!(
                    may_delete_tstore_file(f, &manifests, &[]),
                    deletable,
                    "行 {i}"
                );
                assert_eq!(routes[0].tstore, Some(f), "行 {i}");
            }
        }
    }

    #[test]
    fn the_source_is_known_from_the_manifest_after_the_tstore_file_is_gone() {
        let src = source(NAME, Some("aa"), 123);
        let manifests = [complete(at(&src, 1, 7))];
        let routes = route_sources(&[], &manifests, &[]);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].source, &src);
        assert_eq!(routes[0].tstore, None);
        assert_eq!(routes[0].tier, Tier::Archive(&manifests[0]));
    }

    #[test]
    fn a_recreated_file_with_the_same_name_is_a_separate_source() {
        // 前の元（id aa）は tstore から消えて印だけが残り、同じ名前で作り直された（id bb）。
        let old = source(NAME, Some("aa"), 100);
        let recreated = source(NAME, Some("bb"), 200);
        let manifests = [complete(at(&old, 1, 7))];
        // 版の数がたまたま同じでも、前の印を新しいファイルの印として使わない。
        let files = [file(&recreated, Some(7))];
        let routes = route_sources(&files, &manifests, &[]);
        assert_eq!(routes.len(), 2);
        // 後から作られた方が後ろ。
        assert_eq!(routes[0].source, &old);
        assert_eq!(routes[0].tier, Tier::Archive(&manifests[0]));
        assert_eq!(routes[0].tstore, None);
        assert_eq!(routes[1].source, &recreated);
        assert_eq!(routes[1].tier, Tier::Tstore);
        // 新しいファイルは自分の印を持つまで消せない。
        assert!(!may_delete_tstore_file(&files[0], &manifests, &[]));
    }

    #[test]
    fn a_legacy_file_without_id_is_not_matched_by_a_manifest_with_an_id() {
        let legacy = source(NAME, None, 100);
        let with_id = source(NAME, Some("aa"), 100);
        let manifests = [complete(at(&with_id, 1, 7))];
        let files = [file(&legacy, Some(7))];
        let routes = route_sources(&files, &manifests, &[]);
        assert_eq!(routes.len(), 2);
        assert!(routes
            .iter()
            .any(|r| r.source == &legacy && r.tier == Tier::Tstore));
        assert!(!may_delete_tstore_file(&files[0], &manifests, &[]));
    }

    #[test]
    fn a_legacy_file_without_version_needs_the_current_content_hash() {
        let legacy = source(NAME, None, 100);
        let manifests = [complete(manifest(
            &legacy,
            1,
            SourceVersion::ContentHash("abc".into()),
            GROUPS,
        ))];
        let with_hash = |hash: Option<&str>| TstoreFile {
            source: legacy.clone(),
            data_version: None,
            content_hash: hash.map(str::to_string),
        };
        // 今のハッシュを読み直していなければ、一致を確かめられないので 1 段目・消さない。
        let unknown = [with_hash(None)];
        assert_eq!(
            tiers(&route_sources(&unknown, &manifests, &[])),
            [Tier::Tstore]
        );
        assert!(!may_delete_tstore_file(&unknown[0], &manifests, &[]));
        // 一致すれば 2 段目・消してよい。
        let same = [with_hash(Some("abc"))];
        assert_eq!(
            tiers(&route_sources(&same, &manifests, &[])),
            [Tier::Archive(&manifests[0])]
        );
        assert!(may_delete_tstore_file(&same[0], &manifests, &[]));
        // 変わっていれば 1 段目。
        let changed = [with_hash(Some("xyz"))];
        assert_eq!(
            tiers(&route_sources(&changed, &manifests, &[])),
            [Tier::Tstore]
        );
        assert!(!may_delete_tstore_file(&changed[0], &manifests, &[]));
        // tstore が消えた後は印をそのまま使う。
        assert_eq!(
            tiers(&route_sources(&[], &manifests, &[])),
            [Tier::Archive(&manifests[0])]
        );
    }

    #[test]
    fn version_kinds_do_not_cross_match() {
        let src = source(NAME, Some("aa"), 0);
        // 版の数を持つファイルは、ハッシュが同じでもハッシュの印と一致させない。
        let f = TstoreFile {
            source: src.clone(),
            data_version: Some(1),
            content_hash: Some("abc".into()),
        };
        assert!(!f.is_at(&SourceVersion::ContentHash("abc".into())));
        assert!(f.is_at(&SourceVersion::DataVersion(1)));
        // 版の数の無いファイルは、数の印と一致しない。
        assert!(!file(&src, None).is_at(&SourceVersion::DataVersion(0)));
    }

    #[test]
    fn with_two_generations_the_newer_valid_one_is_used() {
        let src = source(NAME, Some("aa"), 0);
        // 世代 1 は版 7、作り直した世代 2 は版 9。入力の並びには左右されない。
        let manifests = [complete(at(&src, 2, 9)), complete(at(&src, 1, 7))];
        let files = [file(&src, Some(9))];
        assert_eq!(
            tiers(&route_sources(&files, &manifests, &[])),
            [Tier::Archive(&manifests[0])]
        );
        assert!(may_delete_tstore_file(&files[0], &manifests, &[]));
        // tstore が消えた後も新しい世代。
        assert_eq!(
            tiers(&route_sources(&[], &manifests, &[])),
            [Tier::Archive(&manifests[0])]
        );
        // 元がさらに進んだ（版 10）: どの世代も今の版と合わないので 1 段目。古い世代へ戻らない。
        let moved = [file(&src, Some(10))];
        assert_eq!(
            tiers(&route_sources(&moved, &manifests, &[])),
            [Tier::Tstore]
        );
        assert!(!may_delete_tstore_file(&moved[0], &manifests, &[]));
    }

    #[test]
    fn a_broken_newer_generation_is_not_used() {
        let src = source(NAME, Some("aa"), 0);
        let manifests = [complete(at(&src, 1, 7)), incomplete(at(&src, 2, 9))];
        // tstore が残っている（版 9）: 世代 2 は欠け、世代 1 は版が古い → 1 段目・消さない。
        let files = [file(&src, Some(9))];
        assert_eq!(
            tiers(&route_sources(&files, &manifests, &[])),
            [Tier::Tstore]
        );
        assert!(!may_delete_tstore_file(&files[0], &manifests, &[]));
        // tstore が消えた後: 一番新しい世代（2、版 9）がそろっていない。版 7 の世代 1 へは
        // 黙って戻らず、欠測。
        assert_eq!(tiers(&route_sources(&[], &manifests, &[])), [Tier::Missing]);
    }

    #[test]
    fn a_broken_newer_generation_falls_back_only_to_the_same_version() {
        let src = source(NAME, Some("aa"), 0);
        // 世代 2 は欠けるが、世代 1 と同じ版 9。tstore が消えた後は世代 1 を使ってよい。
        let manifests = [complete(at(&src, 1, 9)), incomplete(at(&src, 2, 9))];
        assert_eq!(
            tiers(&route_sources(&[], &manifests, &[])),
            [Tier::Archive(&manifests[0])]
        );
    }

    #[test]
    fn routes_are_per_file_and_in_write_order() {
        // 1 日が連番で 3 つに分かれ、001 は書き出し済みで tstore から消え、002 は書き出し済みで
        // tstore も残り、003 はまだ。
        let s1 = source("20261205-001.sqlite3", Some("a1"), 10);
        let s2 = source("20261205-002.sqlite3", Some("a2"), 20);
        let s3 = source("20261205-003.sqlite3", Some("a3"), 30);
        let manifests = [complete(at(&s2, 1, 5)), complete(at(&s1, 1, 4))];
        let files = [file(&s3, Some(1)), file(&s2, Some(5))];
        let routes = route_sources(&files, &manifests, &[]);
        assert_eq!(
            routes.iter().map(|r| r.source).collect::<Vec<_>>(),
            [&s1, &s2, &s3]
        );
        assert_eq!(
            tiers(&routes),
            [
                Tier::Archive(&manifests[1]),
                Tier::Archive(&manifests[0]),
                Tier::Tstore
            ]
        );
        // 外す印のタグ: tstore が残っている元だけ SQLite から。
        assert_eq!(
            routes
                .iter()
                .map(SourceRoute::excluded_tag_tier)
                .collect::<Vec<_>>(),
            [
                ExcludedTagTier::Missing,
                ExcludedTagTier::Tstore,
                ExcludedTagTier::Tstore
            ]
        );
    }

    fn marker(source: &SourceRef, generation: u32) -> ManifestName {
        crate::naming::parse_manifest_file_name(&crate::naming::manifest_file_name(
            source, generation,
        ))
        .unwrap()
    }

    #[test]
    fn an_unreadable_newest_marker_makes_the_source_missing_after_the_tstore_is_gone() {
        let src = source(NAME, Some("aa"), 0);
        let manifests = [complete(at(&src, 1, 7))];
        let broken = [marker(&src, 2)];
        assert_eq!(
            tiers(&route_sources(&[], &manifests, &broken)),
            [Tier::Missing]
        );
        assert!(valid_manifest(&src, None, &manifests, &broken).is_none());
        // 古い世代の読めない印は、そろった新しい世代があれば関係ない。
        let old = [marker(&src, 0)];
        assert_eq!(
            tiers(&route_sources(&[], &manifests, &old)),
            [Tier::Archive(&manifests[0])]
        );
    }

    #[test]
    fn an_unreadable_newer_marker_blocks_deleting_but_not_reading_while_the_tstore_stays() {
        let src = source(NAME, Some("aa"), 0);
        let manifests = [complete(at(&src, 1, 7))];
        let files = [file(&src, Some(7))];
        let broken = [marker(&src, 2)];
        assert_eq!(
            tiers(&route_sources(&files, &manifests, &broken)),
            [Tier::Archive(&manifests[0])]
        );
        assert!(!may_delete_tstore_file(&files[0], &manifests, &broken));
        assert!(may_delete_tstore_file(
            &files[0],
            &manifests,
            &[marker(&src, 0)]
        ));
    }

    #[test]
    fn unreadable_markers_of_another_source_are_ignored() {
        let src = source(NAME, Some("aa"), 0);
        let other_id = source(NAME, Some("bb"), 0);
        let other_name = source("20261205-002.sqlite3", Some("aa"), 0);
        let no_id = source(NAME, None, 0);
        let manifests = [complete(at(&src, 1, 7))];
        let files = [file(&src, Some(7))];
        let broken = [
            marker(&other_id, 5),
            marker(&other_name, 5),
            marker(&no_id, 5),
        ];
        assert_eq!(
            tiers(&route_sources(&[], &manifests, &broken)),
            [Tier::Archive(&manifests[0])]
        );
        assert!(may_delete_tstore_file(&files[0], &manifests, &broken));
    }
}
