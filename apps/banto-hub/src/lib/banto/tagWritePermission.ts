/**
 * タグに書けるかの、画面の側の見込み（docs/simple-tag-setup-design.md §4.2）。
 * 一覧の列と、保存前の確認が同じ答えを使う。最終の判断はサーバー。
 */
import type { CollectionGroup, Tag, TagKind } from './tagRegistryAdmin';

export interface TagWriteTraits {
	tagKind: TagKind;
	/** 属する接続のプロトコル。未選択なら `undefined`。 */
	protocol: string | undefined;
	/** `POST /api/tags/parse-addresses` の `writableArea`。未着・失敗は `undefined`（判定しない）。 */
	writableArea?: boolean;
}

/** 種類だけで書けないと分かるタグか（計算・db・push・読み取り専用の番地）。 */
export function isNeverWritable({ tagKind, protocol, writableArea }: TagWriteTraits): boolean {
	if (tagKind === 'computed' || tagKind === 'db') return true;
	return tagKind === 'plc' && (protocol === 'push' || writableArea === false);
}

/**
 * 仮の実効の可否（グループの許可・タグの印・種類）。保存済みのタグの読み取り専用の番地や
 * ドライバの能力は見ていない。管理の口の `writable` が実効の値になったら、その値に替える。
 */
export function provisionalWritable(
	group: Pick<CollectionGroup, 'writable'> | undefined,
	tag: Pick<Tag, 'writable'> | undefined,
	traits: TagWriteTraits
): boolean {
	return group?.writable === true && tag?.writable !== false && !isNeverWritable(traits);
}

/**
 * 複製・オフセットコピーで、書けないタグから書けるタグができるか（§4.4。追加の前に示す）。
 * 新しいタグには印が付かない。
 */
export function copyBecomesWritable(
	source: {
		group: Pick<CollectionGroup, 'writable'> | undefined;
		tag: Pick<Tag, 'writable'>;
		traits: TagWriteTraits;
	},
	copy: { group: Pick<CollectionGroup, 'writable'> | undefined; traits: TagWriteTraits }
): boolean {
	return (
		!provisionalWritable(source.group, source.tag, source.traits) &&
		provisionalWritable(copy.group, undefined, copy.traits)
	);
}
