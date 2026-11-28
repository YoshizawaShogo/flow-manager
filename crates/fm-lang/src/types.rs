//! 変数と Template の Param の型。
//!
//! 利用者が Params タブなどで値を変えるときに、間違った値を `fm build`(TUI の Reload)で
//! 弾けるように、すべての変数と Param に型を書く(制約がなければ `str`)。
//!
//! 型の名前は予約語と同じく、先頭だけ大文字で書く。
//!
//! ```text
//! Str                 何でもよい
//! Int                 整数
//! Int(1..64)          範囲つきの整数(両端を含む。`Int(1..)`・`Int(..64)` も書ける)
//! Float               数(整数も書ける)
//! Path                パス 1 つ(空白を含まない。存在するかは確かめない)
//! Enum(low, high)     並べた値のどれか
//! FileList            ファイル一覧のファイル 1 つ。Input で参照すると、一覧に書かれたファイルも入力になる
//! ```

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ty {
    Str,
    Int {
        min: Option<i64>,
        max: Option<i64>,
    },
    Float,
    Path,
    Enum(Vec<String>),
    /// ファイル一覧のファイル(値はそのパス)。
    FileList,
}

/// 型の一覧(エラーの案内に使う)。
pub const TYPE_HELP: &str = "Str, Int, Int(MIN..MAX), Float, Path, Enum(a, b, ...), FileList";

/// 型の名前(予約語と同じく、先頭だけ大文字)。
const NAMES: [&str; 6] = ["Str", "Int", "Float", "Path", "Enum", "FileList"];

impl Ty {
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let (head, args) = match s.split_once('(') {
            Some((h, rest)) => {
                let Some(inner) = rest.trim_end().strip_suffix(')') else {
                    return Err(format!("missing ')' in type '{s}'"));
                };
                (h.trim(), Some(inner.trim()))
            }
            None => (s, None),
        };
        // 大文字・小文字だけが違うなら、正しい書き方を示す。
        if let Some(proper) = NAMES
            .iter()
            .find(|n| n.eq_ignore_ascii_case(head) && **n != head)
        {
            let fixed = format!(
                "{proper}{}",
                args.map(|a| format!("({a})")).unwrap_or_default()
            );
            return Err(format!(
                "type names are written like keywords: '{fixed}' instead of '{s}'"
            ));
        }
        match (head, args) {
            ("Str", None) => Ok(Self::Str),
            ("Float", None) => Ok(Self::Float),
            ("Path", None) => Ok(Self::Path),
            ("FileList", None) => Ok(Self::FileList),
            ("Int", None) => Ok(Self::Int {
                min: None,
                max: None,
            }),
            ("Int", Some(range)) => {
                let Some((lo, hi)) = range.split_once("..") else {
                    return Err(format!(
                        "write the range of '{s}' as Int(MIN..MAX), Int(MIN..) or Int(..MAX)"
                    ));
                };
                let bound = |b: &str| -> Result<Option<i64>, String> {
                    let b = b.trim();
                    if b.is_empty() {
                        Ok(None)
                    } else {
                        b.parse()
                            .map(Some)
                            .map_err(|_| format!("'{b}' in '{s}' is not an integer"))
                    }
                };
                let (min, max) = (bound(lo)?, bound(hi)?);
                if let (Some(a), Some(b)) = (min, max)
                    && a > b
                {
                    return Err(format!("the range of '{s}' is empty"));
                }
                Ok(Self::Int { min, max })
            }
            ("Enum", Some(items)) => {
                let items: Vec<String> = items.split(',').map(|i| i.trim().to_string()).collect();
                if items
                    .iter()
                    .any(|i| i.is_empty() || i.contains(char::is_whitespace))
                {
                    return Err(format!(
                        "the values of '{s}' must be words separated by commas"
                    ));
                }
                for (k, i) in items.iter().enumerate() {
                    if items[..k].contains(i) {
                        return Err(format!("'{i}' appears twice in '{s}'"));
                    }
                }
                Ok(Self::Enum(items))
            }
            _ => Err(format!("unknown type '{s}' (types: {TYPE_HELP})")),
        }
    }

    /// 値が型に合うか。合わなければ、その理由。
    pub fn check(&self, value: &str) -> Result<(), String> {
        let v = value.trim();
        match self {
            Self::Str => Ok(()),
            Self::Int { min, max } => {
                let n: i64 = v.parse().map_err(|_| format!("'{v}' is not an integer"))?;
                if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
                    return Err(format!("{n} is outside {self}"));
                }
                Ok(())
            }
            Self::Float => match v.parse::<f64>() {
                Ok(x) if x.is_finite() => Ok(()),
                _ => Err(format!("'{v}' is not a number")),
            },
            Self::Path | Self::FileList => {
                if v.is_empty() {
                    Err("a path cannot be empty".into())
                } else if v.contains(char::is_whitespace) {
                    Err(format!("'{v}' is not a single path (it contains spaces)"))
                } else {
                    Ok(())
                }
            }
            Self::Enum(items) => {
                if items.iter().any(|i| i == v) {
                    Ok(())
                } else {
                    Err(format!("'{v}' is not one of {}", items.join(", ")))
                }
            }
        }
    }

    /// 値の候補(enum のとき)。
    pub fn choices(&self) -> Option<&[String]> {
        match self {
            Self::Enum(items) => Some(items),
            _ => None,
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Str => write!(f, "Str"),
            Self::Float => write!(f, "Float"),
            Self::Path => write!(f, "Path"),
            Self::FileList => write!(f, "FileList"),
            Self::Int {
                min: None,
                max: None,
            } => write!(f, "Int"),
            Self::Int { min, max } => {
                let b = |x: &Option<i64>| x.map(|n| n.to_string()).unwrap_or_default();
                write!(f, "Int({}..{})", b(min), b(max))
            }
            Self::Enum(items) => write!(f, "Enum({})", items.join(", ")),
        }
    }
}

/// `name: type` を分ける。型が書かれていなければ `None`。
pub fn split_typed(lhs: &str) -> Option<(&str, &str)> {
    let (name, ty) = lhs.split_once(':')?;
    Some((name.trim(), ty.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_parse_print_and_check() {
        let int = Ty::parse("Int(1..64)").unwrap();
        assert_eq!(int.to_string(), "Int(1..64)");
        assert!(int.check("8").is_ok());
        assert!(int.check("0").unwrap_err().contains("outside Int(1..64)"));
        assert!(int.check("8.5").unwrap_err().contains("not an integer"));
        assert!(Ty::parse("Int(..10)").unwrap().check("-5").is_ok());
        assert!(Ty::parse("Int(5..1)").unwrap_err().contains("empty"));

        let f = Ty::parse("Float").unwrap();
        assert!(f.check("500").is_ok() && f.check("0.8").is_ok());
        assert!(f.check("fast").is_err());

        let e = Ty::parse("Enum(low, medium,high)").unwrap();
        assert_eq!(e.to_string(), "Enum(low, medium, high)");
        assert!(e.check("medium").is_ok());
        assert!(
            e.check("max")
                .unwrap_err()
                .contains("not one of low, medium, high")
        );
        assert!(Ty::parse("Enum(a, a)").is_err());

        assert!(Ty::parse("Path").unwrap().check("libs/a b").is_err());
        assert_eq!(Ty::parse("FileList").unwrap(), Ty::FileList);
        assert!(
            Ty::parse("filelist")
                .unwrap_err()
                .contains("'FileList' instead")
        );
        assert!(Ty::parse("Str").unwrap().check("any thing").is_ok());
        assert!(Ty::parse("Number").unwrap_err().contains("unknown type"));
        assert!(
            Ty::parse("int")
                .unwrap_err()
                .contains("'Int' instead of 'int'")
        );
        assert_eq!(split_typed("freq: Float"), Some(("freq", "Float")));
        assert_eq!(split_typed("freq"), None);
    }
}
