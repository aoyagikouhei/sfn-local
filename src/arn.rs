//! ARN と名前の規則。

use crate::error::ApiError;

pub const STATE_MACHINE_SEGMENT: &str = ":stateMachine:";
pub const EXECUTION_SEGMENT: &str = ":execution:";
/// ARN の種類（6 つ目の区分）。
pub const STATE_MACHINE_TYPE: &str = "stateMachine";

/// ステートマシン名・実行名の最大長。バイト数ではなく文字数で数える（2026-09-07 実測）。
pub const NAME_MAX_CHARS: usize = 80;

/// ARN の形の粗い判定。`InvalidArn` と `*DoesNotExist` の境界は未実測で、実測したのは
/// `not-an-arn` のような明らかに壊れた入力だけ（2026-09-07）。
pub fn is_arn_like(arn: &str, segment: &str) -> bool {
    arn.starts_with("arn:") && arn.contains(segment)
}

/// ARN の前置きと種類の検査（2026-12-22 実測）。`is_arn_like` と違い、どこが誤りかを文言に入れる。
/// 区分の足りない ARN の文言は未実測で、前置きの誤りと同じにする。サービス・リージョン・アカウントの誤りは
/// 実行の ARN でだけ実測していて、ここでは見ない。
pub fn check_arn(arn: &str, resource_type: &str) -> Result<(), ApiError> {
    if !arn.starts_with("arn:") {
        return Err(ApiError::invalid_arn(arn));
    }
    match arn.split(':').nth(5) {
        Some(found) if found == resource_type => Ok(()),
        Some(found) => Err(ApiError::invalid_arn_detail(&format!(
            "Resource type not valid in this context: {found}"
        ))),
        None => Err(ApiError::invalid_arn(arn)),
    }
}

/// 版（末尾の `:<数字>`）を外した ARN。版が付いていなければ `None`。
pub fn without_version(arn: &str) -> Option<&str> {
    let (base, version) = arn.rsplit_once(':')?;
    (!version.is_empty() && version.bytes().all(|b| b.is_ascii_digit())).then_some(base)
}

pub fn state_machine_arn(region: &str, account_id: &str, name: &str) -> String {
    format!("arn:aws:states:{region}:{account_id}{STATE_MACHINE_SEGMENT}{name}")
}

/// 実行の ARN は、ステートマシンの ARN の `:stateMachine:` を `:execution:` にして末尾に実行名を足したもの
/// （2026-09-07 実測）。
pub fn execution_arn(state_machine_arn: &str, name: &str) -> String {
    format!(
        "{}:{name}",
        state_machine_arn.replacen(STATE_MACHINE_SEGMENT, EXECUTION_SEGMENT, 1)
    )
}

/// 名前に使えない文字（AWS のドキュメントの一覧。空白、`< > { } [ ] ? * " # % \ ^ | ~ ` $ & , ; : /`、制御文字）。
/// 単独のサロゲートは JSON の段階で弾かれるので来ない。
pub fn has_forbidden_name_char(name: &str) -> bool {
    name.chars().any(|c| {
        c.is_whitespace()
            || "<>{}[]?*\"#%\\^|~`$&,;:/".contains(c)
            || ('\u{0}'..='\u{1F}').contains(&c)
            || ('\u{7F}'..='\u{9F}').contains(&c)
            || c == '\u{FFFE}'
            || c == '\u{FFFF}'
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 実行の_arn_はステートマシンの_arn_から組み立てる() {
        assert_eq!(
            execution_arn(
                "arn:aws:states:us-east-1:123456789012:stateMachine:example",
                "run-1"
            ),
            "arn:aws:states:us-east-1:123456789012:execution:example:run-1"
        );
    }

    #[test]
    fn arn_の形は前置きとセグメントで見る() {
        let arn = "arn:aws:states:us-east-1:123456789012:stateMachine:example";
        assert!(is_arn_like(arn, STATE_MACHINE_SEGMENT));
        assert!(!is_arn_like("not-an-arn", STATE_MACHINE_SEGMENT));
        assert!(!is_arn_like(
            "arn:aws:states:us-east-1:123456789012:activity:example",
            STATE_MACHINE_SEGMENT
        ));
    }

    #[test]
    fn arn_の検査は誤りの場所を文言に入れる() {
        let check = |arn| check_arn(arn, STATE_MACHINE_TYPE);
        assert_eq!(
            check("arn:aws:states:us-east-1:123456789012:stateMachine:example"),
            Ok(())
        );
        assert_eq!(
            check("arn:aws:states:us-east-1:123456789012:express:example:run"),
            Err(ApiError::invalid_arn_detail(
                "Resource type not valid in this context: express"
            ))
        );
        for bad in ["abc", "arn:aws:states"] {
            assert_eq!(check(bad), Err(ApiError::invalid_arn(bad)));
        }
    }

    #[test]
    fn 数字だけの末尾を版として外す() {
        assert_eq!(
            without_version("a:stateMachine:m:12"),
            Some("a:stateMachine:m")
        );
        for arn in [
            "a:stateMachine:m",
            "a:stateMachine:m:",
            "a:stateMachine:m:v1",
            "abc",
        ] {
            assert_eq!(without_version(arn), None, "{arn}");
        }
    }

    #[test]
    fn 名前に使えない文字を弾く() {
        for bad in [
            "a b",
            "a\tb",
            "a<b",
            "a{b",
            "a?b",
            "a\"b",
            "a\\b",
            "a`b",
            "a$b",
            "a:b",
            "a/b",
            "a\u{1}b",
            "a\u{7F}b",
            "a\u{FFFE}b",
        ] {
            assert!(has_forbidden_name_char(bad), "{bad:?}");
        }
        for ok in ["abc", "a-b_c.d", "0123", "あいう"] {
            assert!(!has_forbidden_name_char(ok), "{ok:?}");
        }
    }
}
