/**
 * まだ保存していない形（タグの追加・編集・複製・オフセットコピー）に書けるかの、画面の側の
 * 見込み（docs/simple-tag-setup-design.md §4.2）。保存済みのタグの可否は、サーバーが返す
 * `Tag.writable`（実効の値）をそのまま使う。最終の判断はサーバー。
 */
import type { TagFormState } from './tagFormInput';
import { parseOptionalNumber } from './tagFormNumeric';
import type { CollectionGroup, Tag, TagKind } from './tagRegistryAdmin';

export interface TagWriteTraits {
	tagKind: TagKind;
	/** 属する接続のプロトコル。未選択なら `undefined`。 */
	protocol: string | undefined;
	/** `POST /api/tags/parse-addresses` の `writableArea`。未着・失敗は `undefined`（判定しない）。 */
	writableArea?: boolean;
	/** ドライバが書込みに対応するか（`DriverInfo.capabilities.write`）。分からなければ `undefined`。 */
	driverWritable?: boolean;
}

/** 種類だけで書けないと分かるタグか（計算・db・push・読み取り専用の番地とドライバ）。 */
export function isNeverWritable({
	tagKind,
	protocol,
	writableArea,
	driverWritable
}: TagWriteTraits): boolean {
	if (tagKind === 'computed' || tagKind === 'db') return true;
	return (
		tagKind === 'plc' && (protocol === 'push' || writableArea === false || driverWritable === false)
	);
}

/**
 * 書込みの種類（通常・生存信号）を決める条件。編集では番地とドライバの「書けない」で
 * 保存済みの種類を変えない（書けなくなる変更はサーバーが断る）。
 */
export function writeKindTraits(traits: TagWriteTraits, editing: boolean): TagWriteTraits {
	return editing ? { ...traits, writableArea: undefined, driverWritable: undefined } : traits;
}

/**
 * 保存した後の実効の可否の見込み（グループの許可・印・種類）。新しいタグは印なし。
 * `undefined` は未確認（ほかの条件では書けるが、PLC タグの番地が未解析・解析失敗）。
 */
export function predictedWritable(
	group: Pick<CollectionGroup, 'writable'> | undefined,
	readOnlyMark: boolean,
	traits: TagWriteTraits
): boolean | undefined {
	if (group?.writable !== true || readOnlyMark || isNeverWritable(traits)) return false;
	return traits.tagKind === 'plc' && traits.writableArea === undefined ? undefined : true;
}

/**
 * 編集で、書込みの可否に効く欄が保存済みのタグのままか。そのままならサーバーの
 * `Tag.writable` を出せる。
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
	return !source.writable && predictedWritable(group, false, traits) !== false;
}
