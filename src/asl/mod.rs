//! ASL の定義（`definition`、Task は `task`、Choice は `choice`、Wait は `wait`、Fail は `fail`、Map は `map`、フィールドの読み方は `fields`）と
//! JSONPath の部分集合（`path`、フィルタは `filter`、組み込み関数は `intrinsic`）、実行時エラーの文言（`reason`）。

pub mod choice;
pub mod definition;
pub mod fail;
mod fields;
mod filter;
mod intrinsic;
pub mod map;
pub mod path;
pub mod reason;
pub mod task;
pub mod wait;

pub use definition::{Definition, parse};
