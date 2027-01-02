//! Windows の包み。unsafe は、このモジュールの中だけに置く。
//!
//! 包みは OS の関数を呼んで値を集め、判定は OS に触らない関数（gate・keys・screen・yield_screen・recovery）に任せる。
//! どの関数も、実機で確かめるまで「動く」とは書かない。GitHub Actions の Windows の実行機では、
//! 画面が要らないもの（時計・プロセス・電源の要求・イベントログ）の単体テストを流す。
#![allow(unsafe_code)]

pub mod console;
pub mod display;
pub mod eventlog;
pub mod input;
pub mod notice;
pub mod power;
pub mod process;
pub mod suspend;
pub mod time;

/// 文字列を、Windows の関数に渡す 0 終わりの UTF-16 にする。
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
