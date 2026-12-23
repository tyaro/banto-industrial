// `window.confirm`・`window.alert` を WebView の本来の関数に固定する（理由は native_dialogs.rs）。
// 「読むと本来の関数、書いても無視」にする。setter があるので strict mode の代入でも例外を出さない。
for (const name of ['confirm', 'alert']) {
	// 自分が固定したことの印。固定に使う関数そのものに、書き換え不可で付ける。
	const pin = Symbol.for('banto.native-dialogs.pinned');
	const mark = (f) => Object.defineProperty(f, pin, { value: name });
	const own = Object.getOwnPropertyDescriptor(window, name);
	const locked = own?.configurable === false;
	// 書き換え不可でも writable なデータプロパティは、代入できるので直せる。
	if (locked && own.writable !== true) {
		// 同じ window で 2 回目に走ったとき（最初の about:blank からの遷移など）は、自分の印がある。
		if ((own.get ?? own.value)?.[pin] !== name) {
			console.error(`window.${name} was locked by someone else and cannot be pinned`);
		}
		continue;
	}
	let fn = window[name];
	if (!Function.prototype.toString.call(fn).includes('[native code]')) {
		// 先に差し替えられていて、本来の関数はもう取り戻せない（登録の順の誤り）。
		// 確認なしで進むより、何も実行しない側に倒す。
		console.error(`window.${name} was replaced before it could be pinned`);
		if (name === 'confirm') fn = () => false;
	}
	if (name === 'confirm') {
		// 画面は同期の `if (!confirm()) return;` なので、真偽値の `true` 以外は通さない。
		const native = fn;
		fn = (...args) => {
			try {
				return Reflect.apply(native, window, args) === true;
			} catch {
				return false;
			}
		};
	}
	if (locked) {
		mark(fn);
		Object.defineProperty(window, name, { value: fn, writable: false });
		continue;
	}
	const get = () => fn;
	mark(get);
	Object.defineProperty(window, name, {
		configurable: false,
		enumerable: true,
		get,
		set: () => {}
	});
}
