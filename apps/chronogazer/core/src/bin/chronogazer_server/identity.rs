//! 参加と離脱。秘密は引数で受け取らず、未知の引数も表示しない。

use crate::password_input as pw;
use banto_identity::Audience;
use chronogazer_core::identity::{change, Change};
use zeroize::Zeroizing;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Args {
    desktop: bool,
    join: Option<(String, String)>,
}

pub(crate) fn parse(join: bool, args: &[String]) -> Result<Args, String> {
    let (mut desktop, mut aud, mut username) = (false, None, None);
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let dest = match flag.as_str() {
            "--desktop" if !desktop => {
                desktop = true;
                continue;
            }
            "--aud" if join && aud.is_none() => &mut aud,
            "--username" if join && username.is_none() => &mut username,
            _ => return Err("共通認証の引数が不明または重複しています".into()),
        };
        *dest = Some(
            iter.next()
                .filter(|v| !v.starts_with("--") && !v.trim().is_empty())
                .ok_or("引数の値がありません")?
                .clone(),
        );
    }
    let join = if join {
        let aud = aud.ok_or("--aud が必要です")?;
        if !Audience::parse(&aud).is_ok_and(|value| value.kind() == "cg") {
            return Err("ChronoGazer のアプリ ID を指定してください".into());
        }
        Some((aud, username.ok_or("--username が必要です")?))
    } else {
        None
    };
    Ok(Args { desktop, join })
}

fn input() -> Result<(Zeroizing<String>, Zeroizing<String>), String> {
    let error = |_| "アプリ資格とパスワードを読み取れません".to_owned();
    let (secret, password) = if pw::stdin_is_terminal() {
        pw::read_password_twice_hidden(
            "アプリ資格（非表示）: ",
            "Hub 管理者のパスワード（非表示）: ",
        )
        .map_err(error)?
    } else {
        let mut input = std::io::stdin().lock();
        (
            pw::read_password_line(&mut input).map_err(error)?,
            pw::read_password_line(&mut input).map_err(error)?,
        )
    };
    let pair = (Zeroizing::new(secret), Zeroizing::new(password));
    if pair.0.is_empty() || pair.1.is_empty() {
        return Err(
            "標準入力の 1 行目にアプリ資格、2 行目に Hub 管理者のパスワードが必要です".into(),
        );
    }
    Ok(pair)
}

pub(crate) fn run(args: Args) -> i32 {
    let layout = match crate::start::resolve_layout() {
        Ok(layout) => layout,
        Err(code) => return code,
    };
    let result = (|| {
        let runtime = tokio::runtime::Runtime::new().map_err(|err| err.to_string())?;
        let pair;
        let change_request = match &args.join {
            Some((aud, username)) => {
                pair = input()?;
                Change::Join {
                    aud,
                    username,
                    secret: &pair.0,
                    password: &pair.1,
                }
            }
            None => Change::Leave,
        };
        runtime
            .block_on(change(layout, args.desktop, change_request))
            .map_err(|err| err.to_string())
    })();
    match result {
        Ok(message) => {
            println!("{message}");
            0
        }
        Err(message) => {
            eprintln!("ChronoGazer: {message}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_only_public_parameters_for_the_right_app() {
        let args = |values: &[&str]| values.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let aud = "cg:0123456789abcdef0123456789abcdef";
        let parsed = parse(
            true,
            &args(&["--desktop", "--username", "operator", "--aud", aud]),
        )
        .unwrap();
        assert!(parsed.desktop);
        assert_eq!(parsed.join, Some((aud.into(), "operator".into())));
        assert_eq!(parse(false, &args(&["--desktop"])).unwrap().join, None);
        for bad in [
            args(&["--aud", aud]),
            args(&[
                "--aud",
                "alarm:0123456789abcdef0123456789abcdef",
                "--username",
                "operator",
            ]),
            args(&[
                "--username",
                "operator",
                "--aud",
                aud,
                "--desktop",
                "--desktop",
            ]),
            args(&[
                "--username",
                "operator",
                "--aud",
                aud,
                "--secret",
                "sensitive",
            ]),
            args(&[
                "--username",
                "operator",
                "--aud",
                aud,
                "--password=sensitive",
            ]),
        ] {
            assert!(!parse(true, &bad).unwrap_err().contains("sensitive"));
            assert!(!parse(false, &bad).unwrap_err().contains("sensitive"));
        }
    }
}
