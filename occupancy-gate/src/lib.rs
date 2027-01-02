//! 常駐：占有のキューの受け取り中の占有者を Lease から読み、Windows の画面の扉を開け閉めする。
//!
//! - [`gate`]：占有と復旧の記録から、画面の扉を開けるか閉めるかを決める。
//! - [`recovery`]：復旧中の上限を、機械が動いていた時間で数える。
//! - [`handoff`]：次の占有者（毎晩のテストなど）が、前の占有の扉が閉まったと見て始めてよいかを決める。
//!
//! - [`duties`]：電源まわりの仕事（眠る・眠ってほしいの頼みごと・注記の掃除）。
//! - [`lease`]：Lease の注記の値の形（読む・書く）。[`timefmt`]：クラスタの時刻の読み書き。
//! - [`yield_screen`]：目的が `agent-test` の占有の間、テスト用の常駐に画面を渡すか。
//!
//! - [`cluster`]：Lease の読み取りと注記の書き込み（クラスタに触るのはここだけ）。
//!
//! - [`win`]：Windows の包み（時計・プロセス・電源の要求・ディスプレイ・イベントログ・案内の窓とフック）。unsafe はここだけ。
//!
//! cluster と win のほかは、時刻と記録を引数に取る関数で、OS にもクラスタにも触らない。

pub mod check;
pub mod clock;
pub mod cluster;
pub mod duties;
pub mod gate;
pub mod handoff;
pub mod keys;
pub mod lease;
pub mod local;
pub mod recovery;
pub mod screen;
pub mod timefmt;
#[cfg(windows)]
pub mod win;
pub mod yield_screen;
