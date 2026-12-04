import { describe, expect, it } from 'vitest';
import { resolveHamburgerTarget } from './mobileNav';

describe('resolveHamburgerTarget', () => {
	it('サイドバーがドロワーのときはオフキャンバスを対象にする', () => {
		expect(resolveHamburgerTarget(true)).toBe('offcanvas');
	});

	it('ドロワーでなければサイドバー折り畳みを対象にする', () => {
		expect(resolveHamburgerTarget(false)).toBe('desktop-collapse');
	});
});
