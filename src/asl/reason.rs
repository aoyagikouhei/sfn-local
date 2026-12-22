//! 実行時エラーの文言（`Cause` になる）。

use std::fmt::Display;

/// 入力の値を引用する文言は、ログに出す形を別に持つ。ログには入力の中身を出さず、API と履歴には本物と同じ文言を返す。
///
/// 値を引用する文言は必ず [`quoting`](Self::quoting) で作る。`From` で作ると、引用した値がログに出る。
/// できあがった文言から値を探して伏せることはしない（値の中に同じ言い回しや引用符が入りうる）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    text: String,
    /// 値を伏せた形。`None` なら、伏せるものが無い。
    masked: Option<String>,
}

impl Reason {
    /// `value` を引用する文言。`build` は、値と、値の代わりに書く `(omitted)` のそれぞれで呼ぶ。
    pub fn quoting(value: &dyn Display, build: impl Fn(&dyn Display) -> String) -> Self {
        Self {
            text: build(value),
            masked: Some(build(&"(omitted)")),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    #[cfg(test)]
    pub fn into_text(self) -> String {
        self.text
    }

    /// ログに出す形。
    pub fn logged(&self) -> &str {
        self.masked.as_deref().unwrap_or(&self.text)
    }

    pub fn prefixed(self, prefix: &str) -> Self {
        let join = |text: String| format!("{prefix}{text}");
        Self {
            text: join(self.text),
            masked: self.masked.map(join),
        }
    }
}

/// 値を引用しない文言。
impl From<String> for Reason {
    fn from(text: String) -> Self {
        Self { text, masked: None }
    }
}
