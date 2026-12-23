// `window.confirm`・`window.alert` を WebView の本来の関数に固定する（理由は native_dialogs.rs）。
// 「読むと本来の関数、書いても無視」にする。setter があるので strict mode の代入でも例外を出さない。
for (const name of ['confirm', 'alert']) {
	// 同じ window で 2 回目に走ったとき（最初の about:blank からの遷移など）は、もう固定してある。
	if (Object.getOwnPropertyDescriptor(window, name)?.configurable === false) continue;
	let fn = window[name];
	if (!Function.prototype.toString.call(fn).includes('[native code]')) {
		// 先に差し替えられていて、本来の関数はもう取り戻せない（登録の順の誤り）。
		// 確認なしで進むより、何も実行しない側に倒す。
		console.error(`window.${name} was replaced before it could be pinned`);
		if (name === 'confirm') fn = () => false;
	}
	Object.defineProperty(window, name, {
		configurable: false,
		enumerable: true,
		get: () => fn,
		set: () => {}
	});
}
