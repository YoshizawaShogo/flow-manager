//! Flowfile への機械的な追記(`fm complete` 用)。書式やコメントは崩さない。

/// 識別子として使える名前をパスから作る(`src/util.v` → `util`)。`taken` と重ならないようにする。
pub fn name_for_path(path: &str, taken: &[String]) -> String {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    let mut base: String = stem
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                c
            } else {
                '_'
            }
        })
        .collect();
    base = base.trim_matches('_').to_string();
    if base.is_empty() || !base.starts_with(|c: char| c.is_ascii_lowercase()) {
        base = format!("f_{base}");
    }
    if !taken.contains(&base) {
        return base;
    }
    let ext: String = file
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    let mut cand = if ext.is_empty() {
        format!("{base}_2")
    } else {
        format!("{base}_{ext}")
    };
    let mut n = 2;
    while taken.contains(&cand) {
        n += 1;
        cand = format!("{base}_{n}");
    }
    cand
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn is_content(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && !t.starts_with('#')
}

/// `header_line`(1 始まり)のターゲットの `block`(`Input` / `Output`)に `name = path` を足す。
/// ブロックがなければ作る。
pub fn add_to_block(
    text: &str,
    header_line: usize,
    block: &str,
    items: &[(String, String)],
) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let h = header_line
        .checked_sub(1)
        .filter(|&h| h < lines.len())
        .ok_or("target line is out of range")?;
    let header_indent = indent(lines[h]);
    let mut body_indent = None;
    let mut end = lines.len();
    let mut block_line = None;
    let mut input_end = None;
    let mut i = h + 1;
    while i < lines.len() {
        let l = lines[i];
        if is_content(l) {
            let ind = indent(l);
            if ind <= header_indent {
                end = i;
                break;
            }
            let bi = *body_indent.get_or_insert(ind);
            if ind == bi {
                if l.trim() == block {
                    block_line = Some(i);
                }
                if l.trim() == "Input" {
                    input_end = Some(block_end(&lines, i, bi));
                }
            }
        }
        i += 1;
    }
    let _ = end;
    let body_indent = body_indent.unwrap_or(header_indent + 4);
    let mut out: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    match block_line {
        Some(b) => {
            let last = block_end(&lines, b, body_indent);
            let item_indent = (b + 1..last)
                .find(|&k| is_content(lines[k]))
                .map_or(body_indent + 4, |k| indent(lines[k]));
            let new: Vec<String> = items
                .iter()
                .map(|(n, p)| format!("{}{n} = {p}", " ".repeat(item_indent)))
                .collect();
            out.splice(last..last, new);
        }
        None => {
            let at = if block == "Output" {
                input_end.unwrap_or(h + 1)
            } else {
                h + 1
            };
            let mut new = vec![format!("{}{block}", " ".repeat(body_indent))];
            new.extend(
                items
                    .iter()
                    .map(|(n, p)| format!("{}{n} = {p}", " ".repeat(body_indent + 4))),
            );
            out.splice(at..at, new);
        }
    }
    let mut s = out.join("\n");
    if text.ends_with('\n') {
        s.push('\n');
    }
    Ok(s)
}

/// `start` 行のブロックの中身が終わる位置(次の行番号)。
fn block_end(lines: &[&str], start: usize, block_indent: usize) -> usize {
    let mut last = start + 1;
    let mut k = start + 1;
    while k < lines.len() {
        if is_content(lines[k]) {
            if indent(lines[k]) <= block_indent {
                break;
            }
            last = k + 1;
        }
        k += 1;
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(name_for_path("src/util.v", &[]), "util");
        assert_eq!(name_for_path("src/util.v", &["util".into()]), "util_v");
        assert_eq!(name_for_path("2fast.tcl", &[]), "f_2fast");
        assert_eq!(name_for_path("My-File.H", &[]), "my_file");
    }

    #[test]
    fn adds_to_existing_and_new_blocks() {
        let src = "\
Target a
    # comment
    Input
        rtl = a.v
    Run
        cat a.v
Target b
    Run
        true
";
        let out = add_to_block(src, 1, "Input", &[("inc".into(), "inc.vh".into())]).unwrap();
        assert!(
            out.contains("        rtl = a.v\n        inc = inc.vh\n    Run"),
            "{out}"
        );
        let out = add_to_block(&out, 8, "Input", &[("x".into(), "x.txt".into())]).unwrap();
        assert!(
            out.contains("Target b\n    Input\n        x = x.txt\n    Run"),
            "{out}"
        );
        let out = add_to_block(src, 1, "Output", &[("log".into(), "a.log".into())]).unwrap();
        assert!(
            out.contains("        rtl = a.v\n    Output\n        log = a.log\n    Run"),
            "{out}"
        );
    }
}
