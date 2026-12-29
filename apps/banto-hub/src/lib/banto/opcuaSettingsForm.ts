import {
	OpcUaSaveUnconfirmedError,
	OpcUaSettingsChangedError,
	type OpcUaSettings,
	type OpcUaStatus
} from './opcuaSettingsAdmin';

/** 状態のピルの表示（#634）。`tone` は `ok`・`bad`・中立（`null`）。 */
export function opcUaStatusPill(status: OpcUaStatus | null): {
	label: string;
	tone: 'ok' | 'bad' | null;
} {
	switch (status?.state) {
		case 'running':
			return { label: '待受中', tone: 'ok' };
		case 'starting':
			return { label: '起動中…', tone: null };
		case 'failed':
			return { label: '起動失敗', tone: 'bad' };
		case 'stopped':
			return { label: '停止', tone: 'bad' };
		default:
			return { label: '状態: 未確認', tone: 'bad' };
	}
}

function isIpv4(value: string): boolean {
	const octets = value.split('.');
	return (
		octets.length === 4 &&
		octets.every((octet) => (/^(0|[1-9]\d{0,2})$/.test(octet) ? Number(octet) <= 255 : false))
	);
}

function isIpv6(value: string): boolean {
	if (!value.includes(':')) return false;
	try {
		return new URL(`http://[${value}]/`).hostname.startsWith('[');
	} catch {
		return false;
	}
}

function isHost(value: string): boolean {
	if (isIpv4(value) || isIpv6(value)) return true;
	if (value.startsWith('[') && value.endsWith(']')) return isIpv6(value.slice(1, -1));
	const dns = value.endsWith('.') ? value.slice(0, -1) : value;
	if (dns.length === 0 || dns.length > 253) return false;
	return dns
		.split('.')
		.every((label) => /^(?=.{1,63}$)[a-zA-Z0-9](?:[a-zA-Z0-9-]*[a-zA-Z0-9])?$/.test(label));
}

function isLoopback(value: string): boolean {
	const address = value.startsWith('[') && value.endsWith(']') ? value.slice(1, -1) : value;
	return (
		(isIpv4(address) && address.startsWith('127.')) ||
		(isIpv6(address) && new URL(`http://[${address}]/`).hostname === '[::1]') ||
		address.toLowerCase() === 'localhost'
	);
}

function isUnspecified(value: string): boolean {
	return (
		value === '0.0.0.0' || (isIpv6(value) && new URL(`http://[${value}]/`).hostname === '[::]')
	);
}

export function isLanExposure(bind: string, advertisedHost: string): boolean {
	return (
		!isLoopback(bind.trim()) || (advertisedHost.trim() !== '' && !isLoopback(advertisedHost.trim()))
	);
}

/** どの接続を受けるかの選択（#1017）。 */
export type OpcUaEndpoints = Pick<
	OpcUaSettings,
	'secureEndpoint' | 'signOnlyEndpoint' | 'plainEndpoint'
>;

/** 平文の接続を LAN に出しているときの警告。出していなければ `null`。 */
export function opcUaPlainLanWarning(
	endpoints: OpcUaEndpoints,
	bind: string,
	advertisedHost: string
): string | null {
	if (!endpoints.plainEndpoint || !isLanExposure(bind, advertisedHost)) return null;
	return 'LAN への公開に注意: 平文・匿名の接続を受けるため、認証・暗号化なしでタグ値が読めます。信頼できる閉域網でのみ有効にしてください。';
}

/** 保存済みの設定が、有効で平文の接続を LAN に出している。 */
function isPlainLanOpen(settings: OpcUaSettings): boolean {
	return (
		settings.enabled &&
		settings.plainEndpoint &&
		isLanExposure(settings.bind, settings.advertisedHost ?? '')
	);
}

/**
 * 保存済みの表示が古いかもしれない状態。結果が分からない保存（送った設定を持つ）と、
 * 別の変更で断られた保存（今の設定は分からない）。設定を読み直せたら消す。
 */
export type OpcUaSavedDoubt = { kind: 'unconfirmed'; sent: OpcUaSettings } | { kind: 'changed' };

/** 保存と読み直しの結果から、次の状態を決める。 */
export function opcUaNextSavedDoubt(
	doubt: OpcUaSavedDoubt | null,
	result:
		| { type: 'loaded' }
		| { type: 'loadFailed' }
		| { type: 'saveFailed'; error: unknown; sent: OpcUaSettings }
): OpcUaSavedDoubt | null {
	if (result.type === 'loaded') return null;
	if (result.type === 'saveFailed') {
		if (result.error instanceof OpcUaSaveUnconfirmedError) {
			return { kind: 'unconfirmed', sent: result.sent };
		}
		if (result.error instanceof OpcUaSettingsChangedError) return { kind: 'changed' };
	}
	return doubt;
}

/**
 * 画面に出し続ける平文の警告（1 つだけ）。保存済みの表示が古いかもしれない間は、
 * 言い切らない文を出す。次に、保存済みが公開中ならその警告（入力を変えている間も）。
 * そうでなければ入力中の値の警告。
 */
export function opcUaPlainLanNotice(
	saved: OpcUaSettings,
	input: OpcUaSettings,
	doubt: OpcUaSavedDoubt | null = null
): string | null {
	if (doubt?.kind === 'changed') {
		return 'LAN への公開に注意: 別の変更で、平文・匿名の接続が LAN に公開されている可能性があります。読み直して確かめてください。';
	}
	if (doubt?.kind === 'unconfirmed' && (isPlainLanOpen(saved) || isPlainLanOpen(doubt.sent))) {
		return 'LAN への公開に注意: 前の保存の結果を確認できないため、平文・匿名の接続を LAN に公開している可能性があります。読み直して確かめてください。認証・暗号化なしでタグ値が読まれるおそれがあります。';
	}
	if (isPlainLanOpen(saved)) {
		return 'LAN への公開に注意: 保存済みの設定では、いまも平文・匿名の接続を LAN に公開しています。認証・暗号化なしでタグ値が読めます。信頼できる閉域網でのみ有効にしてください。';
	}
	return opcUaPlainLanWarning(input, input.bind, input.advertisedHost ?? '');
}

/** 保存済みが平文だけのときの、暗号化へ切り替える手順。保存済みが古いかもしれない間は出さない。 */
export function opcUaSwitchHint(
	saved: OpcUaSettings,
	doubt: OpcUaSavedDoubt | null = null
): string | null {
	if (doubt || !saved.enabled || !saved.plainEndpoint || saved.secureEndpoint) return null;
	return '暗号化へ切り替えるには、平文を開いたまま暗号化した接続も選んで保存し、相手の証明書を信頼して、暗号化した接続でつながることを確かめてから平文を閉じます。';
}

/** Hub の証明書に必ず載るホストの表記をそろえる（banto-opcua の名乗りと同じ扱い）。 */
function certificateHost(value: string): string {
	return value
		.trim()
		.replace(/^\[(.*)\]$/, '$1')
		.replace(/\.$/, '');
}

/** 起動のときに証明書に載っていることを求めるホスト。公開ホスト（無ければ bind）と、bind。 */
function certificateHosts(settings: OpcUaSettings): string[] {
	const bind = settings.bind.trim();
	const advertised = settings.advertisedHost?.trim() || bind;
	return [advertised, ...(isUnspecified(bind) ? [] : [bind])].map(certificateHost);
}

/**
 * 証明書が作り直しになりうるか。Hub は、求めるホストが証明書に無いと起動のときに作り直す
 * （ポート・パス・Namespace URI では作り直さない）。`localhost`・`127.0.0.1`・`::1` は常に
 * 載る。証明書にはこの機械の名前と IP も載るが、画面からは分からないので「なりうる」まで。
 */
export function opcUaCertificateMayChange(saved: OpcUaSettings, input: OpcUaSettings): boolean {
	const known = new Set(['localhost', '127.0.0.1', '::1', ...certificateHosts(saved)]);
	return certificateHosts(input).some((host) => !known.has(host));
}

/** 保存の前に確かめる理由。空なら確認しない。 */
export function opcUaSaveConfirmReasons(saved: OpcUaSettings, input: OpcUaSettings): string[] {
	const reasons: string[] = [];
	if (isPlainLanOpen(input)) {
		reasons.push(
			'平文・匿名の接続を LAN に公開します。閉域網の外から届くと、認証なしでタグ値を読まれます。'
		);
	}
	const closed = (
		[
			['plainEndpoint', '平文・匿名の接続'],
			['secureEndpoint', '暗号化した接続'],
			['signOnlyEndpoint', '署名だけの接続']
		] as const
	)
		.filter(([key]) => saved.enabled && saved[key] && !(input.enabled && input[key]))
		.map(([, label]) => label);
	if (closed.length > 0) {
		reasons.push(`${closed.join('、')}を閉じます。使っている相手はつながらなくなります。`);
	}
	// 有効のまま接続先が変わると、相手の設定し直しが要りうる。
	if (saved.enabled && input.enabled) {
		const changed = (
			[
				['port', 'ポート'],
				['endpointPath', 'エンドポイントパス'],
				['namespaceUri', 'Namespace URI'],
				['advertisedHost', '公開ホスト'],
				['bind', '待受アドレス']
			] as const
		)
			.filter(([key]) => (saved[key] ?? '') !== (input[key] ?? ''))
			.map(([, label]) => label);
		if (changed.length > 0) {
			const tags = changed.includes('Namespace URI') ? '（Namespace URI はタグの指定）' : '';
			reasons.push(
				`${changed.join('、')}を変えます。相手の接続先${tags}の設定し直しが必要になることがあります。`
			);
		}
	}
	if (saved.enabled && input.enabled && !saved.requireApiKey && input.requireApiKey) {
		reasons.push(
			'API キーを求めます。キーを送らない相手（匿名の相手）はつながらなくなります。相手にキーを入れ、「直近の接続」にキーの名前が出ることを確かめてから保存してください。'
		);
	}
	// 平文の公開と同じく、守りを緩めるので、保存済みが無効でも有効にするなら確かめる。
	if (input.enabled && saved.requireApiKey && !input.requireApiKey) {
		reasons.push(
			'API キーを求めるのをやめます。証明書を信頼した相手は、キー無しでタグ値を読めるようになります。'
		);
	}
	if (opcUaCertificateMayChange(saved, input)) {
		reasons.push(
			'公開ホスト・待受アドレスの変更で、次にサーバーが起動するとき Hub の証明書が作り直され、拇印が変わることがあります。変わった場合、暗号化した接続の相手は信頼し直しが必要です。'
		);
	}
	return reasons;
}

/** UI で即座に案内するための検証。サーバー側でも同じ制約を検証する。 */
export function validateOpcUaSettings(input: OpcUaSettings): string | null {
	if (!isIpv4(input.bind) && !isIpv6(input.bind)) {
		return 'Bind アドレスには IP アドレスを入力してください';
	}
	if (!Number.isInteger(input.port) || input.port < 1 || input.port > 65535) {
		return 'ポートには 1～65535 の整数を入力してください';
	}
	if (!input.endpointPath.startsWith('/') || /[?#\s]/.test(input.endpointPath)) {
		return 'エンドポイントパスは / で始め、空白・?・# を含めないでください';
	}
	if (
		input.namespaceUri.trim() === '' ||
		input.namespaceUri !== input.namespaceUri.trim() ||
		['http://opcfoundation.org/UA/', 'urn:banto:opcua:server'].includes(input.namespaceUri)
	) {
		return '標準名前空間と異なる Namespace URI を入力してください';
	}
	if (input.advertisedHost !== null && !isHost(input.advertisedHost)) {
		return '公開ホストにはポートや URL を含めず、ホスト名または IP アドレスを入力してください';
	}
	if (['0.0.0.0', '::', '[::]'].includes(input.advertisedHost ?? '')) {
		return '公開ホストにはクライアントから接続できるホスト名または IP アドレスを入力してください';
	}
	if (isUnspecified(input.bind) && !input.advertisedHost) {
		return '全インターフェースで待ち受ける場合は公開ホストを入力してください';
	}
	if (input.enabled && !input.secureEndpoint && !input.plainEndpoint) {
		return '暗号化した接続と平文の接続の少なくとも一方を開いてください';
	}
	if (input.signOnlyEndpoint && !input.secureEndpoint) {
		return '署名だけの接続は、暗号化した接続を開くときだけ選べます';
	}
	// 保存済みがこの組み合わせのこともある（壊れた値を Hub が「求める」と読む）。直す側は選んでもらう。
	if (input.requireApiKey && input.plainEndpoint) {
		return '「API キーを求める」と「平文・匿名の接続を受ける」は一緒に選べません。どちらかを外してください';
	}
	if (input.requireApiKey && !input.secureEndpoint) {
		return 'API キーを求めるには、暗号化した接続を受ける必要があります。「暗号化した接続を受ける」を選ぶか、「API キーを求める」を外してください';
	}
	return null;
}
