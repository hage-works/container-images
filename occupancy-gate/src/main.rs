//! 常駐の本体。スケジュールのタスクが、ログオンしたユーザーのセッションで動かす。
//!
//! 1 秒おきに扉を判定し、30 秒おき（と、復帰した直後・書き込みが断られた直後）に Lease を読んで注記を書く。
//! 判定はどれも OS に触らない関数（gate・duties・recovery）で、ここは値を集めて渡し、結果を OS とクラスタに返すだけ。
//!
//! 使い方：`occupancy-gate.exe [--dir C:\ProgramData\occupancy-gate] [--once | --notice-test <秒>]`。
//! - `--once`：1 回だけ読んで判定と、機械の上で集めた値（起動の番号・前回の終わり方・ディスプレイ・入力）を表示する。何も書かず、眠らせない。
//! - `--notice-test <秒>`：案内の窓とフックを <秒> だけ出して外し、全部のディスプレイを覆ったかとフックを入れた回数を表示する。
//!   クラスタには触らない（ほかの常駐と並べて、機械の上で窓とフックを確かめるため）。
//! - `--check-poll`：確かめの頼み（src/check.rs）を 1 度だけ読み、頼みが無ければ何もせずに終わる。頼みがあり、始める条件を
//!   全部満たしたときだけ、窓とフックを期限つきで出し、電源の要求を持ち、時計を確かめて、答えを自分の Lease に書いて終わる。
//!   眠らせる処理は呼ばない。終了コードは、0：終わった（何もしなかった回を含む）、3：頼まれた版に入れ替えてほしい（標準出力に
//!   「update <digest>」）、2：読めない・書けない。
//! - `--check-local <秒>`：クラスタに触らず、確かめの窓・フック・電源・時計の部分だけを <秒> 流して表示する（実行機の確かめ用）。
//! - `--check-local <秒> --press-key-after <秒>`：同じく流し、途中でキーを 1 回送って、人の操作として外れるかを確かめる
//!   （stop=person で終わり、窓とフックが外れれば成功）。

// 窓を持たない作り（GUI のサブシステム）にする。1 分おきのタスクから動かしても、黒い窓が出ない。
// 端末から流したときは、親の端末につないで表示する（src/win/console.rs）。
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("occupancy-gate は Windows で動かす。判定の単体テストは cargo test で流れる");
    std::process::ExitCode::from(2)
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    occupancy_gate::win::console::attach_parent();
    let mut dir = std::path::PathBuf::from(r"C:\ProgramData\occupancy-gate");
    let mut once = false;
    let mut notice_test: Option<u64> = None;
    let mut check_poll = false;
    let mut check_local: Option<u64> = None;
    let mut press_key_after: Option<u64> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--once" => once = true,
            "--notice-test" => match args.next().and_then(|v| v.parse().ok()) {
                Some(secs) => notice_test = Some(secs),
                None => return std::process::ExitCode::from(2),
            },
            "--check-poll" => check_poll = true,
            "--check-local" => match args.next().and_then(|v| v.parse().ok()) {
                Some(secs) => check_local = Some(secs),
                None => return std::process::ExitCode::from(2),
            },
            "--press-key-after" => match args.next().and_then(|v| v.parse().ok()) {
                Some(secs) => press_key_after = Some(secs),
                None => return std::process::ExitCode::from(2),
            },
            "--dir" => match args.next() {
                Some(d) => dir = d.into(),
                None => return std::process::ExitCode::from(2),
            },
            _ => {
                eprintln!("知らない引数：{a}");
                return std::process::ExitCode::from(2);
            }
        }
    }
    if let Some(secs) = notice_test {
        return agent::notice_test(secs);
    }
    if let Some(secs) = check_local {
        return checker::local(secs, press_key_after);
    }
    if press_key_after.is_some() {
        eprintln!("--press-key-after は --check-local と一緒に使う");
        return std::process::ExitCode::from(2);
    }
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("始められない：{e}");
            return std::process::ExitCode::from(2);
        }
    };
    if check_poll {
        return match rt.block_on(checker::poll(dir)) {
            Ok(code) => std::process::ExitCode::from(code),
            Err(e) => {
                eprintln!("確かめを読めない・書けない：{e}");
                std::process::ExitCode::from(2)
            }
        };
    }
    match rt.block_on(agent::run(dir, once)) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("終わる：{e}");
            std::process::ExitCode::from(2)
        }
    }
}

#[cfg(windows)]
mod agent {
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::Duration;

    use occupancy_gate::clock::{Awake, Millis};
    use occupancy_gate::cluster::{Cluster, Fetched, WriteError};
    use occupancy_gate::duties::{self, SleepAnswer};
    use occupancy_gate::gate::{self, Decision, Inputs, Reading, State};
    use occupancy_gate::lease::{self, Names};
    use occupancy_gate::local::{self, AgentState, Paths, Settings, Texts, fill};
    use occupancy_gate::recovery::{BootId, RecoveryRecord};
    use occupancy_gate::timefmt;
    use occupancy_gate::win::{eventlog, input, notice, power, suspend, time};

    const READ_EVERY: Millis = Millis(30_000);
    /// 眠っている間も進む時計と進まない時計の差が、1 回の周回でこれより増えたら、眠っていたとみなす。
    const WAKE_GAP: u64 = 5_000;
    /// 人の操作があったとみなす間隔。
    const USED_WITHIN_MS: u32 = 60_000;

    struct Log(PathBuf);

    impl Log {
        fn line(&self, msg: &str) {
            let now = timefmt::rfc3339(occupancy_gate::clock::ClusterTime(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
            ));
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.0)
            {
                let _ = writeln!(f, "{now} {msg}");
            }
        }
    }

    fn notice_text(texts: &Texts, d: &Decision, reading: Option<&Reading>) -> String {
        let holder = reading.and_then(|r| r.holder.as_ref());
        match (d.state, holder) {
            (State::Machine, Some(h)) => fill(
                &texts.machine,
                &[("class", h.class.as_str()), ("purpose", h.purpose.as_str())],
            ),
            (State::Unreadable, _) => texts.unreadable.clone(),
            _ => texts.closed.clone(),
        }
    }

    /// 扉を開けている間の、画面の隅の知らせ。分が変わるたびに書き換わる。
    fn corner_text(
        texts: &Texts,
        d: &Decision,
        now: Awake,
        recovery: Option<&RecoveryRecord>,
    ) -> Option<String> {
        if d.state == State::Recovery {
            let r = recovery?;
            let minutes = (r.remaining().0 / 60_000).to_string();
            return Some(fill(
                &texts.recovery,
                &[("reason", r.reason.as_str()), ("minutes", minutes.as_str())],
            ));
        }
        let left = d.close_at?.0.saturating_sub(now.0) / 60_000;
        // 期限の 10 分前と 1 分前から知らせる
        (left < 10).then(|| {
            fill(
                &texts.closing,
                &[("minutes", (left + 1).to_string().as_str())],
            )
        })
    }

    /// 案内の窓とフックだけを、クラスタに触らずに確かめる。
    pub fn notice_test(secs: u64) -> std::process::ExitCode {
        let ui = notice::Notice::start(
            "occupancy-gate の確かめ（--notice-test）。この案内は数秒で消えます。",
        );
        std::thread::sleep(Duration::from_secs(2));
        let monitors = occupancy_gate::win::display::monitors();
        let covered = occupancy_gate::win::display::covers_all(std::process::id());
        std::thread::sleep(Duration::from_secs(secs.saturating_sub(2)));
        ui.send(notice::Command::Open {
            corner: None,
            leave: false,
        });
        std::thread::sleep(Duration::from_millis(500));
        println!(
            "ディスプレイ：{monitors:?}\n全部を覆った：{covered}\nフックを入れた回数：{}",
            notice::Notice::hook_installs()
        );
        drop(ui);
        if covered {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::from(1)
        }
    }

    pub async fn run(dir: PathBuf, once: bool) -> Result<(), String> {
        let paths = Paths::new(dir);
        let log = Log(paths.log());
        let settings: Settings = local::read_json(&paths.config())
            .ok_or("設定のファイルが読めない（occupancy-gate.json）")?;
        let names = Names::new(&settings.annotation_prefix);
        let texts = settings.texts.clone();
        let cluster = Cluster::new(&settings.cluster, settings.lease.clone()).await?;

        // 前回の終わり方と起動の番号
        let mut state: AgentState = local::read_json(&paths.state()).unwrap_or_default();
        if let Some(e) = state.ended.take() {
            log.line(&format!("前の常駐の終わり方：{e}"));
        } else if state.round > 0 {
            log.line("前の常駐は終わりの記録を残していない（外から止められたか強制終了）");
        }
        let boot = eventlog::boot_id().unwrap_or(BootId(0));
        let mut last_shutdown: Option<String> = match state.last_boot {
            Some(prev) if prev != boot => {
                let ids = eventlog::unexpected_shutdown_since(prev);
                Some(if ids.is_empty() {
                    "clean".into()
                } else {
                    format!(
                        "unexpected {}",
                        ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
                    )
                })
            }
            _ => None,
        };
        state.last_boot = Some(boot);
        state.pid = std::process::id();

        let mut recovery: Option<RecoveryRecord> = local::read_json(&paths.recovery());
        let user = std::env::var("USERNAME").unwrap_or_else(|_| "?".into());

        if once {
            let now = time::awake_now();
            let f = cluster.read().await?;
            let r = lease::reading_from(&names, &f.annotations, f.date.as_deref(), now)
                .map_err(|e| format!("{e:?}"))?;
            let d = gate::decide(&Inputs {
                now,
                last_wake: None,
                last_reading: Some(r.clone()),
                last_read_failed: false,
                human: &settings.human,
                recovery: recovery.clone(),
            });
            println!(
                "占有：{:?}\n扉：{}\n状態：{:?}\n起動の番号：{}\n前回の終わり方：{:?}",
                r.holder,
                if d.open { "開" } else { "閉" },
                d.state,
                boot.0,
                last_shutdown
            );
            println!(
                "ディスプレイ：{:?}\nキーボード・マウスの入力から：{} ミリ秒\nコントローラー：{:?}\n進まない時計：{} ミリ秒／眠っている間も進む時計：{} ミリ秒",
                occupancy_gate::win::display::monitors(),
                input::keyboard_mouse_idle_ms(),
                input::controller_packets(),
                now.0,
                time::tick_now().0
            );
            return Ok(());
        }

        let first = notice_text(
            &texts,
            &Decision {
                open: false,
                state: State::Unreadable,
                close_at: None,
                open_for: None,
            },
            None,
        );
        let ui = notice::Notice::start(&first);
        let mut stay = power::StayAwake::new("occupancy-gate：占有のある間は眠らない")
            .map_err(|e| e.to_string())?;
        log.line(&format!(
            "始めた（pid {}、起動の番号 {}）",
            state.pid, boot.0
        ));

        let mut last_reading: Option<Reading> = None;
        let mut last_fetched: Option<Fetched> = None;
        let mut last_read_failed = false;
        let mut last_read_at: Option<Awake> = None;
        let mut last_wake: Option<Awake> = None;
        let mut last_gap = time::tick_now().0.saturating_sub(time::awake_now().0);
        let mut last_occupied = time::awake_now();
        let mut shown_open: Option<bool> = None;
        let mut shown_text = String::new();
        let mut requests_seen: BTreeMap<String, Awake> = BTreeMap::new();
        // 最後の復帰の後の、最初の読み取りの時点（そこで初めて見た頼みごとは、眠っている間に書かれたもの）
        let mut first_read_after_wake: Option<Awake> = None;
        let mut last_state = State::Unreadable;
        let mut slept: Option<String> = None;
        let mut pads = input::controller_packets();
        let mut last_used: Option<String> = None;

        loop {
            state.round += 1;
            let now = time::awake_now();
            let tick = time::tick_now();

            // 眠っていたか
            let gap = tick.0.saturating_sub(now.0);
            if gap > last_gap + WAKE_GAP {
                last_wake = Some(now);
                last_occupied = now;
                if matches!(last_state, State::Human | State::Machine)
                    && let Some(h) = last_reading.as_ref().and_then(|r| r.holder.as_ref())
                {
                    slept = Some(format!("{} {}", (gap - last_gap) / 1000, h.uid));
                    log.line(&format!(
                        "占有 {} の間に {} 秒眠っていた",
                        h.uid,
                        (gap - last_gap) / 1000
                    ));
                }
            }
            last_gap = gap;

            // 復旧：画面の頼みと、使った時間
            while let Ok(ev) = ui.events.try_recv() {
                match ev {
                    notice::Event::EnterRecovery(reason) if recovery.is_none() => {
                        recovery = RecoveryRecord::enter(&reason, tick, boot);
                        log.line(&format!("復旧に入った（{user}）：{reason}"));
                    }
                    notice::Event::EnterRecovery(_) => {}
                    notice::Event::LeaveRecovery => {
                        if recovery.take().is_some() {
                            log.line(&format!("復旧を終えた（{user}）"));
                        }
                    }
                    notice::Event::Escaped => log.line("案内が前面から外されていたので戻した"),
                }
            }
            if let Some(r) = recovery.take() {
                let r = r.advance(tick, boot);
                if r.active() {
                    recovery = Some(r);
                } else {
                    log.line("復旧の上限が来たので、復旧を終えた");
                }
            }
            let _ = local::save_recovery(&paths, recovery.as_ref());

            // 読む
            let due = last_read_at.is_none_or(|t| {
                now.0 >= t.0 + READ_EVERY.0 as u64 || last_wake.is_some_and(|w| w > t)
            });
            if due {
                state.stage = "Lease を読む".into();
                let _ = local::write_json(&paths.state(), &state);
                match cluster.read().await.and_then(|f| {
                    lease::reading_from(&names, &f.annotations, f.date.as_deref(), now)
                        .map(|r| (f, r))
                        .map_err(|e| format!("{e:?}"))
                }) {
                    Ok((f, r)) => {
                        last_reading = Some(r);
                        last_fetched = Some(f);
                        last_read_failed = false;
                    }
                    Err(e) => {
                        if !last_read_failed {
                            log.line(&format!("Lease を読めない：{e}"));
                        }
                        last_read_failed = true;
                        last_fetched = None;
                    }
                }
                if last_wake.is_some_and(|w| last_read_at.is_none_or(|t| w > t)) {
                    first_read_after_wake = Some(now);
                }
                last_read_at = Some(now);
            }

            // 扉
            let d = gate::decide(&Inputs {
                now,
                last_wake,
                last_reading: last_reading.clone(),
                last_read_failed,
                human: &settings.human,
                recovery: recovery.clone(),
            });
            let text = if d.open {
                corner_text(&texts, &d, now, recovery.as_ref()).unwrap_or_default()
            } else {
                notice_text(&texts, &d, last_reading.as_ref())
            };
            if shown_open != Some(d.open) || text != shown_text {
                ui.send(if d.open {
                    notice::Command::Open {
                        corner: (!text.is_empty()).then(|| text.clone()),
                        leave: d.state == State::Recovery,
                    }
                } else {
                    notice::Command::Close(text.clone())
                });
                shown_open = Some(d.open);
                shown_text = text;
            }
            if d.state != State::NoOccupancy {
                last_occupied = now;
            }
            let _ = stay.want(matches!(
                d.state,
                State::Human | State::Machine | State::Recovery
            ));
            last_state = d.state;

            // 人の操作（注記 last-used）
            let p = input::controller_packets();
            let used = input::keyboard_mouse_idle_ms() < USED_WITHIN_MS || p != pads;
            pads = p;
            if used && let Some(r) = &last_reading {
                last_used = Some(timefmt::rfc3339(r.cluster_now));
            }

            // 書く（読んだ直後だけ。読んだ Lease に入れて update で送る）
            let mut sleep_now = false;
            if due && let (Some(mut f), Some(r)) = (last_fetched.take(), last_reading.clone()) {
                state.stage = "Lease に書く".into();
                let _ = local::write_json(&paths.state(), &state);
                let mut changes = lease::annotation_changes(
                    &names,
                    &d,
                    now,
                    r.cluster_now,
                    recovery.as_ref().map(|x| (x, user.as_str())),
                    last_shutdown.as_deref(),
                );
                for k in duties::annotations_to_repair(&names, &f.annotations) {
                    log.line(&format!("注記 {k} の値が ASCII の短い文字列でないので消す"));
                    changes.push((k.into(), None));
                }
                if let Some(s) = &slept {
                    changes.push((names.slept().into(), Some(s.clone())));
                }
                if let Some(u) = &last_used {
                    changes.push((names.last_used().into(), Some(u.clone())));
                }
                let mut answered: Option<SleepAnswer> = None;
                if let Some(req) = duties::sleep_request(&names, &f.annotations) {
                    let seen = *requests_seen.entry(req.id.clone()).or_insert(now);
                    // 眠る前から残っていたか、眠っている間に書かれた（起こした人の方が後なので捨てる）
                    let before_wake =
                        last_wake.is_some_and(|w| seen < w) || first_read_after_wake == Some(seen);
                    let a = duties::answer_sleep(
                        d.state,
                        r.holder.as_ref().map(|h| h.uid.as_str()),
                        before_wake,
                    );
                    changes.push((names.sleep_answer().into(), Some(a.annotation(&req.id))));
                    changes.push((names.sleep_request().into(), None));
                    answered = Some(a);
                }
                lease::apply_changes(&mut f.lease, &changes);
                match cluster.write(&f.lease).await {
                    Ok(()) => {
                        last_shutdown = None;
                        slept = None;
                        if let Some(a) = answered {
                            log.line(&format!("眠ってほしいの頼みごとに答えた：{a:?}"));
                            sleep_now = a == SleepAnswer::Sleeping;
                        }
                    }
                    Err(WriteError::Conflict) => {
                        // 読んだ後に誰かが変えた。すぐに読み直して判定し直す
                        last_read_at = None;
                    }
                    Err(WriteError::Other(e)) => log.line(&e),
                }
            }
            if !sleep_now && duties::should_sleep(d.state, now, last_occupied) {
                sleep_now = true;
                log.line("占有なしで 120 秒たったので眠る");
            }
            if sleep_now {
                state.stage = "眠らせる".into();
                let _ = local::write_json(&paths.state(), &state);
                let _ = stay.want(false);
                if !suspend::sleep_now() {
                    log.line(
                        "眠らせられなかった（SetSuspendState が失敗した）。120 秒後にもう一度試す",
                    );
                }
                // 起きた後か失敗した後は、そこから 120 秒を数え直す
                last_occupied = time::awake_now();
                continue;
            }

            state.stage = "待つ".into();
            let _ = local::write_json(&paths.state(), &state);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
}

/// 頼まれた 1 回だけの確かめ（src/check.rs の判断を、OS とクラスタにつなぐ）。
#[cfg(windows)]
mod checker {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use occupancy_gate::check::{self, Admit, Answer, Facts, Stop, Word};
    use occupancy_gate::clock::{ClusterTime, Millis};
    use occupancy_gate::cluster::Cluster;
    use occupancy_gate::lease::{self, Names};
    use occupancy_gate::local::{self, Paths, Settings};
    use occupancy_gate::timefmt;
    use occupancy_gate::win::{display, input, notice, power, time};

    const TEXT: &str = "occupancy-gate の確かめの窓です（長くても 20 秒で消えます）。\nキーボードかマウスに触ると、すぐに消えます。";
    /// 確かめの間、本物の Lease を読み直す間隔。
    const REREAD_EVERY: Millis = Millis::seconds(5);

    /// 窓・フック・電源・時計を確かめた結果。
    struct Outcome {
        stop: Stop,
        covered: bool,
        hooked: bool,
        removed: bool,
        power: bool,
        clock: bool,
    }

    impl Outcome {
        fn all_ok(&self) -> bool {
            self.covered && self.hooked && self.removed && self.power && self.clock
        }
        fn detail(&self) -> String {
            format!(
                "stop={} covered={} hook={} removed={} power={} clock={}",
                self.stop.as_str(),
                self.covered,
                self.hooked,
                self.removed,
                self.power,
                self.clock
            )
        }
    }

    /// 窓とフックを出し、電源の要求を持っている間。`end` で全部を外す。眠らせる処理は呼ばない。
    struct Session {
        pid: u32,
        start_awake: u64,
        start_tick: u64,
        keys0: u32,
        pads0: [Option<u32>; 4],
        stay: Option<power::StayAwake>,
        power: bool,
        ui: notice::Notice,
        covered: bool,
        hooked: bool,
    }

    impl Session {
        async fn begin() -> Session {
            let pid = std::process::id();
            let start_awake = time::awake_now().0;
            let start_tick = time::tick_now().0;
            let keys0 = notice::Notice::keys_seen();
            let pads0 = input::controller_packets();
            let mut stay = power::StayAwake::new("occupancy-gate：確かめの間は眠らない").ok();
            let power = stay.as_mut().is_some_and(|s| s.want(true).is_ok());
            // 画面のスレッドは、立てた直後に窓を出してフックを入れる（閉めた状態から始まる）
            let ui = notice::Notice::start(TEXT);
            tokio::time::sleep(Duration::from_secs(2)).await;
            let covered = display::covers_all(pid);
            let hooked = notice::Notice::hook_installs() > 0;
            Session {
                pid,
                start_awake,
                start_tick,
                keys0,
                pads0,
                stay,
                power,
                ui,
                covered,
                hooked,
            }
        }

        /// 始めてからの長さ（進まない時計）。
        fn elapsed(&self) -> Millis {
            Millis((time::awake_now().0 - self.start_awake) as i64)
        }

        /// 始めた後に、人の操作があったか（キーはフックが落としたものも数える）。
        fn person(&self) -> bool {
            notice::Notice::keys_seen() != self.keys0
                || (input::keyboard_mouse_idle_ms() as i64) < self.elapsed().0 - 500
                || input::controller_packets() != self.pads0
        }

        async fn end(mut self, stop: Stop) -> Outcome {
            self.ui.send(notice::Command::Open {
                corner: None,
                leave: false,
            });
            tokio::time::sleep(Duration::from_millis(500)).await;
            let removed = display::topmost_windows_of(self.pid).is_empty();
            drop(self.ui);
            let power = self.power && self.stay.as_mut().is_some_and(|s| s.want(false).is_ok());
            drop(self.stay);
            // 眠っていなければ、眠っている間も進む時計と進まない時計の進みの差は小さい
            let awake_ms = time::awake_now().0 - self.start_awake;
            let tick_ms = time::tick_now().0.saturating_sub(self.start_tick);
            let clock = awake_ms > 0 && tick_ms.abs_diff(awake_ms) < 2_000;
            Outcome {
                stop,
                covered: self.covered,
                hooked: self.hooked,
                removed,
                power,
                clock,
            }
        }
    }

    /// クラスタに触らずに <秒> だけ流す（実行機の確かめ用）。
    /// `press_after` があれば、その秒で F24 を 1 回送り、人の操作として止まる（stop=person）ことを期待する。
    pub fn local(secs: u64, press_after: Option<u64>) -> std::process::ExitCode {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(_) => return std::process::ExitCode::from(2),
        };
        let until = Millis::seconds(secs as i64);
        let press_at = press_after.map(|p| Millis::seconds(p as i64));
        let mut pressed = 0;
        let o = rt.block_on(async {
            let s = Session::begin().await;
            let stop = loop {
                if pressed == 0 && press_at.is_some_and(|at| s.elapsed() >= at) {
                    pressed = input::press_test_key();
                }
                if s.person() {
                    break Stop::Person;
                }
                if s.elapsed() >= until {
                    break Stop::Done;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            s.end(stop).await
        });
        if press_at.is_some() {
            println!("{} pressed={pressed}", o.detail());
        } else {
            println!("{}", o.detail());
        }
        let want = if press_at.is_some() {
            Stop::Person
        } else {
            Stop::Done
        };
        if o.all_ok() && o.stop == want {
            std::process::ExitCode::SUCCESS
        } else {
            std::process::ExitCode::from(1)
        }
    }

    fn cluster_time(date: Option<&str>) -> Result<ClusterTime, String> {
        date.and_then(timefmt::parse_http_date)
            .ok_or_else(|| "API の応答に時刻（Date）が無い".into())
    }

    fn own_digest(dir: &Path) -> Option<String> {
        std::fs::read_to_string(dir.join("occupancy-gate.digest"))
            .ok()
            .map(|s| s.trim().to_string())
    }

    /// 置き場所の Update-OccupancyGate.ps1 を、窓を出さずに立てる（入れ替えは、取る・照らす・前の版を残すまでそのスクリプトがする）。
    /// スクリプトが無ければ何もしない（答え update を見た確かめる側が、入れ替わらないことを知る）。
    fn spawn_update(dir: &Path, image: &str, digest: &str) {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = dir.join("Update-OccupancyGate.ps1");
        if !script.exists() {
            eprintln!("入れ替えの手順 {} が無い", script.display());
            return;
        }
        let spawned = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script)
            .arg("-Dir")
            .arg(dir)
            .args(["-Image", image, "-Digest", digest, "-WaitPid"])
            .arg(std::process::id().to_string())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        if let Err(e) = spawned {
            eprintln!("入れ替えの手順を立てられない：{e}");
        }
    }

    async fn answer(cluster: &Cluster, names: &Names, a: &Answer) -> Result<(), String> {
        let mut f = cluster.read().await?;
        lease::apply_changes(
            &mut f.lease,
            &[(names.agent_check_answer().into(), Some(a.annotation()))],
        );
        cluster
            .write(&f.lease)
            .await
            .map_err(|e| format!("答えを書けない：{e:?}"))
    }

    pub async fn poll(dir: PathBuf) -> Result<u8, String> {
        let paths = Paths::new(dir.clone());
        let settings: Settings = local::read_json(&paths.config())
            .ok_or("設定のファイルが読めない（occupancy-gate.json）")?;
        let Some(cs) = settings.check.clone() else {
            return Ok(0);
        };
        let names = Names::new(&settings.annotation_prefix);
        let real = Cluster::new(&settings.cluster, cs.real_lease.clone()).await?;
        let rf = real.read().await?;
        let Some(raw) = rf.annotations.get(&names.agent_check_request()).cloned() else {
            return Ok(0);
        };
        let parsed = check::parse_request(&raw);
        let now = cluster_time(rf.date.as_deref())?;
        let mine = Cluster::new(&settings.cluster, settings.lease.clone()).await?;
        let mf = mine.read().await?;
        let prev = mf
            .annotations
            .get(&names.agent_check_answer())
            .and_then(|v| Answer::parse(v));
        let pads0 = input::controller_packets();
        tokio::time::sleep(Duration::from_secs(2)).await;
        let pads_changed = input::controller_packets() != pads0;
        let real_lease = check::real_lease_of(&rf.lease);
        let same_version = match (&parsed, own_digest(&dir)) {
            (Ok(r), Some(d)) => r.digest == d,
            _ => false,
        };
        let facts = Facts {
            now,
            request: Some(parsed.as_ref().map_err(|e| *e)),
            answer: prev.as_ref(),
            real: &real_lease,
            idle_ms: input::keyboard_mouse_idle_ms(),
            pads_changed,
            same_version,
        };
        let id = parsed
            .as_ref()
            .map(|r| r.id.clone())
            .unwrap_or_else(|_| "-".into());
        match check::admit(&facts) {
            Admit::NoRequest | Admit::Handled => Ok(0),
            Admit::Refuse(why) => {
                answer(&mine, &names, &Answer::new(&id, Word::Refused, why)).await?;
                Ok(0)
            }
            Admit::Update => {
                let r = parsed.map_err(|e| e.to_string())?;
                answer(&mine, &names, &Answer::new(&id, Word::Update, &r.digest)).await?;
                println!("update {}", r.digest);
                spawn_update(&dir, &cs.image, &r.digest);
                Ok(3)
            }
            Admit::Run { until } => {
                let r = parsed.map_err(|e| e.to_string())?;
                // 始める前に書く。書けなければ始めない（途中で落ちても、同じ頼みで二度と始めないため）
                answer(&mine, &names, &Answer::new(&id, Word::Started, "")).await?;
                let s = Session::begin().await;
                let mut last_read = Millis(0);
                let mut holder_ok = true;
                let stop = loop {
                    let elapsed = s.elapsed();
                    if elapsed.0 - last_read.0 >= REREAD_EVERY.0 {
                        last_read = elapsed;
                        // 本物の Lease の持ち主が確かめのままで、頼みが同じときだけ続ける。読めなければ止める
                        holder_ok = match real.read().await {
                            Ok(f) => match cluster_time(f.date.as_deref()) {
                                Ok(t) => {
                                    check::real_lease_of(&f.lease).held_by(&r.holder, t)
                                        && f.annotations.get(&names.agent_check_request())
                                            == Some(&raw)
                                }
                                Err(_) => false,
                            },
                            Err(_) => false,
                        };
                    }
                    if let Some(stop) = check::keep_going(
                        now + s.elapsed(),
                        until,
                        r.deadline,
                        holder_ok,
                        s.person(),
                    ) {
                        break stop;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                };
                let outcome = s.end(stop).await;
                let word = match outcome.stop {
                    Stop::Done if outcome.all_ok() => Word::Passed,
                    Stop::Done => Word::Failed,
                    _ => Word::Stopped,
                };
                answer(&mine, &names, &Answer::new(&id, word, &outcome.detail())).await?;
                Ok(0)
            }
        }
    }
}
