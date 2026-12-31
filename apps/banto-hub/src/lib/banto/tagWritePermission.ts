/**
 * タグの書込みの可否の表示と、まだ保存していない形（タグの追加・編集・複製・オフセット
 * コピー）に書けるかの、画面の側の見込み（docs/simple-tag-setup-design.md §4.2）。保存済みの
 * タグの可否は、サーバーが返す `Tag.writable`（実効の値）と `Tag.notWritableReason` をそのまま
 * 使う。最終の判断はサーバー。
 */
import type { TagFormState } from './tagFormInput';
import { parseOptionalNumber } from './tagFormNumeric';
import type { CollectionGroup, Tag, TagKind } from './tagRegistryAdmin';

/** 書けない理由。並びはサーバーが調べる順（`write_permission.rs` の `NotWritableReason`）。 */
export type NotWritableReason =
	'kind' | 'address' | 'driver' | 'unknown' | 'group' | 'readOnlyMark';

/** 「以前の設定で読み取り専用」の印の呼び名。 */
export const READ_ONLY_MARK_LABEL = '以前の設定で読み取り専用';

const reasonLabels: Record<NotWritableReason, string> = {
	kind: '計算・DB・取り込みのタグ',
	address: '番地が読み取り専用',
	driver: '接続の種類が書込みに未対応',
	unknown: '番地を確認できない',
	group: 'グループが読み取り専用',
	readOnlyMark: READ_ONLY_MARK_LABEL
};

export function notWritableReasonLabel(reason: NotWritableReason): string {
	return reasonLabels[reason];
}

/** 一覧の「書き込み可」。グループが理由のときは、見出しに出ているので理由を省く。 */
export function writableCellLabel({ notWritableReason: reason }: Pick<Tag, 'notWritableReason'>) {
	if (reason === null) return 'はい';
	return reason === 'group' ? 'いいえ' : `いいえ（${notWritableReasonLabel(reason)}）`;
}

/** 保存前の確認の「書き込み許可」。`null` は書ける、`undefined` は未確認。 */
export function writePermissionLabel(reason: NotWritableReason | null | undefined): string {
	if (reason === undefined) return '未確認';
	return reason === null ? '許可' : `不許可（${notWritableReasonLabel(reason)}）`;
}

/** 「読み取り専用」を出すグループか。DB Source（SQL を持つ）はタグがいつも書けないので出さない。 */
export function isReadOnlyGroup(group: Pick<CollectionGroup, 'writable' | 'querySql'>): boolean {
	return !group.writable && group.querySql === null;
}

/** 外せる「以前の設定で読み取り専用」の印のあるタグか（サーバーの `readOnlyTags` と同じ）。 */
export function hasClearableMark(tag: Pick<Tag, 'readOnlyMark' | 'notWritableReason'>): boolean {
	return (
		tag.readOnlyMark &&
		(tag.notWritableReason === 'group' || tag.notWritableReason === 'readOnlyMark')
	);
}

export interface TagWriteTraits {
	tagKind: TagKind;
	/** 属する接続のプロトコル。未選択なら `undefined`。 */
	protocol: string | undefined;
	/** `POST /api/tags/parse-addresses` の `writableArea`。未着・失敗は `undefined`（判定しない）。 */
	writableArea?: boolean;
	/** ドライバが書込みに対応するか（`DriverInfo.capabilities.write`）。分からなければ `undefined`。 */
	driverWritable?: boolean;
}

/** 種類だけで分かる、書けない理由（計算・db・push・読み取り専用の番地とドライバ）。 */
function kindReason(traits: TagWriteTraits): NotWritableReason | null {
	const { tagKind, protocol, writableArea, driverWritable } = traits;
	if (tagKind === 'internal') return null;
	if (tagKind !== 'plc' || protocol === 'push') return 'kind';
	if (writableArea === false) return 'address';
	return driverWritable === false ? 'driver' : null;
}

/** 種類だけで書けないと分かるタグか。 */
export function isNeverWritable(traits: TagWriteTraits): boolean {
	return kindReason(traits) !== null;
}

/**
 * 書込みの種類（通常・生存信号）を決める条件。編集では番地とドライバの「書けない」で
 * 保存済みの種類を変えない（書けなくなる変更はサーバーが断る）。
 */
export function writeKindTraits(traits: TagWriteTraits, editing: boolean): TagWriteTraits {
	return editing ? { ...traits, writableArea: undefined, driverWritable: undefined } : traits;
}

/**
 * 保存した後に書けない理由の見込み（種類・グループの許可・印。書けるなら `null`）。新しい
 * タグは印なし。`undefined` は未確認（ほかの条件では書けるが、PLC タグの番地が未解析・解析失敗）。
 */
export function predictedReason(
	group: Pick<CollectionGroup, 'writable'> | undefined,
	readOnlyMark: boolean,
	traits: TagWriteTraits
): NotWritableReason | null | undefined {
	const reason = kindReason(traits);
	if (reason !== null) return reason;
	if (group?.writable !== true) return 'group';
	if (readOnlyMark) return 'readOnlyMark';
	return traits.tagKind === 'plc' && traits.writableArea === undefined ? undefined : null;
}

/**
 * 編集で、書込みの可否に効く欄が保存済みのタグのままか。そのままならサーバーの
 * `Tag.notWritableReason` を出せる。
 */
export function keepsSavedWritable(
	form: Pick<
		TagFormState,
		'tagKind' | 'collectionGroupId' | 'address' | 'dataType' | 'stringLength' | 'stringEncoding'
	>,
	saved: Tag
): boolean {
	return (
		form.tagKind === saved.tagKind &&
		form.collectionGroupId === String(saved.collectionGroupId) &&
		form.address === saved.address &&
		form.dataType === saved.dataType &&
		// 文字列長と文字コードは文字列の型でだけ効く。
		(form.dataType !== 'string' ||
			(parseOptionalNumber(form.stringLength) === (saved.stringLength ?? undefined) &&
				form.stringEncoding === saved.stringEncoding))
	);
}

/**
 * 複製・オフセットコピーで、書けないタグから書けるタグができるか（§4.4。追加の前に示す）。
 * 新しいタグには印が付かない。写しの可否が未確認の間も、安全側に倒して真にする。
 */
export function copyBecomesWritable(
	source: Pick<Tag, 'writable'>,
	group: Pick<CollectionGroup, 'writable'> | undefined,
	traits: TagWriteTraits
): boolean {
	return !source.writable && (predictedReason(group, false, traits) ?? null) === null;
}
