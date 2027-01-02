import { describe, expect, it } from 'vitest';
import { checkNewPassword, passwordChangeRequired } from './passwordChange';

describe('checkNewPassword', () => {
	it('8文字未満と、確認の不一致は断る', () => {
		expect(checkNewPassword('1234567', '1234567')).toBe('パスワードは8文字以上で入力してください');
		expect(checkNewPassword('12345678', '12345679')).toBe('パスワードが一致しません');
		expect(checkNewPassword('12345678', '12345678')).toBeNull();
	});
});

describe('passwordChangeRequired', () => {
	it('印が true のときだけ', () => {
		expect(passwordChangeRequired({ id: 'u', passwordChangeRequired: true } as never)).toBe(true);
		expect(passwordChangeRequired({ id: 'u' } as never)).toBe(false);
		expect(passwordChangeRequired(null)).toBe(false);
	});
});
