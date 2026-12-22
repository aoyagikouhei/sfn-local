//! ARN と名前の規則。

use crate::error::ApiError;

pub const STATE_MACHINE_SEGMENT: &str = ":stateMachine:";
pub const EXECUTION_SEGMENT: &str = ":execution:";
/// ARN の種類（6 つ目の区分）。
pub const STATE_MACHINE_TYPE: &str = "stateMachine";
const EXECUTION_TYPE: &str = "execution";

/// ステートマシン名・実行名の最大長。バイト数ではなく文字数で数える（2026-09-07 実測）。
pub const NAME_MAX_CHARS: usize = 80;

/// ARN の形の粗い判定。`InvalidArn` と `*DoesNotExist` の境界は未実測で、実測したのは
/// `not-an-arn` のような明らかに壊れた入力だけ（2026-09-07）。
pub fn is_arn_like(arn: &str, segment: &str) -> bool {
    arn.starts_with("arn:") && arn.contains(segment)
}

/// ARN の前置きと種類の検査（2026-12-22 実測）。`is_arn_like` と違い、どこが誤りかを文言に入れる。
/// 区分の足りない ARN の文言は未実測で、前置きの誤りと同じにする。サービス・リージョン・アカウントの誤りは
/// 実行の ARN でだけ実測していて、`check_execution_arn` で見る。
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

/// 実行の ARN の検査。StopExecution と GetExecutionHistory で同じ（2026-12-22 実測）。1 つずつ誤らせて測ったので、
/// 2 つ以上誤ったときにどれが先に出るかは未実測。実行名の文字は見ない（本物も無い実行として扱う）。
pub fn check_execution_arn(arn: &str, region: &str, account_id: &str) -> Result<(), ApiError> {
    check_arn(arn, EXECUTION_TYPE)?;
    let parts: Vec<&str> = arn.split(':').collect();
    // `check_arn` が 6 つ目の区分まであることを確かめている。
    if parts[2] != "states" {
        return Err(ApiError::invalid_arn_detail(&format!(
            "Service not valid in this context: {}",
            parts[2]
        )));
    }
    if parts[3] != region {
        return Err(ApiError::invalid_arn_detail(&format!(
            "Expected the ARN {arn} to be within region ({region})."
        )));
    }
    // 測ったのは実行名の区分が無いときだけ。区分があって空のときも同じにする（未実測）。
    if parts.get(7).is_none_or(|name| name.is_empty()) {
        return Err(ApiError::invalid_arn_detail(&format!(
            "Resource path not valid: {arn}"
        )));
    }
    if parts[4] != account_id {
        return Err(ApiError::access_denied(account_id));
    }
    Ok(())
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

/// DISTRIBUTED の Map の実行（Map Run）の ARN。形は AWS のドキュメントのとおり。
pub fn map_run_arn(state_machine_arn: &str, label: &str, id: &str) -> String {
    let arn = state_machine_arn.replacen(STATE_MACHINE_SEGMENT, ":mapRun:", 1);
    format!("{arn}/{label}:{id}")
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
    fn 実行の_arn_の検査は誤りの場所ごとに文言が違う() {
        let check = |arn| check_execution_arn(arn, "us-east-1", "123456789012");
        for ok in [
            "arn:aws:states:us-east-1:123456789012:execution:m:run",
            "arn:aws:states:us-east-1:123456789012:execution:m:a*b",
        ] {
            assert_eq!(check(ok), Ok(()), "{ok}");
        }

        let no_name = "arn:aws:states:us-east-1:123456789012:execution:m";
        let empty_name = "arn:aws:states:us-east-1:123456789012:execution:m:";
        let other_region = "arn:aws:states:eu-west-1:123456789012:execution:m:run";
        for (arn, detail) in [
            ("abc", "Invalid ARN prefix: abc".to_string()),
            (
                "arn:aws:states:us-east-1:123456789012:stateMachine:m",
                "Resource type not valid in this context: stateMachine".into(),
            ),
            (
                "arn:aws:states:us-east-1:123456789012:express:m:run:id",
                "Resource type not valid in this context: express".into(),
            ),
            (no_name, format!("Resource path not valid: {no_name}")),
            (empty_name, format!("Resource path not valid: {empty_name}")),
            (
                "arn:aws:lambda:us-east-1:123456789012:execution:m:run",
                "Service not valid in this context: lambda".into(),
            ),
            (
                other_region,
                format!("Expected the ARN {other_region} to be within region (us-east-1)."),
            ),
        ] {
            assert_eq!(
                check(arn),
                Err(ApiError::invalid_arn_detail(&detail)),
                "{arn}"
            );
        }
        assert_eq!(
            check("arn:aws:states:us-east-1:999999999999:execution:m:run"),
            Err(ApiError::access_denied("123456789012"))
        );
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
