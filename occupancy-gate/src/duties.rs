//! 機械の電源まわりの仕事の決まり（眠る・眠ってほしいの頼みに答える・注記を直す）。
//! OS にもクラスタにも触らない。
//!
//! - 眠る：占有なしで起きてから 120 秒で眠る。復旧中と、占有がある間は眠らない。
//! - 眠ってほしいの頼みごとに答える（sleep-answer「<ID> <答え>」）。
//!   頼みを出すのは資源の係で、受け取り中が無くなった後なので、人の操作は待たない。
//! - 注記を ASCII の短い文字列に保つ。

use std::collections::BTreeMap;

use crate::clock::{Awake, Millis};
use crate::gate::State;
use crate::lease::Names;

/// 占有なしで起きてから眠るまで。
pub const IDLE_SLEEP_AFTER: Millis = Millis(120_000);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SleepRequest {
    pub id: String,
    pub force: bool,
}

/// 注記 sleep-request を読む。形が違えば None（答えない）。
pub fn sleep_request(names: &Names, ann: &BTreeMap<String, String>) -> Option<SleepRequest> {
    let v = ann.get(&names.sleep_request())?;
    let (id, mode) = v.split_once(' ')?;
    if id.is_empty() || id.contains(char::is_whitespace) {
        return None;
    }
    match mode {
        "normal" => Some(SleepRequest {
            id: id.into(),
            force: false,
        }),
        "force" => Some(SleepRequest {
            id: id.into(),
            force: true,
        }),
        _ => None,
    }
}

/// 頼みごとへの答え。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SleepAnswer {
    /// 眠る。
    Sleeping,
    /// 眠っている間に書かれた頼みごと（起こした方が後なので捨てる）。
    Dropped,
    /// 頼みの後に次の占有が受け取られていた。
    BusyJob(String),
    /// 復旧中。
    BusyRecovery,
}

impl SleepAnswer {
    pub fn annotation(&self, id: &str) -> String {
        match self {
            SleepAnswer::Sleeping => format!("{id} sleeping"),
            SleepAnswer::Dropped => format!("{id} dropped"),
            SleepAnswer::BusyJob(uid) => format!("{id} busy-job {uid}"),
            SleepAnswer::BusyRecovery => format!("{id} busy-recovery"),
        }
    }
}

/// 頼みごとにどう答えるか。`seen_before_wake`：その頼みを、最後の復帰より前の読み取りで初めて見た。
pub fn answer_sleep(state: State, holder_uid: Option<&str>, seen_before_wake: bool) -> SleepAnswer {
    if seen_before_wake {
        return SleepAnswer::Dropped;
    }
    match state {
        State::Recovery => SleepAnswer::BusyRecovery,
        _ => match holder_uid {
            Some(uid) => SleepAnswer::BusyJob(uid.to_string()),
            None => SleepAnswer::Sleeping,
        },
    }
}

/// 頼みごとが無いときに、自分で眠るか。`last_occupied`：最後に占有があった時点か、起動・復帰の時点の遅い方。
/// クラスタに届かないとき（Unreadable）は眠らない（眠るのは Windows の設定に任せる）。
pub fn should_sleep(state: State, now: Awake, last_occupied: Awake) -> bool {
    state == State::NoOccupancy
        && now.0.saturating_sub(last_occupied.0) >= IDLE_SLEEP_AFTER.0 as u64
}

/// 消すべき注記（設定の接頭辞の注記のうち、ASCII の印字できる文字でないか 256 文字を超えるもの）。
pub fn annotations_to_repair(names: &Names, ann: &BTreeMap<String, String>) -> Vec<String> {
    ann.iter()
        .filter(|(k, v)| {
            k.starts_with(names.prefix())
                && (v.chars().count() > 256 || v.chars().any(|c| !(' '..='~').contains(&c)))
        })
        .map(|(k, _)| k.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n() -> Names {
        Names::new("example.invalid/")
    }

    fn ann(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn 眠ってほしいの頼みごとを読む() {
        assert_eq!(
            sleep_request(&n(), &ann(&[(n().sleep_request().as_str(), "w-123 force")])),
            Some(SleepRequest {
                id: "w-123".into(),
                force: true
            })
        );
        assert!(
            sleep_request(&n(), &ann(&[(n().sleep_request().as_str(), "w-123 now")])).is_none()
        );
        assert!(sleep_request(&n(), &ann(&[(n().sleep_request().as_str(), " normal")])).is_none());
        assert!(sleep_request(&n(), &ann(&[])).is_none());
    }

    #[test]
    fn 眠ってほしいの頼みごとに_どう答えるか() {
        use State::*;
        assert_eq!(
            answer_sleep(NoOccupancy, None, false),
            SleepAnswer::Sleeping
        );
        assert_eq!(answer_sleep(NoOccupancy, None, true), SleepAnswer::Dropped);
        assert_eq!(
            answer_sleep(Machine, Some("u2"), false),
            SleepAnswer::BusyJob("u2".into())
        );
        assert_eq!(
            answer_sleep(Human, Some("u3"), false),
            SleepAnswer::BusyJob("u3".into())
        );
        assert_eq!(
            answer_sleep(Recovery, None, false),
            SleepAnswer::BusyRecovery
        );
        assert_eq!(
            SleepAnswer::BusyJob("u2".into()).annotation("w-1"),
            "w-1 busy-job u2"
        );
    }

    #[test]
    fn 占有なしで起きた機械は_何秒で眠るか() {
        let t0 = Awake(1_000);
        assert!(!should_sleep(
            State::NoOccupancy,
            Awake(1_000 + 119_000),
            t0
        ));
        assert!(should_sleep(State::NoOccupancy, Awake(1_000 + 121_000), t0));
        for s in [
            State::Human,
            State::Machine,
            State::Recovery,
            State::Unreadable,
        ] {
            assert!(!should_sleep(s, Awake(1_000 + 121_000), t0), "{s:?}");
        }
    }

    #[test]
    fn 注記にどんな値があると_消すか() {
        let a256 = "a".repeat(256);
        let a257 = "a".repeat(257);
        let a = ann(&[
            ("example.invalid/x256", a256.as_str()),
            ("example.invalid/x257", a257.as_str()),
            ("example.invalid/ja", "あ"),
            ("other.example/ja", "あ"),
        ]);
        assert_eq!(
            annotations_to_repair(&n(), &a),
            vec![
                "example.invalid/ja".to_string(),
                "example.invalid/x257".to_string()
            ]
        );
    }
}
