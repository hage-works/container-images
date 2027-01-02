//! 画面を覆っているかの判定（OS に触らない）。ディスプレイと窓の四角は Windows の包みが集める。

/// 画面の上の四角（仮想画面の座標。right と bottom は含まない）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    fn contains(&self, o: &Rect) -> bool {
        self.left <= o.left && self.top <= o.top && self.right >= o.right && self.bottom >= o.bottom
    }
}

/// どのディスプレイも、どれか 1 つの窓にまるごと覆われているか。ディスプレイが 1 つも無ければ覆っていないとする。
pub fn covers_all(monitors: &[Rect], windows: &[Rect]) -> bool {
    !monitors.is_empty()
        && monitors
            .iter()
            .all(|m| windows.iter().any(|w| w.contains(m)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Rect = Rect {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    // 遠隔の画面の道具が足す仮想ディスプレイ（右隣）
    const B: Rect = Rect {
        left: 1920,
        top: 0,
        right: 4480,
        bottom: 1440,
    };

    #[test]
    fn ディスプレイが増えても_全部に案内が出ているか() {
        assert!(covers_all(&[A], &[A]));
        assert!(covers_all(&[A, B], &[A, B]));
        assert!(!covers_all(&[A, B], &[A]), "増えたディスプレイに窓が無い");
        let short = Rect { bottom: 1079, ..A };
        assert!(
            !covers_all(&[A], &[short]),
            "1 画素でも欠ければ覆っていない"
        );
        assert!(!covers_all(&[], &[A]));
    }
}
