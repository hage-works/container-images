//! 名前の仮の値を 1 か所に集める。
//! リポジトリと API グループの名前が決まったら、ここだけを変える。

/// CRD の API グループ（仮の値）。
pub const API_GROUP: &str = "occupancy.example.invalid";

/// CRD の版。
pub const API_VERSION: &str = "v1alpha1";

/// キューの種類の名前（kind）。
pub const QUEUE_KIND: &str = "OccupancyQueue";

/// 占有の要求の種類の名前（kind）。
pub const MESSAGE_KIND: &str = "Occupancy";

/// 資源のグループを止める印の種類の名前（kind）。
pub const PAUSE_KIND: &str = "OccupancyGroupPause";

/// グループ ID を写すラベルの名前。
pub fn message_group_label() -> String {
    format!("{API_GROUP}/message-group-id")
}

/// 状態を写すラベルの名前。
pub fn state_label() -> String {
    format!("{API_GROUP}/state")
}

/// 要求が今いるキューを写すラベルの名前（デッドレターに移った要求は、移った先のキュー）。
pub fn queue_label() -> String {
    format!("{API_GROUP}/queue")
}
