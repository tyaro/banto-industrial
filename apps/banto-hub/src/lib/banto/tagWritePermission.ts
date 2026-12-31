/**
 * まだ保存していない形（タグの追加・編集・複製・オフセットコピー）に書けるかの、画面の側の
 * 見込み（docs/simple-tag-setup-design.md §4.2）。保存済みのタグの可否は、サーバーが返す
 * `Tag.writable`（実効の値）をそのまま使う。最終の判断はサーバー。
 */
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

/** 保存した後の実効の可否の見込み（グループの許可・印・種類）。新しいタグは印なし。 */
export function predictedWritable(
	group: Pick<CollectionGroup, 'writable'> | undefined,
	readOnlyMark: boolean,
	traits: TagWriteTraits
): boolean {
	return group?.writable === true && !readOnlyMark && !isNeverWritable(traits);
}

/**
 * 複製・オフセットコピーで、書けないタグから書けるタグができるか（§4.4。追加の前に示す）。
 * 新しいタグには印が付かない。
 */
export function copyBecomesWritable(
	source: Pick<Tag, 'writable'>,
	group: Pick<CollectionGroup, 'writable'> | undefined,
	traits: TagWriteTraits
): boolean {
	return !source.writable && predictedWritable(group, false, traits);
}
