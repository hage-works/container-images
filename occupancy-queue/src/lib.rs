//! 占有のキューの汎用の部品。
//!
//! いまあるのは、順番係が 1 回に何をするかを、時刻を引数に取って決める部分（[`decide`]）と、CRD の値の形と写し（[`crd`]）。
//! k8s の API には触らないので、時刻と要求の一覧を渡すだけで単体テストができる。

pub mod client;
pub mod cluster;
pub mod crd;
pub mod decide;
pub mod names;
pub mod reconcile;
pub mod status;
