import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { keepToastsClear } from './index';

/**
 * この repo は jsdom を入れていないので、部品が触る口だけを持つ小さな偽の DOM で確かめる。
 * 本物の画面での重なりは E2E（タグ登録・記録）が見る。
 */
class FakeElement {
	parentElement: FakeElement | null = null;
	children: FakeElement[] = [];
	visibility = 'visible';
	overflow = 'visible';
	constructor(
		readonly kind: 'button' | 'row' | 'box' | 'modal',
		public rect = { top: 0, bottom: 800, left: 0, right: 1280 }
	) {}
	append(...children: FakeElement[]): this {
		for (const child of children) child.parentElement = this;
		this.children.push(...children);
		return this;
	}
	matches(selector: string): boolean {
		return selector === '.row' ? this.kind === 'row' : this.kind === 'button';
	}
	querySelectorAll(selector: string): FakeElement[] {
		return this.children.flatMap((c) => [
			...(c.matches(selector) ? [c] : []),
			...c.querySelectorAll(selector)
		]);
	}
	closest(): FakeElement | null {
		return this.kind === 'modal' ? this : (this.parentElement?.closest() ?? null);
	}
	getBoundingClientRect() {
		return this.rect;
	}
}

const at = (top: number, left = 1000) =>
	new FakeElement('button', { top, bottom: top + 36, left, right: left + 120 });

let vars: Map<string, string>;
let body: FakeElement;
let frames: (() => void)[];
let listeners: Map<string, () => void>;
let sized: Set<FakeElement>;
let deep: Set<FakeElement>;
let notifyTree: () => void;

const lift = () => vars.get('--banto-toast-bottom') ?? '';
const flush = () => {
	for (const frame of frames.splice(0)) frame();
};
const clear = (el: FakeElement, selector?: string) =>
	keepToastsClear(el as unknown as HTMLElement, selector);

beforeEach(() => {
	vars = new Map();
	frames = [];
	listeners = new Map();
	sized = new Set();
	deep = new Set();
	const root = new FakeElement('box');
	body = new FakeElement('box');
	root.append(body);
	vi.stubGlobal('document', {
		body,
		documentElement: Object.assign(root, {
			clientWidth: 1280,
			clientHeight: 800,
			style: {
				getPropertyValue: (name: string) => vars.get(name) ?? '',
				setProperty: (name: string, value: string) => vars.set(name, value),
				removeProperty: (name: string) => vars.delete(name)
			}
		})
	});
	vi.stubGlobal('getComputedStyle', (el: FakeElement) => ({
		visibility: el.visibility,
		overflowX: el.overflow,
		overflowY: el.overflow
	}));
	vi.stubGlobal('requestAnimationFrame', (frame: () => void) => frames.push(frame));
	vi.stubGlobal('cancelAnimationFrame', () => (frames = []));
	vi.stubGlobal('window', {
		addEventListener: (type: string, listener: () => void) => listeners.set(type, listener),
		removeEventListener: (type: string) => listeners.delete(type)
	});
	vi.stubGlobal(
		'ResizeObserver',
		class {
			observe = (el: FakeElement) => sized.add(el);
			unobserve = (el: FakeElement) => sized.delete(el);
			disconnect = () => sized.clear();
		}
	);
	vi.stubGlobal(
		'MutationObserver',
		class {
			constructor(callback: () => void) {
				notifyTree = callback;
			}
			observe = (el: FakeElement, options: { subtree: boolean }) => {
				if (options.subtree) deep.add(el);
			};
			disconnect = () => deep.clear();
		}
	);
});

afterEach(() => vi.unstubAllGlobals());

describe('keepToastsClear', () => {
	it('付けると持ち上げ、外すと変数が消えて見張りも止まる', () => {
		const row = new FakeElement('row').append(at(700));
		body.append(row);
		const action = clear(row);
		flush();
		expect(lift()).toBe('108px');
		action.destroy();
		expect(lift()).toBe('');
		expect(listeners.size).toBe(0);
		expect(sized.size).toBe(0);
	});

	it('複数あれば一番上に合わせ、外した分だけ戻る', () => {
		const low = at(740);
		const high = at(600);
		body.append(low, high);
		const first = clear(low);
		const second = clear(high);
		flush();
		expect(lift()).toBe('208px');
		second.destroy();
		flush();
		expect(lift()).toBe('68px');
		first.destroy();
		expect(lift()).toBe('');
	});

	it('並びの幅でなく、ボタンの幅で横の重なりを見る', () => {
		const row = new FakeElement('row').append(at(700, 300));
		body.append(row);
		const action = clear(row);
		flush();
		expect(lift()).toBe('');
		action.destroy();
	});

	it('スクロールで追い、入れ物で切れて見えないボタンは数えない', () => {
		const button = at(700);
		const pane = new FakeElement('box', { top: 100, bottom: 650, left: 900, right: 1280 });
		pane.overflow = 'auto';
		body.append(pane.append(button));
		const action = clear(button);
		flush();
		expect(lift()).toBe('');
		button.rect = at(640).rect;
		listeners.get('scroll')?.();
		flush();
		expect(lift()).toBe('168px');
		action.destroy();
	});

	it('高さ 0 の入れ物・visibility・モーダルの中は数えない', () => {
		const collapsed = new FakeElement('box', { top: 700, bottom: 700, left: 900, right: 1280 });
		collapsed.overflow = 'hidden';
		const inCollapsed = at(700);
		const hidden = at(700);
		hidden.visibility = 'hidden';
		const inModal = at(700);
		// `display: none` は大きさが 0 になる。
		const none = new FakeElement('button', { top: 0, bottom: 0, left: 0, right: 0 });
		body.append(
			collapsed.append(inCollapsed),
			hidden,
			new FakeElement('modal').append(inModal),
			none
		);
		const actions = [inCollapsed, hidden, inModal, none].map((el) => clear(el));
		flush();
		expect(lift()).toBe('');
		for (const action of actions) action.destroy();
	});

	it('セレクタを渡すと、後から出た並びも拾う', () => {
		const pane = new FakeElement('box');
		body.append(pane);
		const action = clear(pane, '.row');
		flush();
		expect(lift()).toBe('');
		expect(deep.has(pane)).toBe(true);
		const button = at(700);
		pane.append(new FakeElement('row').append(button));
		notifyTree();
		flush();
		expect(lift()).toBe('108px');
		// 新しい並びの中と、祖先の兄弟の大きさも見張る。
		expect(sized.has(button)).toBe(true);
		action.destroy();
	});

	it('並びの前の兄弟の大きさも見張る（上の項目が増えて並びが下がる）', () => {
		const before = new FakeElement('box');
		const button = at(700);
		body.append(before, new FakeElement('box').append(button));
		const action = clear(button);
		flush();
		expect(sized.has(before)).toBe(true);
		action.destroy();
	});
});
