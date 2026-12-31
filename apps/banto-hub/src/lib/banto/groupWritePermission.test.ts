import { describe, expect, it } from 'vitest';
import {
	writePermissionConfirm,
	writePermissionStateLabel,
	type GroupWritePermission
} from './groupWritePermission.js';

const tags = (n: number) =>
	Array.from({ length: n }, (_, i) => ({ id: i + 1, name: 't' + (i + 1) }));

function info(over: Partial<GroupWritePermission>): GroupWritePermission {
	return {
		groupId: 1,
		writable: false,
		applied: true,
		tagCount: 0,
		switchedTags: [],
		readOnlyTags: [],
		heartbeatTags: [],
		writeRoutes: ['rest', 'grpc', 'mcp'],
		confirmation: 'c',
		...over
	};
}

describe('writePermissionStateLabel', () => {
	it('許可と読み取り専用', () => {
		expect(writePermissionStateLabel(true)).toBe('許可');
		expect(writePermissionStateLabel(false)).toBe('読み取り専用');
	});
});

describe('writePermissionConfirm', () => {
	it('許可する: 0 件・経路なし', () => {
		expect(writePermissionConfirm('g', info({ writeRoutes: [] }))).toEqual({
			title: 'ほかのアプリからの書込みを許可しますか？',
			message:
				'「g」で書けるようになるタグはありません。\n\n書込みに使える公開中の経路はありません。',
			confirmLabel: '許可する',
			danger: false
		});
	});

	it('許可する: 1 件・経路・印の件数', () => {
		const { message } = writePermissionConfirm(
			'g',
			info({ switchedTags: tags(1), readOnlyTags: tags(2), writeRoutes: ['rest', 'mcp'] })
		);
		expect(message).toBe(
			'「g」で書けるようになるタグ 1 件\nt1\n\n' +
				'書込みに使える公開中の経路: REST・MCP\n\n' +
				'「以前の設定で読み取り専用」のタグ 2 件は、読み取り専用のままです。'
		);
	});

	it('読み取り専用にする: 多数は先頭 5 件と残りの件数だけ。経路と印は出さない', () => {
		expect(
			writePermissionConfirm(
				'g',
				info({ writable: true, switchedTags: tags(12), readOnlyTags: tags(2) })
			)
		).toEqual({
			title: '読み取り専用にしますか？',
			message: '「g」で書けなくなるタグ 12 件\nt1、t2、t3、t4、t5 ほか 7 件',
			confirmLabel: '読み取り専用にする',
			danger: true
		});
	});

	it('ちょうど 5 件は「ほか」を付けない', () => {
		const { message } = writePermissionConfirm(
			'g',
			info({ writable: true, switchedTags: tags(5) })
		);
		expect(message).not.toContain('ほか');
		expect(message).toContain('t5');
	});
});
