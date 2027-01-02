//! クラスタの時刻の読み書き（HTTP の Date ヘッダーを読み、注記に RFC 3339 で書く）。
//!
//! 時刻の型は Kubernetes の型（k8s-openapi の Time・MicroTime）と同じ jiff の Timestamp を使う。
//! Lease の renewTime などと注記の時刻を、同じ決まり（小数の秒・時差の書き方）で読むため。

use k8s_openapi::jiff::Timestamp;
use k8s_openapi::jiff::fmt::rfc2822;

use crate::clock::ClusterTime;

/// HTTP の Date ヘッダー（RFC 9110 の IMF-fixdate。例 `Sat, 02 Jan 2027 04:05:59 GMT`）を読む。
pub fn parse_http_date(s: &str) -> Option<ClusterTime> {
    if !s.ends_with(" GMT") {
        return None;
    }
    rfc2822::parse(s)
        .ok()
        .map(|z| ClusterTime(z.timestamp().as_second()))
}

/// RFC 3339 の UTC（例 `2027-01-02T04:05:59Z`）で書く。
pub fn rfc3339(t: ClusterTime) -> String {
    Timestamp::from_second(t.0)
        .map(|ts| ts.to_string())
        .unwrap_or_default()
}

/// RFC 3339 を読む（小数の秒は切り捨てる）。
pub fn parse_rfc3339(s: &str) -> Option<ClusterTime> {
    s.parse::<Timestamp>()
        .ok()
        .map(|ts| ClusterTime(ts.as_second()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_の_date_を読む() {
        // 2027-01-02T04:05:59Z
        let t = parse_http_date("Sat, 02 Jan 2027 04:05:59 GMT").unwrap();
        assert_eq!(rfc3339(t), "2027-01-02T04:05:59Z");
        assert_eq!(
            parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"),
            Some(ClusterTime(0))
        );
        assert_eq!(parse_http_date("Sat, 02 Jan 2027 04:05:59 JST"), None);
        assert_eq!(parse_http_date("garbage"), None);
    }

    #[test]
    fn rfc3339_を書いて読む() {
        for t in [0, 951_782_400, 1_798_862_759, 4_107_542_399] {
            let s = rfc3339(ClusterTime(t));
            assert_eq!(parse_rfc3339(&s), Some(ClusterTime(t)), "{s}");
        }
        assert_eq!(rfc3339(ClusterTime(951_782_400)), "2000-02-29T00:00:00Z");
        assert_eq!(
            parse_rfc3339("2027-01-02T04:05:59.123456Z"),
            parse_rfc3339("2027-01-02T04:05:59Z")
        );
    }
}
