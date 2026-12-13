//! 参加と離脱。秘密は引数で受け取らず、未知の引数も表示しない。

use crate::password_input as pw;
use banto_identity::Audience;
use banto_identity_trust::remote;
use chronogazer_core::identity::{change, Change};
use zeroize::Zeroizing;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Args {
    desktop: bool,
    join: Option<(String, String)>,
    remote: Option<RemoteArgs>,
}

#[derive(Debug, PartialEq, Eq)]
struct RemoteArgs {
    issuer: String,
    iss: String,
    tls: String,
    key: String,
}

pub(crate) fn parse(join: bool, args: &[String]) -> Result<Args, String> {
    let (mut desktop, mut aud, mut username) = (false, None, None);
    let (mut issuer, mut iss, mut tls, mut key) = (None, None, None, None);
    let mut iter = args.iter();
    while let Some(flag) = iter.next() {
        let dest = match flag.as_str() {
            "--desktop" if !desktop => {
                desktop = true;
                continue;
            }
            "--issuer" if join && issuer.is_none() => &mut issuer,
            "--iss" if join && iss.is_none() => &mut iss,
            "--tls-sha256" if join && tls.is_none() => &mut tls,
            "--key-sha256" if join && key.is_none() => &mut key,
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
    const REMOTE_REQUIRED: &str = "別の PC の Hub への参加には \
        --issuer・--iss・--tls-sha256・--key-sha256 がすべて必要です";
    let remote = match (issuer, iss, tls, key) {
        (None, None, None, None) => None,
        (Some(issuer), Some(iss), Some(tls), Some(key)) => Some(RemoteArgs {
            issuer,
            iss,
            tls,
            key,
        }),
        _ => return Err(REMOTE_REQUIRED.into()),
    };
    Ok(Args {
        desktop,
        join,
        remote,
    })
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

pub(crate) fn probe(issuer: &str) -> i32 {
    let result = tokio::runtime::Runtime::new()
        .map_err(|err| err.to_string())
        .and_then(|rt| rt.block_on(remote::probe(issuer)));
    report(result)
}

pub(crate) fn run(args: Args) -> i32 {
    let layout = match crate::start::resolve_layout() {
        Ok(layout) => layout,
        Err(code) => return code,
    };
    let result = (|| {
        let runtime = tokio::runtime::Runtime::new().map_err(|err| err.to_string())?;
        // 照会で得た値は引き継がず、秘密の入力前に改めて全項目を照合する。
        let trust = match &args.remote {
            Some(r) => Some(runtime.block_on(remote::confirm(&r.issuer, &r.iss, &r.tls, &r.key))?),
            None => None,
        };
        let pair;
        let change_request = match &args.join {
            Some((aud, username)) => {
                pair = input()?;
                Change::Join {
                    aud,
                    username,
                    secret: &pair.0,
                    password: &pair.1,
                    remote: trust.as_ref(),
                }
            }
            None => Change::Leave,
        };
        runtime
            .block_on(change(layout, args.desktop, change_request))
            .map_err(|err| err.to_string())
    })();
    report(result)
}

fn report(result: Result<String, String>) -> i32 {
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
    fn remote_requires_every_option_exactly_once() {
        let base = ["--aud", "cg:0123456789abcdef", "--username", "owner"];
        let remote = [
            ["--issuer", "https://hub.test:8727"],
            ["--iss", "id"],
            ["--tls-sha256", "tls"],
            ["--key-sha256", "key"],
        ];
        let make = |mask: u8| {
            base.into_iter()
                .chain(
                    remote
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask & (1 << i) != 0)
                        .flat_map(|(_, pair)| *pair),
                )
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert!(parse(true, &make(0)).unwrap().remote.is_none());
        for mask in 1..15 {
            assert!(parse(true, &make(mask)).is_err());
        }
        let all = make(15);
        assert!(parse(true, &all).unwrap().remote.is_some());
        for pair in remote {
            let mut args = all.clone();
            args.extend(pair.map(str::to_owned));
            assert!(parse(true, &args).is_err());
            assert!(parse(false, &pair.map(str::to_owned)).is_err());
        }
    }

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
