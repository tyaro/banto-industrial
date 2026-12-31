/**
 * タグの単票フォーム（`tags/+page.svelte`）の状態と、API の本文への変換。
 * 書込みの可否はグループの許可で決まるので、フォームにも本文にも `writable` を持たせない
 * （docs/simple-tag-setup-design.md §4.3）。
 */
import { effectiveWriteKind } from './heartbeat';
import { parseOptionalNumber } from './tagFormNumeric';
import type {
	StringEncoding,
	TagDataType,
	TagInput,
	TagKind,
	TagWriteKind
} from './tagRegistryAdmin';
import { isNeverWritable, type TagWriteTraits } from './tagWritePermission';

export interface TagFormState {
	name: string;
	comment: string;
	collectionGroupId: string;
	address: string;
	dataType: TagDataType;
	stringLength: string;
	stringEncoding: StringEncoding;
	rawLo: string;
	rawHi: string;
	engLo: string;
	engHi: string;
	unit: string;
	decimals: string;
	enabled: boolean;
	/** #1502: 書込みの種類。 */
	writeKind: TagWriteKind;
	/** T6-2: タグ種別。既定は `plc`。 */
	tagKind: TagKind;
	/** T6-2: 演算タグの式ソース（`tagKind === 'computed'` のときのみ表示・送信）。 */
	expression: string;
	/** T6-2: 内部タグの再起動時復元フラグ（`tagKind === 'internal'` のときのみ表示）。 */
	retain: boolean;
}

/**
 * `computed`/`internal` はアドレスを持たないので、隠れた欄に残った値を送らない。`db` の
 * `address` は結果列名。`expression` は `computed`、`retain` は `internal` だけが使う。
 */
export function tagFormToInput(
	form: TagFormState,
	target: Pick<TagWriteTraits, 'protocol' | 'writableArea' | 'driverWritable'>
): TagInput {
	const isString = form.dataType === 'string';
	return {
		name: form.name,
		comment: form.comment,
		collectionGroupId: Number(form.collectionGroupId),
		address: form.tagKind === 'plc' || form.tagKind === 'db' ? form.address : '',
		dataType: form.dataType,
		stringLength: isString ? parseOptionalNumber(form.stringLength) : undefined,
		stringEncoding: isString ? form.stringEncoding : undefined,
		rawLo: parseOptionalNumber(form.rawLo),
		rawHi: parseOptionalNumber(form.rawHi),
		engLo: parseOptionalNumber(form.engLo),
		engHi: parseOptionalNumber(form.engHi),
		unit: form.unit === '' ? undefined : form.unit,
		decimals: Number(form.decimals),
		enabled: form.enabled,
		writeKind: effectiveWriteKind(
			isNeverWritable({ tagKind: form.tagKind, ...target }),
			form.writeKind
		),
		tagKind: form.tagKind,
		expression: form.tagKind === 'computed' ? form.expression : undefined,
		retain: form.tagKind === 'internal' ? form.retain : false
	};
}
