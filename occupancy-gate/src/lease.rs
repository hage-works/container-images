//! Lease の注記の読み書き。
//!
//! ここは値の形だけを扱い、クラスタには触らない（触るのは src/cluster.rs）。
//! 注記の値はどれも ASCII の JSON か空白区切りの語にし、Windows のユーザー名や復旧の理由は JSON の文字列に入れる。

use std::borrow::Cow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::clock::{Awake, ClusterTime};
use crate::gate::{Decision, Holder, Reading};
use crate::recovery::RecoveryRecord;
use crate::timefmt;

/// 注記の名前。接頭辞（例 `example.invalid/`）は設定ファイルから渡し、使う側の名前をソースに書かない。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names {
    prefix: String,
}

impl Names {
    /// 接頭辞は `/` で終わる（無ければ足す）。
    pub fn new(prefix: &str) -> Self {
        let mut prefix = prefix.to_string();
        if !prefix.ends_with('/') {
            prefix.push('/');
        }
        Names { prefix }
    }
    fn key(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }
    /// 接頭辞（直す対象の注記を見分ける）。
    pub fn prefix(&self) -> &str {
        &self.prefix
    }
    /// 資源の係が、受け取り中の占有を写す注記。受け取り中が無ければ、注記が無い。
    pub fn occupancy(&self) -> String {
        self.key("occupancy")
    }
    /// 常駐の扉の記録（「<open|closed> <uid か -> <進まない時計>」）。
    pub fn gate(&self) -> String {
        self.key("gate")
    }
    /// 常駐の生存の印（値が変わることだけを読む側が見る）。
    pub fn agent_seen(&self) -> String {
        self.key("agent-seen")
    }
    /// 復旧の記録（復旧中だけある）。
    pub fn recovery(&self) -> String {
        self.key("recovery")
    }
    /// 前回の終わり方（イベント 41・6008 を読んだ結果）。
    pub fn last_shutdown(&self) -> String {
        self.key("last-shutdown")
    }
    /// 眠ってほしいの頼みごと（「<ID> normal|force」）。
    pub fn sleep_request(&self) -> String {
        self.key("sleep-request")
    }
    /// 頼みごとへの答え（「<ID> <答え>」）。
    pub fn sleep_answer(&self) -> String {
        self.key("sleep-answer")
    }
    /// 占有のある間に眠っていた記録（「<眠っていた秒> <占有の要求の uid>」）。
    pub fn slept(&self) -> String {
        self.key("slept")
    }
    /// 最後に人の操作があったクラスタの時刻。
    pub fn last_used(&self) -> String {
        self.key("last-used")
    }
    /// 確かめの頼み（本物の Lease に、確かめる側が書く。src/check.rs）。
    pub fn agent_check_request(&self) -> String {
        self.key("agent-check-request")
    }
    /// 確かめの答え（自分の Lease に書く。src/check.rs）。
    pub fn agent_check_answer(&self) -> String {
        self.key("agent-check-answer")
    }
}

/// 注記 occupancy の値（資源の係が書く）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OccupancyCopy {
    pub uid: String,
    pub kind: String,
    pub class: String,
    pub purpose: String,
    /// 期限（status.visibleAt）。RFC 3339 の UTC。
    pub visible_at: String,
}

/// 注記 recovery の値（常駐が書く）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecoveryCopy {
    pub user: String,
    pub reason: String,
    pub used_seconds: i64,
    pub limit_seconds: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LeaseError {
    /// 応答の Date ヘッダーが無いか読めない。
    Date,
    /// 注記 occupancy が読めない（読めない記録では開けない）。
    Occupancy(String),
}

/// 1 回の読み取りを、扉の判定の引数にする。
pub fn reading_from(
    names: &Names,
    annotations: &BTreeMap<String, String>,
    date_header: Option<&str>,
    read_at: Awake,
) -> Result<Reading, LeaseError> {
    let cluster_now: ClusterTime = date_header
        .and_then(timefmt::parse_http_date)
        .ok_or(LeaseError::Date)?;
    let holder = match annotations.get(&names.occupancy()) {
        None => None,
        Some(v) => {
            let c: OccupancyCopy =
                serde_json::from_str(v).map_err(|e| LeaseError::Occupancy(e.to_string()))?;
            let visible_at = timefmt::parse_rfc3339(&c.visible_at)
                .ok_or_else(|| LeaseError::Occupancy(format!("visibleAt {}", c.visible_at)))?;
            Some(Holder {
                uid: c.uid,
                kind: c.kind,
                class: c.class,
                purpose: c.purpose,
                visible_at,
            })
        }
    };
    Ok(Reading {
        read_at,
        cluster_now,
        holder,
    })
}

/// 注記 1 つの変更。値が None なら消す。
pub type Change = (Cow<'static, str>, Option<String>);

/// 常駐が 1 回の判定で書く注記。値が None の注記は消す。
///
/// 書き込みは、読んだ Lease に変えた注記を入れて update で送る（resourceVersion が読んだときと違えば 409 で断られる）。
/// 扉の記録は「どの読み取りから決めたか」の証拠なので、読んだ後に占有が変わっていたら書かずに読み直す。
pub fn annotation_changes(
    names: &Names,
    decision: &Decision,
    now: Awake,
    cluster_now: ClusterTime,
    recovery: Option<(&RecoveryRecord, &str)>,
    last_shutdown: Option<&str>,
) -> Vec<Change> {
    let mut c = vec![
        (names.gate().into(), Some(decision.gate_annotation(now))),
        (
            names.agent_seen().into(),
            Some(timefmt::rfc3339(cluster_now)),
        ),
        (
            names.recovery().into(),
            match recovery {
                Some((r, user)) if r.active() => Some(ascii_json(
                    &serde_json::to_string(&RecoveryCopy {
                        user: user.to_string(),
                        reason: r.reason.clone(),
                        used_seconds: r.used.0 / 1000,
                        limit_seconds: r.limit.0 / 1000,
                    })
                    .expect("RecoveryCopy は必ず JSON にできる"),
                )),
                _ => None,
            },
        ),
    ];
    if let Some(s) = last_shutdown {
        c.push((names.last_shutdown().into(), Some(s.to_string())));
    }
    c
}

/// JSON の文字列の中の ASCII でない文字を \\uXXXX に書き換える（JSON としての意味は変わらない）。
/// 注記の値を ASCII に保つ。
pub fn ascii_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// 読んだ Lease の JSON に注記の変更を入れる（ほかの欄と、ほかの注記はそのまま）。
pub fn apply_changes(lease: &mut Value, changes: &[Change]) {
    let meta = lease
        .as_object_mut()
        .map(|o| o.entry("metadata").or_insert_with(|| json!({})));
    let Some(meta) = meta.and_then(Value::as_object_mut) else {
        return;
    };
    let ann = meta
        .entry("annotations")
        .or_insert_with(|| json!({}))
        .as_object_mut();
    let Some(ann) = ann else { return };
    for (k, v) in changes {
        match v {
            Some(v) => {
                ann.insert(k.to_string(), json!(v));
            }
            None => {
                ann.remove(k.as_ref());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Millis;
    use crate::gate::{self, Inputs};
    use crate::recovery::{BootId, Tick};

    const DATE: &str = "Sat, 02 Jan 2027 04:05:59 GMT";

    fn n() -> Names {
        Names::new("example.invalid")
    }

    fn ann(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn 注記_occupancy_から扉の判定の引数を作る() {
        let v = r#"{"uid":"u1","kind":"slack-user","class":"U_ME","purpose":"use","visibleAt":"2027-01-02T05:05:59Z"}"#;
        let r = reading_from(
            &n(),
            &ann(&[(n().occupancy().as_str(), v)]),
            Some(DATE),
            Awake(7),
        )
        .unwrap();
        let h = r.holder.clone().unwrap();
        assert_eq!(h.visible_at - r.cluster_now, Millis::minutes(60));
        let d = gate::decide(&Inputs {
            now: Awake(8),
            last_wake: None,
            last_reading: Some(r),
            last_read_failed: false,
            human: &crate::gate::Human {
                kinds: vec!["slack-user".into()],
                purposes: vec!["use".into()],
                classes: vec!["U_ME".into()],
            },
            recovery: None,
        });
        assert!(d.open);
    }

    /// 資源の係が書く形。ASCII でない文字は \\uXXXX で来る。
    #[test]
    fn 機械の係が書いた写しを読めるか() {
        let v = r#"{"uid":"3f2a9c00-0000-4000-8000-000000000001","kind":"workflow","class":"\u4eba","purpose":"nightly","visibleAt":"2027-01-02T05:10:00Z"}"#;
        let r = reading_from(
            &n(),
            &ann(&[(n().occupancy().as_str(), v)]),
            Some(DATE),
            Awake(7),
        )
        .unwrap();
        let h = r.holder.unwrap();
        assert_eq!(h.class, "人");
        assert_eq!(h.kind, "workflow");
    }

    #[test]
    fn 注記_occupancy_が無ければ占有なし() {
        let r = reading_from(&n(), &ann(&[]), Some(DATE), Awake(7)).unwrap();
        assert_eq!(r.holder, None);
    }

    #[test]
    fn 読めない記録は読み取りの失敗にする() {
        assert_eq!(
            reading_from(&n(), &ann(&[]), None, Awake(7)),
            Err(LeaseError::Date)
        );
        let bad = ann(&[(n().occupancy().as_str(), r#"{"uid":"u1"}"#)]);
        assert!(matches!(
            reading_from(&n(), &bad, Some(DATE), Awake(7)),
            Err(LeaseError::Occupancy(_))
        ));
        let unknown = ann(&[(
            n().occupancy().as_str(),
            r#"{"uid":"u","kind":"k","class":"c","purpose":"p","visibleAt":"2027-01-02T05:05:59Z","extra":1}"#,
        )]);
        assert!(reading_from(&n(), &unknown, Some(DATE), Awake(7)).is_err());
    }

    #[test]
    fn 判定のたびに書く注記() {
        let d = Decision {
            open: false,
            state: gate::State::NoOccupancy,
            close_at: None,
            open_for: None,
        };
        let t = timefmt::parse_http_date(DATE).unwrap();
        let mut lease = json!({"metadata":{"name":"machine","resourceVersion":"9",
            "annotations":{(n().recovery()):"old","other":"keep"}},"spec":{"holderIdentity":"x"}});
        apply_changes(
            &mut lease,
            &annotation_changes(&n(), &d, Awake(42), t, None, None),
        );
        let a = &lease["metadata"]["annotations"];
        assert_eq!(a[&n().gate()], "closed - 42");
        assert_eq!(a[&n().agent_seen()], "2027-01-02T04:05:59Z");
        assert!(
            a.get(n().recovery()).is_none(),
            "復旧中でなければ注記を消す"
        );
        assert!(
            a.get(n().last_shutdown()).is_none(),
            "前回の終わり方は、読んだときだけ書く"
        );
        assert_eq!(a["other"], "keep", "ほかの注記は残す");
        assert_eq!(
            lease["metadata"]["resourceVersion"], "9",
            "読んだ版のまま送る"
        );
        assert_eq!(lease["spec"]["holderIdentity"], "x");

        let r = RecoveryRecord::enter("電源断の後の手当て", Tick(0), BootId(1))
            .unwrap()
            .advance(Tick(600_000), BootId(1));
        let mut lease = json!({"metadata":{}});
        let c = annotation_changes(
            &n(),
            &d,
            Awake(42),
            t,
            Some((&r, "MACHINE\\me")),
            Some("unexpected"),
        );
        apply_changes(&mut lease, &c);
        let a = &lease["metadata"]["annotations"];
        let copy: RecoveryCopy =
            serde_json::from_str(a[&n().recovery()].as_str().unwrap()).unwrap();
        assert_eq!(copy.used_seconds, 600);
        assert_eq!(copy.limit_seconds, 7200);
        assert_eq!(copy.reason, "電源断の後の手当て");
        assert_eq!(copy.user, "MACHINE\\me");
        assert_eq!(a[&n().last_shutdown()], "unexpected");
        assert!(
            a[&n().recovery()].as_str().unwrap().is_ascii(),
            "注記の値は ASCII"
        );
        assert_eq!(ascii_json("\"𠮷\""), "\"\\ud842\\udfb7\"");
    }
}
