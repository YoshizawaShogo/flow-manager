//! メッセージ出力の基盤。
//!
//! fm が利用者に向けて出すメッセージは、すべてここを通す。
//!
//! - レベル: ERROR / WARNING / INFO / DEBUG
//! - 表示量: `-q` で WARNING 以上、通常は INFO 以上、`-v` で DEBUG まで
//! - 色: `--color=auto|always|never`。auto では、標準エラーが端末で、かつ `NO_COLOR` が
//!   設定されていないときだけ色を付ける(<https://no-color.org>)
//!
//! メッセージは標準エラーに出す。標準出力は、ジョブの出力や `fm status` の結果など、
//! パイプで他のコマンドに渡しうるデータ用に空けておく。

use std::fmt;
use std::io::{IsTerminal as _, Write as _};
use std::sync::OnceLock;

/// メッセージの重要度。並び順は重要度の高い順。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warning,
    Info,
    Debug,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warning => "WARNING",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }

    /// ラベルに付ける ANSI エスケープ(太字 + 色)。
    fn style(self) -> &'static str {
        match self {
            Level::Error => "\x1b[1;31m",   // 赤
            Level::Warning => "\x1b[1;33m", // 黄
            Level::Info => "\x1b[1;34m",    // 青
            Level::Debug => "\x1b[1;90m",   // 灰
        }
    }
}

/// `--color` の指定。
///
/// バリアントの `///` コメントは `--help` にそのまま表示されるので英語で書く。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum ColorChoice {
    // 端末に出すときだけ色を付ける(`NO_COLOR` があれば付けない)。
    /// Use colors when writing to a terminal and NO_COLOR is not set
    #[default]
    Auto,
    /// Always use colors
    Always,
    /// Never use colors
    Never,
}

/// 出力の設定。起動時に一度だけ [`init`] で決める。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// これより重要度の低いメッセージは出さない。
    pub max_level: Level,
    /// 標準エラー(メッセージ)に色を付けるか。
    pub color: bool,
    /// 標準出力(ジョブの結果の一覧など)に色を付けるか。
    pub color_stdout: bool,
}

impl Config {
    /// コマンドラインの指定と実行環境から設定を決める。
    ///
    /// `quiet` と `verbose` が両方指定された場合は、表示を減らす `quiet` を優先する。
    pub fn new(quiet: bool, verbose: bool, color: ColorChoice) -> Self {
        let max_level = if quiet {
            Level::Warning
        } else if verbose {
            Level::Debug
        } else {
            Level::Info
        };
        let no_color = std::env::var_os("NO_COLOR").is_some();
        let decide = |is_tty: bool| match color {
            ColorChoice::Always => true,
            ColorChoice::Never => false,
            ColorChoice::Auto => is_tty && !no_color,
        };
        Self {
            max_level,
            color: decide(std::io::stderr().is_terminal()),
            color_stdout: decide(std::io::stdout().is_terminal()),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_level: Level::Info,
            color: false,
            color_stdout: false,
        }
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// 標準出力に書く文字列の装飾。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Green,
    Red,
    Yellow,
    Blue,
    Dim,
    Bold,
}

/// 標準出力用に装飾する(色を使わない設定ならそのまま)。
pub fn paint(style: Style, text: &str) -> String {
    if !config().color_stdout {
        return text.to_string();
    }
    let code = match style {
        Style::Green => "32",
        Style::Red => "31",
        Style::Yellow => "33",
        Style::Blue => "34",
        Style::Dim => "90",
        Style::Bold => "1",
    };
    format!("\x1b[{code}m{text}\x1b[0m")
}

/// 表示量の設定(`-q` なら false)。
pub fn verbose_enough(level: Level) -> bool {
    level <= config().max_level
}

/// 出力の設定を確定する。2 回目以降の呼び出しは無視する。
pub fn init(config: Config) {
    let _ = CONFIG.set(config);
}

fn config() -> Config {
    CONFIG.get().copied().unwrap_or_default()
}

/// 1 件のメッセージを整形する。表示しないレベルなら `None`。
///
/// ラベルの幅をそろえ、複数行のメッセージは 2 行目以降を本文の位置まで字下げする。
pub fn format(config: Config, level: Level, message: &str) -> Option<String> {
    if level > config.max_level {
        return None;
    }
    const WIDTH: usize = 7; // "WARNING" の長さ
    let label = level.label();
    let pad = " ".repeat(WIDTH - label.len());
    let indent = " ".repeat(WIDTH + 2);
    let body = message.replace('\n', &format!("\n{indent}"));
    Some(if config.color {
        format!("{}{label}\x1b[0m{pad}  {body}\n", level.style())
    } else {
        format!("{label}{pad}  {body}\n")
    })
}

/// メッセージを標準エラーに出す。通常は [`crate::error!`] などのマクロから呼ぶ。
pub fn emit(level: Level, args: fmt::Arguments<'_>) {
    if let Some(text) = format(config(), level, &args.to_string()) {
        // 標準エラーに書けない状況では、利用者に伝える手段がないので無視する。
        let _ = std::io::stderr().lock().write_all(text.as_bytes());
    }
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { $crate::output::emit($crate::output::Level::Error, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warning {
    ($($arg:tt)*) => { $crate::output::emit($crate::output::Level::Warning, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::output::emit($crate::output::Level::Info, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => { $crate::output::emit($crate::output::Level::Debug, format_args!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(max_level: Level) -> Config {
        Config {
            max_level,
            color: false,
            color_stdout: false,
        }
    }

    #[test]
    fn filters_by_level() {
        let normal = plain(Level::Info);
        assert!(format(normal, Level::Error, "x").is_some());
        assert!(format(normal, Level::Info, "x").is_some());
        assert!(format(normal, Level::Debug, "x").is_none());

        let quiet = plain(Level::Warning);
        assert!(format(quiet, Level::Warning, "x").is_some());
        assert!(format(quiet, Level::Info, "x").is_none());
    }

    #[test]
    fn aligns_labels_and_continuation_lines() {
        let c = plain(Level::Debug);
        assert_eq!(format(c, Level::Info, "a").unwrap(), "INFO     a\n");
        assert_eq!(format(c, Level::Warning, "a").unwrap(), "WARNING  a\n");
        assert_eq!(
            format(c, Level::Error, "a\nb").unwrap(),
            "ERROR    a\n         b\n"
        );
    }

    #[test]
    fn colors_only_the_label() {
        let c = Config {
            max_level: Level::Info,
            color: true,
            color_stdout: false,
        };
        assert_eq!(
            format(c, Level::Error, "boom").unwrap(),
            "\x1b[1;31mERROR\x1b[0m    boom\n"
        );
    }

    #[test]
    fn config_from_flags() {
        assert_eq!(
            Config::new(false, false, ColorChoice::Never).max_level,
            Level::Info
        );
        assert_eq!(
            Config::new(false, true, ColorChoice::Never).max_level,
            Level::Debug
        );
        // 両方指定されたら表示を減らす方を優先する。
        assert_eq!(
            Config::new(true, true, ColorChoice::Never).max_level,
            Level::Warning
        );
        assert!(Config::new(false, false, ColorChoice::Always).color);
        assert!(!Config::new(false, false, ColorChoice::Never).color);
    }
}
