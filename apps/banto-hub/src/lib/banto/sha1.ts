/**
 * SHA-1。証明書の拇印を、ブラウザの中で計算するためだけに使う（拇印は SHA-1 と決まっている）。
 * `crypto.subtle` は http の LAN では使えないので、どの接続でも同じこの計算を使う。
 */
export function sha1Hex(bytes: Uint8Array): string {
	// 0x80 と 8 バイトの長さを足して、64 バイトの倍数にする。
	const padded = new Uint8Array(Math.ceil((bytes.length + 9) / 64) * 64);
	padded.set(bytes);
	padded[bytes.length] = 0x80;
	const view = new DataView(padded.buffer);
	view.setUint32(padded.length - 8, Math.floor(bytes.length / 0x20000000));
	view.setUint32(padded.length - 4, bytes.length << 3);

	const rotate = (x: number, n: number) => (x << n) | (x >>> (32 - n));
	const hash = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
	const w = new Int32Array(80);
	for (let block = 0; block < padded.length; block += 64) {
		for (let i = 0; i < 16; i++) w[i] = view.getInt32(block + i * 4);
		for (let i = 16; i < 80; i++) w[i] = rotate(w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16], 1);
		let [a, b, c, d, e] = hash;
		for (let i = 0; i < 80; i++) {
			const [f, k] =
				i < 20
					? [(b & c) | (~b & d), 0x5a827999]
					: i < 40
						? [b ^ c ^ d, 0x6ed9eba1]
						: i < 60
							? [(b & c) | (b & d) | (c & d), 0x8f1bbcdc]
							: [b ^ c ^ d, 0xca62c1d6];
			const next = (rotate(a, 5) + f + e + k + w[i]) | 0;
			[a, b, c, d, e] = [next, a, rotate(b, 30), c, d];
		}
		[a, b, c, d, e].forEach((value, i) => (hash[i] = (hash[i] + value) | 0));
	}
	return hash.map((value) => (value >>> 0).toString(16).padStart(8, '0')).join('');
}
