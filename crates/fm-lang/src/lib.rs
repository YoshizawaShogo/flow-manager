//! Flowfile 言語の処理系。
//!
//! - [`parse`]: 構文解析(インデントによるブロック構造、`Source` による読み込み)
//! - [`eval`]: 名前解決・Template の実体化・値の展開・依存の解決 → [`fm_graph::Graph`]
//! - [`eval::instantiate`]: 実行時に ManagedTarget の候補を実体化する

pub mod diag;
pub mod edit;
pub mod eval;
pub mod format;
pub mod params;
pub mod parse;
pub mod print;
pub mod types;
pub mod value;

pub use diag::{Diag, Loc, Severity};
pub use eval::{
    BuildOutput, EnableRequest, Instantiated, build, build_from, instantiate, variants,
};

/// 内容のハッシュ(BLAKE3、16 進)。中間表現の `source` 行などに使う。
pub fn hash_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// `root` からの相対パターン `pattern` に一致するファイル(相対パス、整列済み)。
pub fn glob_files(root: &std::path::Path, pattern: &str) -> Result<Vec<String>, String> {
    let full = root.join(pattern);
    let entries = glob::glob(&full.to_string_lossy()).map_err(|e| e.to_string())?;
    let mut matched: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|p| {
            p.strip_prefix(root)
                .ok()
                .map(|r| r.to_string_lossy().into_owned())
        })
        .collect();
    matched.sort();
    Ok(matched)
}

/// グロブの展開結果のハッシュ。中間表現の `glob` 行と比べてファイルの増減を検出する。
pub fn glob_hash(root: &std::path::Path, pattern: &str) -> String {
    let matched = glob_files(root, pattern).unwrap_or_default();
    hash_hex(matched.join("\n").as_bytes())
}

/// `Enable` コマンド(実行時)の引数を解析する。
pub fn parse_enable_args(args: &[String]) -> Result<EnableRequest, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (template, args, name) = parse::parse_enable_words(&words)?;
    if template.len() != 1 {
        return Err(
            "at run time, Enable takes the name of a candidate written inside the managed target"
                .into(),
        );
    }
    Ok(EnableRequest {
        template: template.into_iter().next().unwrap_or_default(),
        args,
        name,
    })
}
