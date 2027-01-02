//! 窓・キーボードフック・電源・時計を、本物の機械の上で、頼まれた 1 回だけ、期限つきで確かめるときの判断。
//!
//! 流れ（`--check-poll` を 1 分おきに動かすタスクが、1 回ごとに 1 度だけ読む）：
//! 1. 本物の Lease の注記 `<接頭辞>agent-check-request` に頼みがあるか読む。無ければ何もせずに終わる（窓もフックも出さない）。
//! 2. 自分の Lease の注記 `<接頭辞>agent-check-answer` に、同じ頼みへの答えがあれば終わる。
//!    始める前に必ず「started」を書くので、途中で落ちても、同じ頼みで二度と始めない（起動し直さない）。
//! 3. 始める条件（[`admit`]）を全部満たしたときだけ、窓とフックを出し、電源の要求を持つ。眠らせる処理は呼ばない。
//! 4. 続ける条件（[`keep_going`]）が 1 つでも崩れたら、その場で窓とフックを外し、電源の要求を外して、答えを書いて終わる。
//!
//! ここは時刻と記録だけを引数に取り、OS にもクラスタにも触らない。

use serde_json::Value;

use crate::clock::{ClusterTime, Millis};
use crate::timefmt;

/// 頼みの期限は、読んだ時刻からこの長さより先にできない（長い確かめを頼めない）。
pub const MAX_AHEAD: Millis = Millis::seconds(600);
/// 頼みの期限まで、これより短ければ始めない（窓を出している途中で期限が来ないように）。
pub const MIN_AHEAD: Millis = Millis::seconds(60);
/// 窓とフックを出しておく長さ（期限がこれより近ければ、期限まで）。
pub const SHOW_FOR: Millis = Millis::seconds(20);
/// キーボード・マウスの操作がこの長さ無いときだけ始める（人が画面の前にいない）。
pub const IDLE_BEFORE_MS: u32 = 600_000;

/// 確かめの頼み（本物の Lease の注記 `agent-check-request`：「<ID> <本物の Lease の持ち主>,<期限の RFC 3339>,<版の digest>」）。
/// 形は lease-lock の request（「<ID> <やり方>」。やり方に空白を含まない）に合わせる。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    /// 確かめの間、本物の Lease を持っているはずの持ち主（holderIdentity）。
    pub holder: String,
    pub deadline: ClusterTime,
    /// 確かめに使う実行ファイルの版（GHCR の manifest の digest）。
    pub digest: String,
}

fn ascii_word(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'))
}

/// 頼みを読む。形が違えば理由を返す（頼みとして扱わない）。
pub fn parse_request(v: &str) -> Result<Request, &'static str> {
    let Some((id, mode)) = v.split_once(' ') else {
        return Err("「<ID> <やり方>」の形でない");
    };
    let parts: Vec<&str> = mode.split(',').collect();
    let [holder, deadline, digest] = parts[..] else {
        return Err("やり方が「<持ち主>,<期限>,<digest>」の形でない");
    };
    if !ascii_word(id, 63) {
        return Err("ID の形が違う");
    }
    if !ascii_word(holder, 128) || holder.contains(',') {
        return Err("持ち主の形が違う");
    }
    let deadline = timefmt::parse_rfc3339(deadline).ok_or("期限が RFC 3339 でない")?;
    let hex = digest
        .strip_prefix("sha256:")
        .ok_or("digest が sha256: で始まらない")?;
    if hex.len() != 64
        || !hex
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err("digest が 64 桁の小文字の 16 進でない");
    }
    Ok(Request {
        id: id.into(),
        holder: holder.into(),
        deadline,
        digest: digest.into(),
    })
}

/// 本物の Lease の持ち主と、その期限（renewTime + leaseDurationSeconds）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RealLease {
    pub holder: Option<String>,
    pub expires: Option<ClusterTime>,
}

/// 読んだ Lease の spec から持ち主と期限を取る。
pub fn real_lease_of(lease: &Value) -> RealLease {
    let spec = &lease["spec"];
    let holder = spec["holderIdentity"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(String::from);
    let renew = spec["renewTime"].as_str().and_then(timefmt::parse_rfc3339);
    let dur = spec["leaseDurationSeconds"].as_i64();
    let expires = match (renew, dur) {
        (Some(r), Some(d)) => Some(r + Millis::seconds(d)),
        _ => None,
    };
    RealLease { holder, expires }
}

impl RealLease {
    /// 今、この持ち主が本物の Lease を持っているか（期限が読めなければ持っていないとみなす）。
    pub fn held_by(&self, holder: &str, now: ClusterTime) -> bool {
        self.holder.as_deref() == Some(holder) && self.expires.is_some_and(|e| now < e)
    }
}

/// 答えの語。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Word {
    /// 始めた（これを書いてから窓を出す）。
    Started,
    /// 終わった。確かめが全部通った。
    Passed,
    /// 終わった。確かめのどれかが通らなかった。
    Failed,
    /// 始める条件を満たさないので始めなかった。
    Refused,
    /// 途中で止めた（期限・持ち主が変わった・人が来た）。
    Stopped,
    /// 頼まれた版と違うので、入れ替えを頼んだ（入れ替えた次の回に始める）。
    Update,
}

impl Word {
    pub fn as_str(self) -> &'static str {
        match self {
            Word::Started => "started",
            Word::Passed => "passed",
            Word::Failed => "failed",
            Word::Refused => "refused",
            Word::Stopped => "stopped",
            Word::Update => "update",
        }
    }
    fn parse(s: &str) -> Option<Word> {
        Some(match s {
            "started" => Word::Started,
            "passed" => Word::Passed,
            "failed" => Word::Failed,
            "refused" => Word::Refused,
            "stopped" => Word::Stopped,
            "update" => Word::Update,
            _ => return None,
        })
    }
}

/// 自分の Lease の注記 `agent-check-answer`：「<ID> <語> <詳しく（ASCII の語、空白で区切る）>」。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub id: String,
    pub word: Word,
    pub detail: String,
}

impl Answer {
    pub fn new(id: &str, word: Word, detail: &str) -> Self {
        // 注記は ASCII の印字できる文字だけ、256 文字まで（常駐が直しの対象にしない形）
        let detail: String = detail
            .chars()
            .map(|c| if (' '..='~').contains(&c) { c } else { '?' })
            .collect();
        let mut v = Answer {
            id: id.into(),
            word,
            detail,
        };
        let room = 256usize.saturating_sub(v.id.len() + v.word.as_str().len() + 2);
        v.detail.truncate(room);
        v
    }
    pub fn annotation(&self) -> String {
        let mut s = format!("{} {}", self.id, self.word.as_str());
        if !self.detail.is_empty() {
            s.push(' ');
            s.push_str(&self.detail);
        }
        s
    }
    pub fn parse(v: &str) -> Option<Answer> {
        let mut it = v.splitn(3, ' ');
        let id = it.next()?;
        let word = Word::parse(it.next()?)?;
        let detail = it.next().unwrap_or("");
        Some(Answer {
            id: id.into(),
            word,
            detail: detail.into(),
        })
    }
}

/// 始めるかどうかの判断に使う事実。
#[derive(Clone, Debug)]
pub struct Facts<'a> {
    /// 読んだときのクラスタの時刻。
    pub now: ClusterTime,
    /// 本物の Lease の注記の頼み（無ければ None。形が違えば Err）。
    pub request: Option<Result<&'a Request, &'static str>>,
    /// 自分の Lease の注記の答え。
    pub answer: Option<&'a Answer>,
    pub real: &'a RealLease,
    /// キーボード・マウスの最後の操作からのミリ秒。
    pub idle_ms: u32,
    /// 少し待つ間に、コントローラーの入力が変わったか。
    pub pads_changed: bool,
    /// 動いている実行ファイルの版が、頼まれた版と同じか（分からなければ false）。
    pub same_version: bool,
}

/// 判断の結果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Admit {
    /// 頼みが無い。何もしない。
    NoRequest,
    /// 同じ頼みに、もう答えてある（途中で落ちた回も含む）。何もしない。
    Handled,
    /// 始めない。答えに書く理由。
    Refuse(&'static str),
    /// 頼まれた版に入れ替えてから始める。
    Update,
    /// 始める。窓とフックはこのクラスタの時刻まで。
    Run { until: ClusterTime },
}

/// 始めるかを決める。条件を全部満たしたときだけ `Run`。
pub fn admit(f: &Facts) -> Admit {
    let req = match f.request {
        None => return Admit::NoRequest,
        Some(Err(why)) => return Admit::Refuse(why),
        Some(Ok(r)) => r,
    };
    // 同じ頼みへの答えがあれば、どの語でも二度と始めない（started のまま残っていれば、途中で落ちた回）
    // ただし入れ替えを頼んだ回だけは、入れ替えた後に始める
    if let Some(a) = f.answer
        && a.id == req.id
        && a.word != Word::Update
    {
        return Admit::Handled;
    }
    let ahead = req.deadline - f.now;
    if ahead > MAX_AHEAD {
        return Admit::Refuse("期限が遠すぎる（10 分まで）");
    }
    if ahead < MIN_AHEAD {
        return Admit::Refuse("期限まで 60 秒より短い");
    }
    if !f.real.held_by(&req.holder, f.now) {
        return Admit::Refuse("本物の Lease を、頼みの持ち主が持っていない");
    }
    if f.idle_ms < IDLE_BEFORE_MS {
        return Admit::Refuse("10 分のうちにキーボードかマウスの操作があった");
    }
    if f.pads_changed {
        return Admit::Refuse("コントローラーの入力があった");
    }
    if !f.same_version {
        return Admit::Update;
    }
    let until = std::cmp::min(req.deadline, f.now + SHOW_FOR);
    Admit::Run { until }
}

/// 止めた理由。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// 窓を出しておく長さが終わった（ふつうの終わり）。
    Done,
    /// 頼みの期限が来た。
    Deadline,
    /// 本物の Lease の持ち主が変わったか、読めなくなった。
    Holder,
    /// 人の操作があった（キーかマウスかコントローラー）。
    Person,
}

impl Stop {
    pub fn as_str(self) -> &'static str {
        match self {
            Stop::Done => "done",
            Stop::Deadline => "deadline",
            Stop::Holder => "holder-changed",
            Stop::Person => "person",
        }
    }
}

/// 窓とフックを出している間、続けるかを決める。止めるなら理由を返す。
/// `until` は [`admit`] の `Run` の値、`deadline` は頼みの期限。時刻はクラスタの時刻を、進まない時計で進めたもの。
pub fn keep_going(
    now: ClusterTime,
    until: ClusterTime,
    deadline: ClusterTime,
    holder_ok: bool,
    person: bool,
) -> Option<Stop> {
    if person {
        return Some(Stop::Person);
    }
    if !holder_ok {
        return Some(Stop::Holder);
    }
    if now >= deadline {
        return Some(Stop::Deadline);
    }
    if now >= until {
        return Some(Stop::Done);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const D: &str = "sha256:95107a3d706565f3a2bf80675af1191e92a27c8da548ded49f96c77cb0a13729";

    fn t(s: &str) -> ClusterTime {
        timefmt::parse_rfc3339(s).unwrap()
    }

    fn req() -> Request {
        parse_request(&format!("c1 agent-check/c1,2027-01-02T10:05:00Z,{D}")).unwrap()
    }

    fn real(holder: &str, renew: &str, secs: i64) -> RealLease {
        real_lease_of(
            &json!({"spec": {"holderIdentity": holder, "renewTime": renew, "leaseDurationSeconds": secs}}),
        )
    }

    fn facts<'a>(r: &'a Request, l: &'a RealLease) -> Facts<'a> {
        Facts {
            now: t("2027-01-02T10:00:00Z"),
            request: Some(Ok(r)),
            answer: None,
            real: l,
            idle_ms: IDLE_BEFORE_MS,
            pads_changed: false,
            same_version: true,
        }
    }

    #[test]
    fn 頼みを読む() {
        let r = req();
        assert_eq!(r.id, "c1");
        assert_eq!(r.holder, "agent-check/c1");
        assert_eq!(r.deadline, t("2027-01-02T10:05:00Z"));
        assert_eq!(r.digest, D);
        assert_eq!(
            parse_request("c1 h,2027-01-02T10:05:00Z"),
            Err("やり方が「<持ち主>,<期限>,<digest>」の形でない")
        );
        assert_eq!(parse_request("c1"), Err("「<ID> <やり方>」の形でない"));
        assert!(parse_request(&format!("c1 h,not-a-time,{D}")).is_err());
        assert!(parse_request("c1 h,2027-01-02T10:05:00Z,sha256:ABC").is_err());
        let upper = D.to_uppercase().replace("SHA256", "sha256");
        assert!(parse_request(&format!("c1 h,2027-01-02T10:05:00Z,{upper}")).is_err());
        assert!(parse_request(&format!("い h,2027-01-02T10:05:00Z,{D}")).is_err());
        // 空白で区切った古い形は受けない
        assert!(parse_request(&format!("c1 h 2027-01-02T10:05:00Z {D}")).is_err());
    }

    #[test]
    fn 条件を全部満たせば始め_窓は20秒まで() {
        let r = req();
        let l = real("agent-check/c1", "2027-01-02T09:59:00Z", 900);
        assert_eq!(
            admit(&facts(&r, &l)),
            Admit::Run {
                until: t("2027-01-02T10:00:20Z")
            }
        );
    }

    #[test]
    fn 頼みが無ければ何もしない() {
        let r = req();
        let l = RealLease::default();
        let mut f = facts(&r, &l);
        f.request = None;
        assert_eq!(admit(&f), Admit::NoRequest);
    }

    #[test]
    fn 同じ頼みに答えてあれば二度と始めない_途中で落ちた回も() {
        let r = req();
        let l = real("agent-check/c1", "2027-01-02T09:59:00Z", 900);
        for w in [
            Word::Started,
            Word::Passed,
            Word::Failed,
            Word::Refused,
            Word::Stopped,
        ] {
            let a = Answer::new("c1", w, "");
            let mut f = facts(&r, &l);
            f.answer = Some(&a);
            assert_eq!(admit(&f), Admit::Handled, "{w:?}");
        }
        // 別の頼みへの答えなら始める
        let a = Answer::new("c0", Word::Started, "");
        let mut f = facts(&r, &l);
        f.answer = Some(&a);
        assert!(matches!(admit(&f), Admit::Run { .. }));
        // 入れ替えを頼んだ回の後は始める
        let a = Answer::new("c1", Word::Update, "");
        let mut f = facts(&r, &l);
        f.answer = Some(&a);
        assert!(matches!(admit(&f), Admit::Run { .. }));
    }

    #[test]
    fn 本物の_lease_を頼みの持ち主が持っていなければ始めない() {
        let r = req();
        for l in [
            real("nightly", "2027-01-02T09:59:00Z", 900),
            real("agent-check/c1", "2027-01-02T09:40:00Z", 900), // 期限切れ
            real("", "2027-01-02T09:59:00Z", 900),
            RealLease::default(),
        ] {
            assert_eq!(
                admit(&facts(&r, &l)),
                Admit::Refuse("本物の Lease を、頼みの持ち主が持っていない"),
                "{l:?}"
            );
        }
    }

    #[test]
    fn 人が画面の前にいれば始めない() {
        let r = req();
        let l = real("agent-check/c1", "2027-01-02T09:59:00Z", 900);
        let mut f = facts(&r, &l);
        f.idle_ms = IDLE_BEFORE_MS - 1;
        assert_eq!(
            admit(&f),
            Admit::Refuse("10 分のうちにキーボードかマウスの操作があった")
        );
        let mut f = facts(&r, &l);
        f.pads_changed = true;
        assert_eq!(admit(&f), Admit::Refuse("コントローラーの入力があった"));
    }

    #[test]
    fn 期限が遠すぎるか近すぎれば始めない() {
        let l = real("agent-check/c1", "2027-01-02T09:59:00Z", 900);
        let far = parse_request(&format!("c1 agent-check/c1,2027-01-02T10:10:01Z,{D}")).unwrap();
        assert_eq!(
            admit(&facts(&far, &l)),
            Admit::Refuse("期限が遠すぎる（10 分まで）")
        );
        let near = parse_request(&format!("c1 agent-check/c1,2027-01-02T10:00:59Z,{D}")).unwrap();
        assert_eq!(
            admit(&facts(&near, &l)),
            Admit::Refuse("期限まで 60 秒より短い")
        );
        let past = parse_request(&format!("c1 agent-check/c1,2027-01-02T09:00:00Z,{D}")).unwrap();
        assert_eq!(
            admit(&facts(&past, &l)),
            Admit::Refuse("期限まで 60 秒より短い")
        );
    }

    #[test]
    fn 形の違う頼みは始めずに理由を書く() {
        let r = req();
        let l = RealLease::default();
        let mut f = facts(&r, &l);
        f.request = Some(Err("「<ID> <やり方>」の形でない"));
        assert_eq!(admit(&f), Admit::Refuse("「<ID> <やり方>」の形でない"));
    }

    #[test]
    fn 版が違えば入れ替えを頼む_ほかの条件を満たしてから() {
        let r = req();
        let l = real("agent-check/c1", "2027-01-02T09:59:00Z", 900);
        let mut f = facts(&r, &l);
        f.same_version = false;
        assert_eq!(admit(&f), Admit::Update);
        f.idle_ms = 0;
        assert!(matches!(admit(&f), Admit::Refuse(_)));
    }

    #[test]
    fn 続ける条件が崩れたら止める() {
        let until = t("2027-01-02T10:00:20Z");
        let dl = t("2027-01-02T10:05:00Z");
        let now = t("2027-01-02T10:00:10Z");
        assert_eq!(keep_going(now, until, dl, true, false), None);
        assert_eq!(keep_going(now, until, dl, true, true), Some(Stop::Person));
        assert_eq!(keep_going(now, until, dl, false, false), Some(Stop::Holder));
        assert_eq!(keep_going(until, until, dl, true, false), Some(Stop::Done));
        assert_eq!(
            keep_going(dl, dl + Millis::seconds(1), dl, true, false),
            Some(Stop::Deadline)
        );
    }

    #[test]
    fn 答えは_ascii_で256文字まで() {
        let a = Answer::new("c1", Word::Failed, &format!("窓 {}", "x".repeat(400)));
        let v = a.annotation();
        assert!(v.len() <= 256);
        assert!(v.chars().all(|c| (' '..='~').contains(&c)));
        assert!(v.starts_with("c1 failed ? "));
        assert_eq!(Answer::parse("c1 started").unwrap().word, Word::Started);
        assert_eq!(
            Answer::parse("c1 passed windows=ok").unwrap().detail,
            "windows=ok"
        );
        assert_eq!(Answer::parse("c1 nonsense"), None);
    }
}
