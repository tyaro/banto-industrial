//! `create-admin` のパスワードの入力（P7a）。
//!
//! - パイプ・ファイルからは標準入力の 1 行目（[`read_password_line`]。BOM と末尾の改行の扱いは
//!   P4a のまま）。
//! - 端末からは**入力を表示せず 2 回**尋ね（[`read_password_twice_hidden`]）、一致して空でなければ
//!   使う（[`confirm_new_password`]）。パスワードのファイルを作らずに済むので、平文のファイルを
//!   残さない（設計 §10 の P7 の受入）。
//!
//! 端末の表示の切り替え（[`EchoOff`]）は Hub の `banto-hub create-admin`
//! （`apps/banto-hub/host/src/bin/banto_hub/password_input.rs`、上流 banto v8.0.0 の写し）と同じ
//! 作りで、`SetConsoleMode` で `ENABLE_ECHO_INPUT` を落とすだけの小さな `unsafe`。既にビルドに
//! 入っている `windows-sys` を使い、`rpassword` は足さない（Hub・上流と同じ判断）。警報サーバーは
//! Windows だけの製品なので Unix の端末の分は写さず、Windows 以外では非表示の入力を断る（パイプは
//! 使える）。

use std::io::{self, BufRead};

/// 標準入力の 1 行目。入力は UTF-8（BOM の有無はどちらでもよい）。先頭の BOM（U+FEFF）は
/// ファイルの印として 1 つだけ取り除き（Windows のメモ帳などが付ける。残すと画面で同じ見た目の
/// パスワードを打ってもログインできない）、末尾の改行 `\n`・`\r\n` の 1 つだけを落とす。
/// それ以外の空白（BOM の後の先頭・末尾を含む）はパスワードの一部として残す。UTF-8 でない
/// バイト列は断る。
pub fn read_password_line(input: &mut impl BufRead) -> Result<String, String> {
    let mut line = String::new();
    let read = input.read_line(&mut line).map_err(|err| {
        if err.kind() == io::ErrorKind::InvalidData {
            "パスワードが UTF-8 ではありません。UTF-8 で保存し直してください（BOM の有無はどちらでも構いません）"
                .to_string()
        } else {
            format!("パスワードを読めませんでした: {err}")
        }
    })?;
    if read == 0 {
        return Err("標準入力にパスワードがありません".to_string());
    }
    if let Some(rest) = line.strip_prefix('\u{feff}') {
        line = rest.to_string();
    }
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    Ok(line)
}

/// 端末で 2 回打った値を確かめる（空・不一致を断る）。純関数。
pub fn confirm_new_password(first: String, second: &str) -> Result<String, String> {
    if first.is_empty() {
        return Err("パスワードが空です".to_string());
    }
    if first != second {
        return Err("2 回の入力が一致しません".to_string());
    }
    Ok(first)
}

/// 端末で入力を表示せずに 2 回尋ねる。表示は最初の問いを出す**前**に止め、2 行目を読んだ
/// **後**で戻す（間に打った文字も表示しない）。表示を止められなければ読まずに失敗する
/// （見える入力に落とさない）。Ctrl+C の後は端末が非表示のまま残りうる（Hub と同じく、
/// この 1 度きりのコマンドのために割り込みの扱いは持たない）。
pub fn read_password_twice_hidden(
    first_prompt: &str,
    second_prompt: &str,
) -> Result<(String, String), String> {
    let guard = EchoOff::new().map_err(|err| {
        format!(
            "パスワードを非表示で読めませんでした: {err}（Git Bash・MSYS などの疑似端末では使えません。\
             PowerShell・cmd で実行するか、パスワードをファイルに書いて < password.txt で渡します）"
        )
    })?;
    let mut stdin = io::stdin().lock();
    eprint!("{first_prompt}");
    let first = read_password_line(&mut stdin);
    eprintln!();
    let first = first?;
    eprint!("{second_prompt}");
    let second = read_password_line(&mut stdin);
    eprintln!();
    drop(guard);
    Ok((first, second?))
}

/// 落とすと元のコンソールのモードに戻す。
struct EchoOff {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    saved: u32,
}

#[cfg(windows)]
impl EchoOff {
    fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::Console::{
            GetConsoleMode, GetStdHandle, SetConsoleMode, ENABLE_ECHO_INPUT, STD_INPUT_HANDLE,
        };
        // SAFETY: このプロセスの標準入力のハンドルへの素の Win32 の呼び出し。`saved` は呼ぶ間
        // 有効な出力の先。
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut saved = 0u32;
            if GetConsoleMode(handle, &mut saved) == 0
                || SetConsoleMode(handle, saved & !ENABLE_ECHO_INPUT) == 0
            {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self { handle, saved })
            }
        }
    }
}

#[cfg(windows)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::SetConsoleMode;
        // SAFETY: `new` で読んだモードを同じハンドルに戻す。
        unsafe {
            SetConsoleMode(self.handle, self.saved);
        }
    }
}

#[cfg(not(windows))]
impl EchoOff {
    fn new() -> io::Result<Self> {
        Err(io::Error::other("非表示の入力は Windows だけです"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_is_the_first_line_without_its_newline() {
        let mut input = io::Cursor::new(" pass word \r\nnext\n");
        assert_eq!(read_password_line(&mut input).unwrap(), " pass word ");
        assert!(read_password_line(&mut io::Cursor::new("")).is_err());
    }

    #[test]
    fn a_leading_utf8_bom_is_removed() {
        let mut input = io::Cursor::new("\u{feff}secret\r\nnext\n");
        assert_eq!(read_password_line(&mut input).unwrap(), "secret");
        let mut input = io::Cursor::new("\u{feff}secret");
        assert_eq!(read_password_line(&mut input).unwrap(), "secret");
    }

    #[test]
    fn spaces_after_the_bom_are_kept() {
        let mut input = io::Cursor::new("\u{feff} pass word \r\n");
        assert_eq!(read_password_line(&mut input).unwrap(), " pass word ");
        // 先頭以外の U+FEFF はパスワードの一部。
        let mut input = io::Cursor::new("a\u{feff}b\n");
        assert_eq!(read_password_line(&mut input).unwrap(), "a\u{feff}b");
    }

    #[test]
    fn input_that_is_not_utf8_is_refused_with_guidance() {
        let mut input = io::Cursor::new(vec![0xff, 0xfe, b'a', b'\n']);
        let err = read_password_line(&mut input).unwrap_err();
        assert!(err.contains("UTF-8"), "{err}");
    }

    #[test]
    fn the_two_entries_must_match_and_not_be_empty() {
        assert_eq!(
            confirm_new_password(" a b ".to_string(), " a b ").unwrap(),
            " a b "
        );
        let err = confirm_new_password("abc".to_string(), "abd").unwrap_err();
        assert!(err.contains("一致"), "{err}");
        // 末尾の空白の違いも不一致（空白はパスワードの一部）。
        assert!(confirm_new_password("abc".to_string(), "abc ").is_err());
        let err = confirm_new_password(String::new(), "").unwrap_err();
        assert!(err.contains("空"), "{err}");
    }
}
