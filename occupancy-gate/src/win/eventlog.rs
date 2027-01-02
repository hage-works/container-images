//! Windows のイベントログを読む：前回の終わり方（イベント 41・6008）と、起動の番号。
//!
//! 起動の番号は、System のログで一番新しい Microsoft-Windows-Kernel-General のイベント 12（OS が起動した）の
//! EventRecordID にする。再起動のたびに新しいイベントが足され、同じ起動の間は変わらない。実機で確かめる。

use windows::Win32::System::EventLog::{
    EVT_HANDLE, EvtClose, EvtNext, EvtQuery, EvtQueryChannelPath, EvtQueryReverseDirection,
    EvtRender, EvtRenderEventXml,
};
use windows::core::PCWSTR;

use super::wide;
use crate::recovery::BootId;

struct Handle(EVT_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { EvtClose(self.0) };
    }
}

fn render_xml(event: EVT_HANDLE) -> Option<String> {
    let mut used = 0u32;
    let mut count = 0u32;
    // 1 回目で大きさを知る（ERROR_INSUFFICIENT_BUFFER で失敗する）
    let _ = unsafe {
        EvtRender(
            None,
            event,
            EvtRenderEventXml.0,
            0,
            None,
            &mut used,
            &mut count,
        )
    };
    let mut buf = vec![0u16; (used as usize).div_ceil(2)];
    unsafe {
        EvtRender(
            None,
            event,
            EvtRenderEventXml.0,
            used,
            Some(buf.as_mut_ptr().cast()),
            &mut used,
            &mut count,
        )
    }
    .ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

/// System のログを、XPath の問いで新しい順に最大 `max` 件読み、イベントの XML を返す。
fn query_system(xpath: &str, max: usize) -> Vec<String> {
    let path = wide("System");
    let q = wide(xpath);
    let Ok(rs) = (unsafe {
        EvtQuery(
            None,
            PCWSTR(path.as_ptr()),
            PCWSTR(q.as_ptr()),
            EvtQueryChannelPath.0 | EvtQueryReverseDirection.0,
        )
    }) else {
        return Vec::new();
    };
    let rs = Handle(rs);
    let mut out = Vec::new();
    while out.len() < max {
        let mut raw = [0isize; 1];
        let mut got = 0u32;
        if unsafe { EvtNext(rs.0, &mut raw, 0, 0, &mut got) }.is_err() || got == 0 {
            break;
        }
        let ev = Handle(EVT_HANDLE(raw[0]));
        if let Some(x) = render_xml(ev.0) {
            out.push(x);
        }
    }
    out
}

/// XML の中の `<名前 …>値</名前>` の値。
pub(crate) fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let mut from = 0;
    let after = loop {
        let start = from + xml[from..].find(&open)?;
        let rest = &xml[start + open.len()..];
        // <EventID> を探すときに <EventIDx> を拾わない
        if rest.starts_with('>') || rest.starts_with(' ') || rest.starts_with('/') {
            break rest;
        }
        from = start + open.len();
    };
    let gt = after.find('>')?;
    if after[..gt].ends_with('/') {
        return None;
    }
    let body = &after[gt + 1..];
    let end = body.find(&format!("</{name}>"))?;
    Some(&body[..end])
}

/// 今の起動の番号。
pub fn boot_id() -> Option<BootId> {
    let xml = query_system(
        "*[System[Provider[@Name='Microsoft-Windows-Kernel-General'] and (EventID=12)]]",
        1,
    );
    element(xml.first()?, "EventRecordID")?
        .parse()
        .ok()
        .map(BootId)
}

/// 正しく終わらなかった印（イベント 41・6008）が、`since_record`（起動の番号）より後に書かれたか。
/// 41：「The system has rebooted without cleanly shutting down first.」、6008：前の終わり方が予期しないものだった。
pub fn unexpected_shutdown_since(since_record: BootId) -> Vec<u32> {
    let xml = query_system(
        &format!(
            "*[System[(EventID=41 or EventID=6008) and (EventRecordID>{})]]",
            since_record.0
        ),
        10,
    );
    xml.iter()
        .filter_map(|x| element(x, "EventID")?.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn イベントの_xml_から値を取り出す() {
        let x = "<Event><System><EventID Qualifiers='0'>41</EventID><EventRecordID>1234</EventRecordID></System></Event>";
        assert_eq!(element(x, "EventID"), Some("41"));
        assert_eq!(element(x, "EventRecordID"), Some("1234"));
        assert_eq!(element("<a><b/></a>", "b"), None);
        assert_eq!(
            element("<EventIDs>9</EventIDs><EventID>41</EventID>", "EventID"),
            Some("41")
        );
    }

    #[test]
    fn 起動の番号を読める() {
        // 実行機でも System のログは読める。同じ起動の間は変わらない
        let a = boot_id().expect("Kernel-General のイベント 12 がある");
        assert_eq!(boot_id(), Some(a));
    }
}
