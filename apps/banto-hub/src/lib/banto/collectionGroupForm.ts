/**
 * T18-6b（TAG-UX-7/TAG-UX-8、2026-08-27 オーナー決定「収集グループの作成／
 * 再設定を Drawer に寄せる」）: `CollectionGroupDrawer.svelte`（
 * `collection-groups/+page.svelte` と将来のタグツリー右クリック（T18-6d）
 * 双方から使う共通部品）が必要とする、依存ゼロの純関数・定数・フォーム状態の
 * 型だけを切り出す。T18-6a の `plcConnectionForm.ts` と同じ方針 — Svelte 側は
 * `$state`/DOM 組み立てに専念させ、ここに置く関数はスナップショット値だけを
 * 引数に取り、テストしやすく保つ。
 *
 * 本モジュールが担う3つの役割:
 *
 * 1. **フォーム状態の組み立て**（旧 `collection-groups/+page.svelte` が
 *    ページ内に持っていた `FormState`/`blankForm`/`formFromGroup`/`toInput`
 *    を無改変で移設 — 検証・既定値を一切変えていない）。
 * 2. **新規作成時の連番名プリフィル**（TAG-UX-8「空欄で出さず `group1` の
 *    ように、既存のグループ名と衝突しない最小の連番を初期値に入れる」）:
 *    {@link nextGroupName}。採番ロジック自体は `plcConnectionForm.ts` の
 *    `nextConnectionName` と共通の {@link nextSequentialName}
 *    （`sequentialName.ts`）を使う。
 * 3. **収集周期の既定値**（T19 S1-b UX-32）: {@link DEFAULT_PERIOD_MS}。
 *
 * 修正1（実機で再現した不具合、2026-08-31 オーナー報告）: {@link nextGroupName}
 * は既存レコード名に加えて `pendingNames`（pending queue 内の未適用の作成分
 * の名前 - `pendingCreateNames.ts::pendingCreateNames` で抽出したもの）も
 * 衝突候補として受け取れる。収集稼働中の作成は 202 でキューに入るだけで
 * DB（＝ `existingNames`）には現れないため、`pendingNames` を見ないと
 * 「稼働中に同じ Drawer を複数回開くと毎回同じ名前が提案され、後から一括
 * 適用すると名前の一意制約で全滅する」（オーナーが実機で再現: 収集稼働中に
 * 3回作成 → 3回とも `group1` が提案され全部衝突）。
 */
import { nextSequentialName } from './sequentialName';
import type { CollectionGroup, CollectionGroupInput } from './tagRegistryAdmin';

/**
 * S3（docs/hub/banto-hub-external-db-design.md §4.2、2026-09-06 オーナー決定）:
 * `querySql` の長さ上限 - mirrors
 * `crates/banto-tags/src/collection_group.rs::MAX_QUERY_SQL_LEN`。この
 * ファイルの「依存ゼロ」方針（`DEFAULT_PERIOD_MS`の doc comment参照）に
 * 合わせ、`tagRegistryAdmin.ts` から値 import せずここに複製する。
 */
export const MAX_QUERY_SQL_LEN = 8192;

/**
 * T19 S1-b（UX-32、docs/hub/banto-hub-t19-design.md §5.2「現行は
 * `ALLOWED_PERIOD_MS[0]` = 100ms。UX-32 で 1s へ変更する」、2026-09-02
 * オーナー決定）: 収集グループ新規作成フォームの収集周期の既定値。
 * `crates/banto-tags/src/collection_group.rs::ALLOWED_PERIOD_MS` の並び
 * （`[100, 200, 500, 1000, 2000, 5000, 10000, 60000]`）はそのまま
 * （100ms も引き続き選べる）— 変わるのは新規作成時に最初から選ばれている
 * 値だけ。ここにローカル定数として持つ理由はモジュール冒頭コメントの
 * 「依存ゼロの純関数」方針と同じ — `tagRegistryAdmin.ts` から値としての
 * `ALLOWED_PERIOD_MS` を import すると `@banto/admin-core` を推移的に
 * 引き込み、この最小 vitest 構成が壊れる（{@link blankGroupForm} の
 * doc comment 参照）。
 */
export const DEFAULT_PERIOD_MS = 1000;

/**
 * TAG-UX-8: 新規作成フォームの名前プリフィル。`prefix`（既定 `"group"`）に
 * 続く数字部分だけを見て、`existingNames` と `pendingNames` の両方に
 * 含まれない最小の正整数を選ぶ（挙動は `plcConnectionForm.ts::
 * nextConnectionName` と同一 - {@link nextSequentialName} を参照）。
 *
 * `pendingNames` は既定 `[]`（省略可）- 呼び出し側が pending queue の
 * 取得に失敗した場合や、まだ取得前の初期表示ではこの引数を省略して
 * `existingNames` だけで採番してよい（モジュール doc comment の修正1参照）。
 */
export function nextGroupName(
	existingNames: readonly string[],
	prefix = 'group',
	pendingNames: readonly string[] = []
): string {
	return nextSequentialName([...existingNames, ...pendingNames], prefix);
}

/** 編集フォーム状態（作成/編集共通）。数値入力は文字列で保持し、空欄=未設定。 */
export interface CollectionGroupFormState {
	name: string;
	plcConnectionId: string;
	periodMs: string;
	enabled: boolean;
	/**
	 * T19 S1-b（UX-34、2026-09-02 オーナー決定「グループ単位の既定値は
	 * DB 列に持つ」）: このグループへ新規タグを登録するときの `writable`
	 * チェックボックスの既定値。サーバー側 `CollectionGroup.defaultWritable`
	 * と1対1（`periodMs`/`enabled` と同じ、単純なフォームフィールド）。
	 */
	defaultWritable: boolean;
	/**
	 * S3（docs/hub/banto-hub-external-db-design.md §4.1・§4.2）: `protocol ===
	 * 'postgres'` 接続配下のグループが1周期ごとに実行する SELECT 文。
	 * postgres 以外の接続配下では常に空文字列（未使用）のまま - サーバー側
	 * `CollectionGroup.querySql` と同じ「postgres でだけ意味を持つ」規約。
	 */
	querySql: string;
}

/**
 * 新規作成フォームの初期値。`name`/`plcConnectionId` はここでは空
 * （`plcConnectionId` は接続の既定を持たない）のまま返す — TAG-UX-8 の連番
 * プリフィルと T18-6d 向けの接続プリセットは、呼び出し側
 * （`CollectionGroupDrawer.svelte`）が `blankGroupForm()` の直後に代入する
 * （`plcConnectionForm.ts::blankConnectionForm` と同じ役割分担）。
 *
 * `defaultPeriodMs` は呼び出し側が渡す（T19 S1-b UX-32、2026-09-02
 * オーナー決定「収集周期の既定を 1s へ変更」— 旧実装の `ALLOWED_PERIOD_MS[0]`
 * = 100ms から `DEFAULT_PERIOD_MS` = 1000ms へ変更。選択肢
 * （`ALLOWED_PERIOD_MS`）自体は変えない、100ms も引き続き選べる）。
 * 本モジュールは「依存ゼロの純関数」方針
 * （冒頭コメント）を保つため `tagRegistryAdmin.ts` から値としての
 * `ALLOWED_PERIOD_MS` を import しない — `plcConnectionForm.ts` が
 * `DEFAULT_PORTS` をローカルに持つのと同じ理由に加えて、値 import は
 * `@banto/admin-core`（Svelte 5 rune を使う `.svelte.ts`）を推移的に
 * 引き込み、この最小 vitest 構成では `ReferenceError: $state is not
 * defined` になる（`tagRegistryAdmin.test.ts` の doc comment 参照）。
 * `type` import のみなら完全に消去されるため問題ない。
 */
export function blankGroupForm(defaultPeriodMs: number): CollectionGroupFormState {
	return {
		name: '',
		plcConnectionId: '',
		periodMs: String(defaultPeriodMs),
		enabled: true,
		// T19 S1-b（UX-34 全体方針「既定 ON」）: 新規グループ自体の既定値
		// も ON から始める（サーバー側の列既定値、`banto_tags::
		// collection_group::group_writable_default` と揃える）。
		defaultWritable: true,
		// S3: 新規作成は接続を選ぶまで postgres かどうか決まらないため
		// 空文字列から始める（`selectedIsDbSource`側で表示を出し分ける -
		// `CollectionGroupDrawer.svelte`参照）。
		querySql: ''
	};
}

/** 保存済みグループをフォーム状態へ変換する（編集フォームの初期値）。 */
export function groupToForm(g: CollectionGroup): CollectionGroupFormState {
	return {
		name: g.name,
		plcConnectionId: String(g.plcConnectionId),
		periodMs: String(g.periodMs),
		enabled: g.enabled,
		defaultWritable: g.defaultWritable,
		querySql: g.querySql ?? ''
	};
}

/**
 * フォーム状態を API 入力（`CollectionGroupInput`）へ変換する。
 *
 * S3: `isDbSource`（選択中の PLC 接続が `protocol === 'postgres'` か）を
 * 明示的に渡す - このモジュールは「依存ゼロの純関数」方針
 * （冒頭コメント）のため `tagRegistryAdmin.ts::isDbSourceConnection`を
 * 呼ばず、呼び出し側（`CollectionGroupDrawer.svelte`）が接続一覧から
 * 判定済みの真偽値だけを渡す。postgres でなければ `querySql` を送らない
 * （非 postgres での指定はサーバーが拒否する - `validateQuerySql`の
 * doc comment参照）。postgres で `form.querySql` が空白のみの場合も
 * 送らない（`undefined` にしてサーバー側の必須チェックへ委ねる - 空文字列
 * を送ると「空文字列を指定した」と「未指定」が区別できなくなるのを
 * 避ける）。
 */
export function formToGroupInput(
	form: CollectionGroupFormState,
	isDbSource: boolean
): CollectionGroupInput {
	const trimmedSql = form.querySql.trim();
	return {
		name: form.name,
		plcConnectionId: Number(form.plcConnectionId),
		periodMs: Number(form.periodMs),
		enabled: form.enabled,
		defaultWritable: form.defaultWritable,
		querySql: isDbSource && trimmedSql !== '' ? trimmedSql : undefined
	};
}

/**
 * S3（docs/hub/banto-hub-external-db-design.md §4.2「文の検証はベストエフォート」、
 * 実装指示2）: クライアント側の事前検証 - サーバー側
 * `crates/banto-tags/src/collection_group.rs::validate_query_sql` の
 * postgres 配下ルールをミラーする。
 * `plcConnectionForm.ts::validatePostgresFields`と同じ方針（サーバーの
 * 422を待たずクライアント側で弾く）。
 *
 * - postgres 以外の接続配下では常に空オブジェクト（このモジュールが送信時
 *   に`querySql`自体を送らないため、逆ルール「postgres以外での指定不可」に
 *   違反しようがない - `validatePostgresFields`の doc comment と同じ理由）。
 * - postgres配下: trim後非空・{@link MAX_QUERY_SQL_LEN}以内・先頭キーワードが
 *   `SELECT`/`WITH`（大文字小文字を問わない）・`;`を含まない、の4点。
 *   メッセージはサーバー側`validate_query_sql`と一字一句揃える。
 */
export function validateQuerySql(
	form: Pick<CollectionGroupFormState, 'querySql'>,
	isDbSource: boolean
): Record<string, string> {
	const errors: Record<string, string> = {};
	if (!isDbSource) return errors;

	const trimmed = form.querySql.trim();
	if (trimmed === '') {
		errors.querySql = '必須項目です';
		return errors;
	}
	if (Array.from(trimmed).length > MAX_QUERY_SQL_LEN) {
		errors.querySql = `${MAX_QUERY_SQL_LEN}文字以内で入力してください`;
		return errors;
	}
	if (trimmed.includes(';')) {
		errors.querySql = "SQL は単文で指定してください（';' は使用できません）";
		return errors;
	}
	const firstKeyword = /^[A-Za-z]+/.exec(trimmed)?.[0]?.toUpperCase() ?? '';
	if (firstKeyword !== 'SELECT' && firstKeyword !== 'WITH') {
		errors.querySql = 'SQL は SELECT または WITH で始まる必要があります';
	}
	return errors;
}
