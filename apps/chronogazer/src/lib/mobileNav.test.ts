import { describe, expect, it } from 'vitest';
import { resolveHamburgerTarget } from './mobileNav';

describe('resolveHamburgerTarget', () => {
	it('ドロワーのときは開閉、そうでなければ折り畳み', () => {
		expect(resolveHamburgerTarget(true)).toBe('offcanvas');
		expect(resolveHamburgerTarget(false)).toBe('desktop-collapse');
	});
});
