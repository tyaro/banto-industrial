//! `prepare-tls` の既定の SAN にするコンピューター名（P7b-2）。環境変数（`COMPUTERNAME`）は
//! 読まず、OS に問い合わせる（`GetComputerNameExW`）。DNS のホスト名と、ドメインに入っていれば
//! 完全修飾の名前も返す（重複は除く）。

/// この PC の DNS のホスト名と完全修飾の名前（取れなければ空）。
#[cfg(windows)]
pub fn computer_names() -> Vec<String> {
    use windows_sys::Win32::System::SystemInformation::{
        ComputerNameDnsFullyQualified, ComputerNameDnsHostname, GetComputerNameExW,
    };
    let mut names: Vec<String> = Vec::new();
    for format in [ComputerNameDnsHostname, ComputerNameDnsFullyQualified] {
        let mut size: u32 = 0;
        // SAFETY: 大きさを問い合わせるだけ（バッファは null、`size` は書ける u32）。
        unsafe { GetComputerNameExW(format, std::ptr::null_mut(), &mut size) };
        if size == 0 {
            continue;
        }
        let mut buffer = vec![0u16; size as usize];
        // SAFETY: `buffer` は `size` 個の u16 を持ち、`size` はその個数を渡す。
        let ok = unsafe { GetComputerNameExW(format, buffer.as_mut_ptr(), &mut size) };
        if ok == 0 {
            continue;
        }
        let name = String::from_utf16_lossy(&buffer[..(size as usize).min(buffer.len())]);
        if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

/// Windows でなければ取らない（`--dns`・`--ip` で指定する）。
#[cfg(not(windows))]
pub fn computer_names() -> Vec<String> {
    Vec::new()
}
