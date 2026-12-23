//! 下の列の右端に出す知らせ。
//!
//! 新しく出すたびに、一度消してから左から順に書く。前と同じ文でも、押した操作に反応した結果だと
//! 分かるように(反応しなかったのか、反応して同じ結果になったのかを見分けられるように)。

use std::time::{Duration, Instant};

/// 消えている時間。
const BLANK: Duration = Duration::from_millis(80);
/// 1 文字を書く時間と、全体を書き終えるまでの上限。
const PER_CHAR: Duration = Duration::from_millis(8);
const AT_MOST: Duration = Duration::from_millis(320);

#[derive(Debug, Default)]
pub struct Status {
    text: Option<String>,
    since: Option<Instant>,
}

impl Status {
    pub fn set(&mut self, text: String) {
        self.text = Some(text);
        self.since = Some(Instant::now());
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    #[cfg(test)]
    pub fn get(&self) -> Option<&str> {
        self.text.as_deref()
    }

    /// 今見せる分。
    pub fn shown(&self) -> &str {
        let text = self.text.as_deref().unwrap_or_default();
        let passed = self.since.map_or(Duration::MAX, |t| t.elapsed());
        visible(text, passed)
    }

    /// 書いている途中か(その間は、画面を細かく描き直す)。
    pub fn is_typing(&self) -> bool {
        self.text
            .as_ref()
            .is_some_and(|t| self.shown().len() < t.len())
    }
}

fn visible(text: &str, passed: Duration) -> &str {
    let Some(writing) = passed.checked_sub(BLANK) else {
        return "";
    };
    let all = text.chars().count();
    let per = PER_CHAR.min(AT_MOST / u32::try_from(all.max(1)).unwrap_or(u32::MAX));
    let n = writing.as_micros() / per.as_micros().max(1);
    let n = usize::try_from(n).unwrap_or(usize::MAX);
    text.char_indices()
        .nth(n)
        .map_or(text, |(at, _)| &text[..at])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_written_from_the_left_every_time() {
        let ms = Duration::from_millis;
        assert_eq!(visible("保存 done", ms(0)), "");
        assert_eq!(visible("保存 done", ms(97)), "保存");
        assert_eq!(visible("保存 done", ms(500)), "保存 done");
        // 長い文でも、待たせない。
        let long = "x".repeat(400);
        assert_eq!(visible(&long, BLANK + AT_MOST), long);
        // 同じ文でも、出し直せば書き直す。
        let mut s = Status::default();
        assert!(!s.is_typing());
        s.set("same".into());
        s.since = None;
        assert_eq!((s.shown(), s.is_typing()), ("same", false));
        s.set("same".into());
        assert!(s.is_typing());
    }
}
