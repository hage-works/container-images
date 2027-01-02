//! 機械の手元のファイル（--dir の置き場所。管理者と SYSTEM だけが書き換えられる場所にする）。
//!
//! - 設定（occupancy-gate.json）：クラスタへの接続（server・serverName・ca・token）、注記の接頭辞、Lease、人のクラス、案内の文。
//! - 状態（occupancy-gate.state.json）：見張りのタスクが読む周回の数・段階・pid・終わり方。
//! - 復旧の記録（occupancy-gate.recovery.json）：クラスタに届かなくても、再起動しても復旧を続けるため。
//! - 前回の起動の番号（state の lastBoot）：前回の終わり方を読むため。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cluster::{AgentConfig, LeaseRef};
use crate::gate::Human;
use crate::recovery::{BootId, RecoveryRecord};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(flatten)]
    pub cluster: AgentConfig,
    /// 人として使ってよい占有者。書かなければ、人の占有は無い（扉は開かない）。
    #[serde(default)]
    pub human: Human,
    /// 注記の名前の接頭辞（例 `example.invalid/`）。
    pub annotation_prefix: String,
    /// 読み書きする Lease。
    pub lease: LeaseRef,
    /// 案内の窓と画面の隅の文。書かなければ、機械の名前も合図も含まない既定の文。
    #[serde(default)]
    pub texts: Texts,
    /// 頼まれた 1 回だけ窓・フック・電源・時計を確かめるときの設定（`--check-poll`。src/check.rs）。
    /// 書かなければ `--check-poll` は何もしない。
    #[serde(default)]
    pub check: Option<CheckSettings>,
}

/// 確かめの設定。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CheckSettings {
    /// 頼みを読み、持ち主を確かめる本物の Lease（読むだけ。鍵はこの Lease の get を持つ）。
    pub real_lease: LeaseRef,
    /// 実行ファイルを取るイメージ（例 `ghcr.io/<owner>/occupancy-gate`）。頼まれた版と違うとき、入れ替えの手順に渡す。
    pub image: String,
}

/// 案内の文。`{class}`・`{purpose}`・`{minutes}`・`{reason}` は、その値に置き換える。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Texts {
    /// 機械が使っている間（`{class}`・`{purpose}`）。
    pub machine: String,
    /// クラスタに届かない間。
    pub unreadable: String,
    /// 占有が無い間・人でない占有者の間。
    pub closed: String,
    /// 期限が近いとき（`{minutes}`）。
    pub closing: String,
    /// 復旧中（`{reason}`・`{minutes}`）。
    pub recovery: String,
}

impl Default for Texts {
    fn default() -> Self {
        Texts {
            machine: "この機械は {class}（{purpose}）が使っています。".into(),
            unreadable: "クラスタに届かないので、この機械は使えません。\n\n直接の手当てが要るときは、下に理由を書いて「復旧に入る」を押してください。".into(),
            closed: "この機械は占有してから使ってください。\n\n直接の手当てが要るときは、下に理由を書いて「復旧に入る」を押してください。".into(),
            closing: "あと {minutes} 分で閉じます。".into(),
            recovery: "復旧中：{reason}\n上限まで残り {minutes} 分".into(),
        }
    }
}

/// `{名前}` を値に置き換える。
pub fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut s = template.to_string();
    for (k, v) in values {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentState {
    pub round: u64,
    pub stage: String,
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_boot: Option<BootId>,
}

pub struct Paths {
    pub dir: PathBuf,
}

impl Paths {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Paths { dir: dir.into() }
    }
    pub fn config(&self) -> PathBuf {
        self.dir.join("occupancy-gate.json")
    }
    pub fn state(&self) -> PathBuf {
        self.dir.join("occupancy-gate.state.json")
    }
    pub fn recovery(&self) -> PathBuf {
        self.dir.join("occupancy-gate.recovery.json")
    }
    pub fn log(&self) -> PathBuf {
        self.dir.join("occupancy-gate.log")
    }
}

pub fn read_json<T: for<'de> Deserialize<'de>>(p: &Path) -> Option<T> {
    let bytes = std::fs::read(p).ok()?;
    // PowerShell が書いた BOM つきの UTF-8 も読む
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    serde_json::from_slice(bytes).ok()
}

/// 途中で電源が落ちても半端なファイルを残さないよう、隣に書いてから置き換える。
pub fn write_json<T: Serialize>(p: &Path, v: &T) -> std::io::Result<()> {
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(v).map_err(std::io::Error::other)?)?;
    std::fs::rename(&tmp, p)
}

pub fn save_recovery(paths: &Paths, r: Option<&RecoveryRecord>) -> std::io::Result<()> {
    match r {
        Some(r) => write_json(&paths.recovery(), r),
        None => match std::fs::remove_file(paths.recovery()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::Tick;

    const BASE: &str = r#""server":"https://192.0.2.1:8443","serverName":"k8s-api.example.invalid","ca":"c","token":"t","annotationPrefix":"example.invalid/","lease":{"namespace":"ns","name":"machine"}"#;

    #[test]
    fn 設定に使う側の名前を渡せるか() {
        let s: Settings = serde_json::from_str(&format!(
            r#"{{{BASE},"human":{{"kinds":["slack-user"],"purposes":["use"],"classes":["U_ME"]}}}}"#
        ))
        .unwrap();
        assert_eq!(s.human.classes, vec!["U_ME"]);
        assert_eq!(
            s.lease.path(),
            "/apis/coordination.k8s.io/v1/namespaces/ns/leases/machine"
        );
        assert_eq!(s.annotation_prefix, "example.invalid/");
        assert_eq!(s.texts, Texts::default());
        let none: Settings = serde_json::from_str(&format!("{{{BASE}}}")).unwrap();
        assert!(
            none.human.classes.is_empty(),
            "人のクラスを書かなければ、人が使う占有は無い（扉は開かない）"
        );
    }

    #[test]
    fn 接頭辞と_lease_の無い設定は読まないか() {
        assert!(
            serde_json::from_str::<Settings>(
                r#"{"server":"s","serverName":"n","ca":"c","token":"t"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn 案内の文を設定で変えられるか() {
        let s: Settings = serde_json::from_str(&format!(
            r#"{{{BASE},"texts":{{"closing":"残り {{minutes}} 分"}}}}"#
        ))
        .unwrap();
        assert_eq!(fill(&s.texts.closing, &[("minutes", "3")]), "残り 3 分");
        assert_eq!(
            s.texts.closed,
            Texts::default().closed,
            "書かなかった文は既定のまま"
        );
        assert!(
            serde_json::from_str::<Settings>(&format!(r#"{{{BASE},"texts":{{"typo":"x"}}}}"#))
                .is_err()
        );
    }

    #[test]
    fn 復旧の記録は再起動をまたいで残る() {
        let dir = std::env::temp_dir().join(format!("occupancy-gate-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = Paths::new(&dir);
        let r = RecoveryRecord::enter("理由", Tick(5), BootId(9)).unwrap();
        save_recovery(&paths, Some(&r)).unwrap();
        assert_eq!(read_json::<RecoveryRecord>(&paths.recovery()), Some(r));
        save_recovery(&paths, None).unwrap();
        save_recovery(&paths, None).unwrap();
        assert!(read_json::<RecoveryRecord>(&paths.recovery()).is_none());
        std::fs::write(
            paths.state(),
            b"\xEF\xBB\xBF{\"round\":3,\"stage\":\"x\",\"pid\":1}",
        )
        .unwrap();
        assert_eq!(read_json::<AgentState>(&paths.state()).unwrap().round, 3);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
