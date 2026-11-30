//! 自動起動（Windows の `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`）。
//! ログオンしたその利用者の分だけで、管理者権限は要らない。

use std::path::Path;

use crate::KioskError;

/// コマンドライン 1 引数の引用（`CommandLineToArgvW` の規則）。空白・引用符を
/// 含む・空のときだけ `"` で囲み、`"` の直前の `\` は倍にして `"` は `\"` にする。
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    // 閉じの `"` の直前の `\` は倍にする。
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Run の値に入れるコマンドライン。実行ファイルのパスは空白がなくても常に
/// 引用する（Run の値は先頭を引用していれば確実にパスとして扱われる）。
pub fn autostart_command_line(exe: &Path, args: &[&str]) -> String {
    let mut s = format!("\"{}\"", exe.display());
    for a in args {
        s.push(' ');
        s.push_str(&quote_arg(a));
    }
    s
}

fn check_name(name: &str) -> Result<(), KioskError> {
    if name.is_empty() || name.contains('\0') || name.contains('\\') {
        return Err(KioskError::InvalidName(name.to_string()));
    }
    Ok(())
}

/// 自動起動を登録する（同じ名前があれば上書き）。他 OS は [`KioskError::Unsupported`]。
pub fn register_autostart(name: &str, exe: &Path, args: &[&str]) -> Result<(), KioskError> {
    check_name(name)?;
    imp::register(name, &autostart_command_line(exe, args))
}

/// 自動起動を解除する。登録が無くても成功（冪等）。
pub fn unregister_autostart(name: &str) -> Result<(), KioskError> {
    check_name(name)?;
    imp::unregister(name)
}

/// 自動起動が登録されているか。
pub fn autostart_registered(name: &str) -> Result<bool, KioskError> {
    check_name(name)?;
    imp::registered(name)
}

#[cfg(windows)]
mod imp {
    use super::KioskError;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn err(op: &str, code: u32) -> KioskError {
        KioskError::Io(format!(
            "{op}: {}",
            std::io::Error::from_raw_os_error(code as i32)
        ))
    }

    /// 開いたキーを閉じる小さなガード。
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: 開いて成功したハンドル。
            unsafe { RegCloseKey(self.0) };
        }
    }

    pub fn register(name: &str, command: &str) -> Result<(), KioskError> {
        let mut hkey: HKEY = std::ptr::null_mut();
        // SAFETY: 引数は NUL 終端の UTF-16 と有効な出力先。
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(RUN_KEY).as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(err("Run キーを開けません", rc));
        }
        let key = Key(hkey);
        let data = wide(command);
        // SAFETY: `data` は NUL 終端を含む UTF-16、バイト数はその全長。
        let rc = unsafe {
            RegSetValueExW(
                key.0,
                wide(name).as_ptr(),
                0,
                REG_SZ,
                data.as_ptr().cast::<u8>(),
                (data.len() * 2) as u32,
            )
        };
        if rc != ERROR_SUCCESS {
            return Err(err("Run の値を書けません", rc));
        }
        Ok(())
    }

    fn open(access: u32) -> Result<Option<Key>, KioskError> {
        let mut hkey: HKEY = std::ptr::null_mut();
        // SAFETY: 同上。
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide(RUN_KEY).as_ptr(),
                0,
                access,
                &mut hkey,
            )
        };
        match rc {
            ERROR_SUCCESS => Ok(Some(Key(hkey))),
            ERROR_FILE_NOT_FOUND => Ok(None),
            rc => Err(err("Run キーを開けません", rc)),
        }
    }

    pub fn unregister(name: &str) -> Result<(), KioskError> {
        let Some(key) = open(KEY_SET_VALUE)? else {
            return Ok(());
        };
        // SAFETY: 有効なキーと NUL 終端の名前。
        let rc = unsafe { RegDeleteValueW(key.0, wide(name).as_ptr()) };
        match rc {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            rc => Err(err("Run の値を消せません", rc)),
        }
    }

    pub fn registered(name: &str) -> Result<bool, KioskError> {
        let Some(key) = open(KEY_QUERY_VALUE)? else {
            return Ok(false);
        };
        // SAFETY: 値は読まない（型と大きさの出力先は null）。
        let rc = unsafe {
            RegQueryValueExW(
                key.0,
                wide(name).as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        match rc {
            ERROR_SUCCESS => Ok(true),
            ERROR_FILE_NOT_FOUND => Ok(false),
            rc => Err(err("Run の値を調べられません", rc)),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::KioskError;
    pub fn register(_: &str, _: &str) -> Result<(), KioskError> {
        Err(KioskError::Unsupported)
    }
    pub fn unregister(_: &str) -> Result<(), KioskError> {
        Err(KioskError::Unsupported)
    }
    pub fn registered(_: &str) -> Result<bool, KioskError> {
        Err(KioskError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_arg_table() {
        let cases = [
            ("plain", "plain"),
            ("", "\"\""),
            ("with space", "\"with space\""),
            (r"C:\a b\c", r#""C:\a b\c""#),
            // 末尾の `\` は閉じの引用符の前で倍にする。
            (r"C:\a b\", r#""C:\a b\\""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"a\"b c"#, r#""a\\\"b c""#),
            ("--kiosk=1", "--kiosk=1"),
        ];
        for (input, want) in cases {
            assert_eq!(quote_arg(input), want, "{input}");
        }
    }

    #[test]
    fn command_line_quotes_exe_always() {
        let line = autostart_command_line(
            Path::new(r"C:\Program Files\App\app.exe"),
            &["--kiosk", "a b"],
        );
        assert_eq!(line, r#""C:\Program Files\App\app.exe" --kiosk "a b""#);
        assert_eq!(
            autostart_command_line(Path::new(r"C:\x\app.exe"), &[]),
            r#""C:\x\app.exe""#
        );
    }

    #[test]
    fn rejects_bad_names() {
        for n in ["", "a\\b", "a\0b"] {
            assert!(matches!(
                autostart_registered(n),
                Err(KioskError::InvalidName(_))
            ));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn unsupported_off_windows() {
        assert!(matches!(
            register_autostart("x", Path::new("/x"), &[]),
            Err(KioskError::Unsupported)
        ));
    }

    #[cfg(windows)]
    #[test]
    fn register_check_unregister_roundtrip() {
        let name = format!("BantoKioskWindowTest-{}-{}", std::process::id(), line!());
        assert!(!autostart_registered(&name).unwrap());
        register_autostart(&name, Path::new(r"C:\Program Files\x\app.exe"), &["--a b"]).unwrap();
        assert!(autostart_registered(&name).unwrap());
        // 上書きしても 1 つ。
        register_autostart(&name, Path::new(r"C:\x\app.exe"), &[]).unwrap();
        assert!(autostart_registered(&name).unwrap());
        unregister_autostart(&name).unwrap();
        assert!(!autostart_registered(&name).unwrap());
        // 冪等。
        unregister_autostart(&name).unwrap();
    }
}
