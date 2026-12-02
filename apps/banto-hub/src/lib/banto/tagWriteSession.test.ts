import { beforeEach, describe, expect, it } from 'vitest';
import {
	beginTagWrite,
	clearOtherTagOutcome,
	finishTagWrite,
	isSendingTag,
	resetTagWriteSession,
	setTagWriteOutcome,
	tagWriteSession
} from './tagWriteSession.svelte.js';
import type { WriteOutcome } from './tagWrite.js';

const uncertain = { kind: 'uncertain', auditId: 9 } as unknown as WriteOutcome;

describe('tagWriteSession', () => {
	beforeEach(() => resetTagWriteSession());

	it('送信中は二重に始められず、結果は終わった後も残る', () => {
		expect(beginTagWrite(1)).toBe(true);
		expect(beginTagWrite(1)).toBe(false);
		expect(isSendingTag(1)).toBe(true);
		expect(isSendingTag(2)).toBe(false);
		finishTagWrite(1, uncertain);
		expect(tagWriteSession.sending).toBe(false);
		expect(tagWriteSession.outcome).toBe(uncertain);
	});

	it('送信中は別のタグを選んでも結果を捨てない', () => {
		beginTagWrite(1);
		clearOtherTagOutcome(2);
		expect(tagWriteSession.tagId).toBe(1);
		expect(tagWriteSession.sending).toBe(true);
		finishTagWrite(1, uncertain);
		clearOtherTagOutcome(2);
		expect(tagWriteSession.outcome).toBeNull();
		expect(tagWriteSession.tagId).toBeNull();
	});

	it('同じタグの結果は選び直しても残る', () => {
		beginTagWrite(1);
		finishTagWrite(1, uncertain);
		clearOtherTagOutcome(1);
		expect(tagWriteSession.outcome).toBe(uncertain);
		setTagWriteOutcome(1, null);
		expect(tagWriteSession.outcome).toBeNull();
	});
});
