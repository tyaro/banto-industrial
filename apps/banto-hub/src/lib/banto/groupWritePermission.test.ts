import { describe, expect, it } from 'vitest';
import {
	clearReadOnlyConfirm,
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
		held: false,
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
		expect(writePermissionConfirm('g', info({ writeRoutes: [] }), true)).toEqual({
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
			info({ switchedTags: tags(1), readOnlyTags: tags(2), writeRoutes: ['rest', 'mcp'] }),
			true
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
				info({ writable: true, switchedTags: tags(12), readOnlyTags: tags(2) }),
				false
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
			info({ writable: true, switchedTags: tags(5) }),
			false
		);
		expect(message).not.toContain('ほか');
		expect(message).toContain('t5');
	});

	it('止まったグループを許可のまま設定し直す: 書けるタグ・経路・印の件数を出す', () => {
		expect(
			writePermissionConfirm(
				'g',
				info({
					writable: true,
					applied: false,
					held: true,
					switchedTags: tags(6),
					readOnlyTags: tags(2),
					writeRoutes: ['grpc']
				}),
				true
			)
		).toEqual({
			title: 'ほかのアプリからの書込みを再開しますか？',
			message:
				'「g」で書けるタグ 6 件\nt1、t2、t3、t4、t5 ほか 1 件\n\n' +
				'書込みに使える公開中の経路: gRPC\n\n' +
				'「以前の設定で読み取り専用」のタグ 2 件は、読み取り専用のままです。',
			confirmLabel: '再開する',
			danger: false
		});
	});

	it('止まったグループを読み取り専用のまま設定し直す: 書けるようになるタグとは出さない', () => {
		expect(
			writePermissionConfirm(
				'g',
				info({ applied: false, held: true, switchedTags: tags(3) }),
				false
			)
		).toEqual({
			title: '読み取り専用のまま設定し直しますか？',
			message: '「g」は読み取り専用のままです。',
			confirmLabel: '設定し直す',
			danger: false
		});
	});
});

describe('clearReadOnlyConfirm', () => {
	it('許可中のグループ: 書けるようになるタグ・経路・元に戻せないこと', () => {
		const shown = info({ writable: true, readOnlyTags: tags(9), writeRoutes: ['rest'] });
		expect(clearReadOnlyConfirm('g', shown, tags(7))).toEqual({
			title: 'グループの設定に合わせますか？',
			message:
				'「g」で書けるようになるタグ 7 件\nt1、t2、t3、t4、t5 ほか 2 件\n\n' +
				'書込みに使える公開中の経路: REST\n\nこの操作は元に戻せません。',
			confirmLabel: '合わせる',
			danger: true
		});
	});

	it('許可していないグループ: 今は読み取り専用のまま', () => {
		const { message } = clearReadOnlyConfirm('g', info({ readOnlyTags: tags(2) }), tags(1));
		expect(message).toBe(
			'「g」でグループの設定に合わせるタグ 1 件\nt1\n\n' +
				'今は読み取り専用のままです。グループの書込みを許可すると、書けるようになります。\n\n' +
				'この操作は元に戻せません。'
		);
	});
});
