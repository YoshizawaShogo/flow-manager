//! ライセンスの全文。ビルド済みの実行ファイルだけを受け取った人も確認できるよう、`fm` と `fm-gui` の
//! 両方に埋め込む。依存クレートの分は cargo-about で生成する(ルートの `about.toml` を参照)。

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LICENSE: &str = env!("CARGO_PKG_LICENSE");

const LICENSE_MIT: &str = include_str!("../../../LICENSE-MIT");
const LICENSE_APACHE: &str = include_str!("../../../LICENSE-APACHE");
const THIRD_PARTY_LICENSES: &str = include_str!("../../../THIRD-PARTY-LICENSES.txt");

/// `--version` の、名前に続く部分。
pub const VERSION_TEXT: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    "\nLicense: ",
    env!("CARGO_PKG_LICENSE"),
    " (run with --license for the full texts)"
);

/// `--license` の出力。`name` は実行ファイルの名前。
pub fn text(name: &str) -> String {
    format!(
        "\
{name} {VERSION} is licensed under either of

  * MIT License
  * Apache License, Version 2.0

at your option ({LICENSE}). Both license texts follow, and after them the
licenses of the third-party crates and fonts built into fm and fm-gui.

================================================================================
MIT License (LICENSE-MIT)
================================================================================

{LICENSE_MIT}
================================================================================
Apache License, Version 2.0 (LICENSE-APACHE)
================================================================================

{LICENSE_APACHE}

{THIRD_PARTY_LICENSES}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_our_licenses_and_those_of_what_is_built_in() {
        let t = text("fm");
        for want in [
            "Shogo Yoshizawa",
            "Apache License",
            "THIRD-PARTY LICENSES",
            // TUI・GUI の依存と、同梱のフォント。
            "- ratatui ",
            "- eframe ",
            "Source Foundry Authors",
            "BITSTREAM VERA LICENSE",
            "SIL Open Font License",
            "UBUNTU FONT LICENCE",
        ] {
            assert!(t.contains(want), "{want}");
        }
        // 自分たちのクレートは、第三者としては載せない。
        assert!(!THIRD_PARTY_LICENSES.contains("- fm-"));
        assert!(VERSION_TEXT.contains("--license"));
    }
}
