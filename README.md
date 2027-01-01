# flow-manager (`fm`)

長時間・多段のフロー(EDA など)を Linux サーバーで回すための、フロー管理ツール。
記述(Flowfile)を一度コンパイルしてから実行し、入力・コマンド・パラメータの中身が変わったジョブだけを
再実行する。ジョブは裏のセッションで動くので、SSH が切れても止まらない。

```text
Flowfile ──fm build──▶ .fm/graph(人が読める中間表現)
                                  │
       fm tui / fm run ──依頼──▶ セッション(裏で動くエンジン)──▶ ジョブ(サンドボックス内で並列実行)
                                  │
       fm status / fm log / fm stats / fm gui / fm mcp
```

設計の考え方と、Flowfile・TUI・ブランチなどの詳しい説明は [DESIGN.md](DESIGN.md) にある。

## 必要なもの

- Linux(x86_64 で監視が使える。ほかのアーキテクチャでは監視なしで動く)
- サンドボックスには非特権のユーザー名前空間が必要(`unshare -Ur true` が通れば使える)。
  使えない環境では警告を出して、隔離なしで実行する。
- GUI には X11 か Wayland(SSH 越しなら `ssh -X` や VNC)

## ダウンロード

[Releases](https://github.com/YoshizawaShogo/flow-manager/releases) の `fm-linux-x86_64.tar.gz` に、`fm` と `fm-gui` が入っている
(Linux の x86_64 用)。GitHub Actions がこのリポジトリのソースから作っている。展開して、PATH の通った場所に 2 つとも置く。

```bash
tar xzf fm-linux-x86_64.tar.gz && install -Dm755 -t ~/.local/bin fm-linux-x86_64/fm fm-linux-x86_64/fm-gui
```

- `fm`: 静的にリンクしてあるので、Linux の版や glibc に左右されない。画面のないサーバーなら、これだけでよい。
- `fm-gui`: glibc 2.28 以降(RHEL 8・Ubuntu 20.04・Debian 10 など)と、OpenGL・X11 か Wayland のライブラリが要る。

ダウンロードしたものが同じファイルかは、Releases に一緒に置いてある `.sha256` で確かめる。

```bash
sha256sum -c fm-linux-x86_64.tar.gz.sha256
```

[GitHub CLI](https://cli.github.com/) があれば、このリポジトリで作られたものだという証明書も確かめられる。

```bash
gh attestation verify fm-linux-x86_64.tar.gz --repo YoshizawaShogo/flow-manager
```

新しい版を配るときは、`Cargo.toml` の `version` を上げてコミットし、同じ番号のタグ(`v0.1.0` など)を push する。
配るものは手元でも `scripts/package-release.sh` で作れる(`dist/` にできる。docker か podman が要る)。

## ソースからインストール

```bash
cargo install --locked --path crates/fm-cli
```

```bash
cargo install --locked --path crates/fm-gui
```

`~/.cargo/bin` に `fm` と `fm-gui` が入る(`fm gui` は `fm` と同じディレクトリの `fm-gui` を起動する)。
`cargo build --release` して `target/release/` の 2 つを PATH の通った場所に置いてもよい。

## 使い方

まずはサンプルを TUI で動かすのが早い(サンプルの中身は [DESIGN.md](DESIGN.md) の「サンプル」)。

```bash
cd examples/c-app
```

```bash
fm tui
```

| コマンド | 内容 |
|---|---|
| `fm tui` | ジョブの管理と制御の画面(詳しくは [DESIGN.md](DESIGN.md) の「TUI」) |
| `fm build` | Flowfile を評価して `.fm/graph` を書く |
| `fm run [TARGET…]` | 実行計画を示し、確認してから実行する。出力は行単位で流し、最後にサマリーを出す(スクリプト・CI 向け) |
| `fm status [TARGET…]` | 状態を階層で表示する(実行中ならその状況) |
| `fm log TARGET` | ジョブのログ(`--run ID` で過去の実行) |
| `fm stats` | 所要時間・失敗回数の集計、namespace ごとの合計 |
| `fm mark-changed TARGET…` | 次の実行で動くように印を付ける(今は実行しない。まだ宣言していない入力が変わったとき、結果を取り直したいとき) |
| `fm accept TARGET…` | 今のファイルの状態を、ジョブの前回の結果として記録し直す(実行しない。空白を足しただけ、など意味の変わらない変更のあとに) |
| `fm complete` | 監視で見つけた宣言漏れの提案を表示し(`-n`)、確認して Flowfile に追加する |
| `fm lint` / `fm fmt` | 記述の検査(存在しない入力も) / 整形(`--check`) |
| `fm variants` | 条件の一覧と最新の結果 |
| `fm gui` | 依存グラフ・タイムライン・ブランチの図を見て選ぶ(見るだけの画面。TUI の `g` で開くと、選んだものが TUI と連動する) |
| `fm mcp` | AI クライアント向けの MCP サーバー |
| `fm gitignore` | ジョブが作るものを Git で無視する設定を出す(`-w` で `.gitignore` に書く) |
| `fm branch` / `fm switch` / `fm merge` | ブランチ(詳しくは [DESIGN.md](DESIGN.md) の「ブランチ」) |

`fm run` のおもなオプション: `-j N`(同時実行数、既定は CPU 数)、
`-n`(実行せずに計画だけ表示)、`-F`(指定したターゲットを、最新でもやり直す)、
`-y`(確認しない)、`--no-sandbox`、`--no-trace`。
全サブコマンド共通: `-C DIR`、`--variant NAME`、`-q`、`-v`、`--color`。

端末でなく `-y` もない場合、`fm run` は実行しない(CI では `-y` を付ける)。

## ライセンス

次のどちらかを選んで利用できます。

- Apache License, Version 2.0([LICENSE-APACHE](LICENSE-APACHE))
- MIT License([LICENSE-MIT](LICENSE-MIT))

ビルド済みの実行ファイルを配っても受け取った人がライセンスを確認できるよう、`fm --license` と `fm-gui --license` で、
このプロジェクトのライセンス全文と、組み込まれている依存クレートとフォントのライセンス表記
([THIRD-PARTY-LICENSES.txt](THIRD-PARTY-LICENSES.txt))を表示する。

依存クレートの表記は [cargo-about](https://github.com/EmbarkStudios/cargo-about) で生成している
(設定は [about.toml](about.toml)、テンプレートは [about.hbs](about.hbs))。依存を更新したら再生成してコミットする。
古いままだと pre-push フックと CI が失敗する。

```bash
cargo install cargo-about --locked --features cli
```

```bash
cargo about generate --offline --locked --fail -o THIRD-PARTY-LICENSES.txt about.hbs
```

### コントリビューション

特に明示しない限り、あなたが本プロジェクトに意図的に提出したコントリビューションは、
Apache-2.0 ライセンスの定義に従い、追加の条件なしに上記のデュアルライセンスで提供されるものとします。
