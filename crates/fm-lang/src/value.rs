//! 名前の規則と、値の中の `${…}` 参照の解析。

/// 識別子(変数・ターゲット・namespace の名前): 小文字で始まり、小文字・数字・`_` だけ。
pub fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some('a'..='z'))
        && chars.all(|c| matches!(c, 'a'..='z' | '0'..='9' | '_'))
}

/// 環境変数の名前(Env ブロックのキー)。
pub fn is_env_key(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some('A'..='Z' | 'a'..='z' | '_'))
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 予約語の形(大文字 + 小文字で始まる語)か。この形の語は予約語専用。
pub fn is_keyword_shaped(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some('A'..='Z')) && matches!(chars.next(), Some('a'..='z'))
}

/// ドットでつないだ名前(`chip.cpu.freq`)を分解する。
pub fn parse_path(s: &str) -> Option<Vec<String>> {
    let segs: Vec<String> = s.split('.').map(String::from).collect();
    segs.iter().all(|s| is_ident(s)).then_some(segs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Lit(String),
    Ref(Vec<String>),
    /// `$Env{NAME}`: 環境変数(ターゲットの Env ブロック、なければ fm build 時の環境)。
    Env(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateError {
    pub message: String,
    pub hint: Option<String>,
}

/// 値を、文字列と `${…}` 参照の並びに分解する。
///
/// - `${a.b}` は fm の変数の参照
/// - `$Env{NAME}` は環境変数の参照
/// - `$${…}` は `${…}`、`$$Env{…}` は `$Env{…}` という文字列そのもの(シェルに渡す)
/// - それ以外の `$` はそのまま(`$HOME` などはシェルが展開する)
pub fn parse_template(s: &str) -> Result<Vec<Piece>, TemplateError> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let mut rest = s;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("$${") {
            lit.push_str("${");
            rest = r;
        } else if let Some(r) = rest.strip_prefix("$$Env{") {
            lit.push_str("$Env{");
            rest = r;
        } else if let Some(r) = rest.strip_prefix("$Env{") {
            let Some(end) = r.find('}') else {
                return Err(TemplateError {
                    message: format!("unterminated '$Env{{' in \"{s}\""),
                    hint: Some("to pass '$Env{' to the shell, write '$$Env{'".into()),
                });
            };
            let name = &r[..end];
            if !is_env_key(name) {
                return Err(TemplateError {
                    message: format!("invalid environment variable name '$Env{{{name}}}'"),
                    hint: None,
                });
            }
            if !lit.is_empty() {
                out.push(Piece::Lit(std::mem::take(&mut lit)));
            }
            out.push(Piece::Env(name.to_string()));
            rest = &r[end + 1..];
        } else if let Some(r) = rest.strip_prefix("${") {
            let Some(end) = r.find('}') else {
                return Err(TemplateError {
                    message: format!("unterminated '${{' in \"{s}\""),
                    hint: Some("to pass '${' to the shell, write '$${'".into()),
                });
            };
            let content = &r[..end];
            let Some(segs) = parse_path(content) else {
                return Err(TemplateError {
                    message: format!("invalid reference '${{{content}}}'"),
                    hint: Some(format!(
                        "fm names are lowercase identifiers joined by '.'; \
                         to pass it to the shell, write '$${{{content}}}'"
                    )),
                });
            };
            if !lit.is_empty() {
                out.push(Piece::Lit(std::mem::take(&mut lit)));
            }
            out.push(Piece::Ref(segs));
            rest = &r[end + 1..];
        } else {
            let c = rest.chars().next().unwrap_or_default();
            lit.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    if !lit.is_empty() {
        out.push(Piece::Lit(lit));
    }
    Ok(out)
}

/// パスを字句的に正規化する(`./a//b/../c` → `a/c`)。
pub fn normalize_path(p: &str) -> String {
    let absolute = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for comp in p.split('/') {
        match comp {
            "" | "." => {}
            ".." => match parts.last() {
                Some(&last) if last != ".." => {
                    parts.pop();
                }
                _ if absolute => {}
                _ => parts.push(".."),
            },
            c => parts.push(c),
        }
    }
    let joined = parts.join("/");
    if absolute {
        format!("/{joined}")
    } else if joined.is_empty() {
        ".".into()
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(is_ident("freq") && is_ident("cpu2") && is_ident("a_b"));
        assert!(!is_ident("Freq") && !is_ident("2x") && !is_ident("a.b") && !is_ident(""));
        assert!(is_keyword_shaped("Target") && is_keyword_shaped("As"));
        assert!(!is_keyword_shaped("CC") && !is_keyword_shaped("cc") && !is_keyword_shaped("A"));
        assert!(is_env_key("LM_LICENSE_FILE") && !is_env_key("1X"));
    }

    #[test]
    fn templates() {
        assert_eq!(
            parse_template("cc ${flags} -o ${a.out} $HOME $$ $${f%.v}").unwrap(),
            vec![
                Piece::Lit("cc ".into()),
                Piece::Ref(vec!["flags".into()]),
                Piece::Lit(" -o ".into()),
                Piece::Ref(vec!["a".into(), "out".into()]),
                Piece::Lit(" $HOME $$ ${f%.v}".into()),
            ]
        );
        assert_eq!(
            parse_template("$Env{HOME}/x $$Env{Y}").unwrap(),
            vec![Piece::Env("HOME".into()), Piece::Lit("/x $Env{Y}".into())]
        );
        assert!(parse_template("$Env{a b}").is_err());
        let e = parse_template("${f%.v}").unwrap_err();
        assert!(e.hint.unwrap().contains("$${f%.v}"));
        assert!(parse_template("${open").is_err());
        assert!(parse_template("${Upper}").is_err());
    }

    #[test]
    fn paths() {
        assert_eq!(normalize_path("./a//b/../c"), "a/c");
        assert_eq!(normalize_path("../x"), "../x");
        assert_eq!(normalize_path("/a/../../b"), "/b");
    }
}
