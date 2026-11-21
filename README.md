# flow-manager (`fm`)

フロー管理ツール。Ninja のように記述を一度コンパイルしてから実行し、Shake のように内容ハッシュで
再実行を判断し、FlowTracer のように実行中のツールを監視して依存の漏れを見つける。
EDA のような長時間・多段のフローを、会社の Linux サーバー上で回すことを想定している。

```text
Flowfile ──fm build──▶ .fm/graph(人が読める中間表現)
                                  │
       fm tui / fm run ──依頼──▶ セッション(裏で動くエンジン)──▶ ジョブ(サンドボックス内で並列実行)
                                  │
       fm status / fm log / fm stats / fm gui / fm mcp
```

## 特徴

- **内容で判定する再実行**: まず mtime とサイズを見て、変わっていれば内容のハッシュ(BLAKE3)を比べる。
  touch や同じ内容での上書きでは再実行しない。上流が作り直しても出力が同じなら下流は止まる(early cutoff)。
  コマンド・環境変数・宣言が変われば再実行する。
- **2 段構成**: `fm build` が Flowfile を評価して `.fm/graph` に書き出し、`fm run` などはそれを読む。
  記述を直したのに `fm build` を忘れていれば警告する(勝手には作り直さない)。
- **サンドボックスが標準**: 各ジョブはユーザー名前空間とマウント名前空間の中で動き、書けるのは
  ワークディレクトリ・ジョブ専用の /tmp・/dev/shm だけ。root 権限も bwrap も要らない。
- **実行時の監視と `fm complete`**: ptrace でファイル操作を記録し、宣言していないのに読んだファイルを
  すぐに再実行の判定に使う。記述への追加は `fm complete` が提案する。初回から完璧な記述は要らない。
- **ManagedTarget**: 途中結果(ログのエラー・終了コード・生成ファイル)を見て、実行時にグラフを伸ばす。
- **条件(バリアント)**: 変数を差し替えた条件ごとに、同じパスで別のデータを扱う(overlayfs)。
- **SSH が切れても止まらない**: ジョブは裏で動くセッションの中で実行する。`fm tui` を開き直せば続きから見られる。
- **入力待ちを確実に知らせる**: ジョブの標準入力は fm が握る疑似端末。ジョブがそこを読んで止まったことを
  `/proc` で確かめたときだけ「入力待ち」とし、すぐに知らせる(出力の文字列からは推測しない)。
  入力は `fm tui` から送る。出力が 1 時間変わらなければ、入力待ちかどうかに関係なく警告する。
- **管理は TUI、可視化は GUI**: `fm tui` で状態・ログ・入力・シェル・操作。`fm gui` は依存グラフとタイムライン。
- **成否は終了コードだけで決める**: ログの中身を見て失敗と判断することはしない。それ以上の検査がしたければ、
  検査するターゲット(ManagedTarget など)を書く。
- **失敗したら、その先だけ止める**: 失敗したジョブに依存するジョブは実行しない。依存しない別の木はそのまま進む。
  全部止めたいときは TUI の `S` か、`fm run` の Ctrl-C。
- **データはすべてテキスト**: 中間表現・状態・履歴・ログは、そのまま開いても読める。

## 必要なもの

- Linux(x86_64 で監視が使える。ほかのアーキテクチャでは監視なしで動く)
- サンドボックスには非特権のユーザー名前空間が必要(`unshare -Ur true` が通れば使える)。
  使えない環境では警告を出して、隔離なしで実行する。
- GUI には X11 か Wayland(SSH 越しなら `ssh -X` や VNC)

## インストール

```bash
cargo build --release
```

```bash
cp target/release/fm target/release/fm-gui ~/.local/bin/
```

`fm gui` は `fm` と同じディレクトリの `fm-gui` を起動する。

## 使い方

サンプルは 2 つある。

- `examples/c-app`: C の共通ライブラリ(`common`)と 2 つのプログラム(`stats`・`words`)を gcc でビルドし、
  bash のスクリプトで組み合わせて実行し、結果を確かめる(まずはこちら)。
  - `.c` → `.o` を 1 ファイル 1 ジョブで並列に作り、`ar` でライブラリにまとめ、リンクする。
  - プロジェクトごとに `Namespace` で分ける(TUI でも段になる)。コンパイルの規則は `rules/c.flow` を
    `Namespace c:` に `Source` している。
  - `#include` したヘッダーは書かなくてよい。監視がコンパイラの読んだファイルを記録して判定に使うので、
    ヘッダーを変えると、それを読んだ `.o` だけを作り直す(`-MD` の依存ファイルは要らない。
    `fm complete` はヘッダーを Input に足すよう提案するが、足さなくても判定には使われている)。
- `examples/chip`: 回路設計の流れ(合成 → タイミング違反の処理 → 結合)を、シェルの「ふり」で再現したもの。
  ManagedTarget(実行時にジョブを作る)、Pool、Variant の例。

```bash
cd examples/c-app
```

```bash
fm tui
```

| コマンド | 内容 |
|---|---|
| `fm tui` | ジョブの管理と制御の画面(下の「TUI」) |
| `fm build` | Flowfile を評価して `.fm/graph` を書く |
| `fm run [TARGET…]` | 実行計画を示し、確認してから実行する。出力は行単位で流し、最後にサマリーを出す(スクリプト・CI 向け) |
| `fm status [TARGET…]` | 状態を階層で表示する(実行中ならその状況) |
| `fm log TARGET` | ジョブのログ(`--run ID` で過去の実行) |
| `fm stats` | 所要時間・失敗回数の集計、namespace ごとの合計 |
| `fm complete` | 監視で見つけた宣言漏れを Flowfile に追加する(`-n` で表示だけ) |
| `fm lint` / `fm fmt` | 記述の検査 / 整形(`--check`) |
| `fm variants` | 条件の一覧と最新の結果 |
| `fm gui` | 依存グラフとタイムラインの表示(操作は TUI で行う) |
| `fm mcp` | AI クライアント向けの MCP サーバー |

`fm run` のおもなオプション: `-j N`(同時実行数、既定は CPU 数)、
`-n`(実行せずに計画だけ表示)、`-F`(指定したターゲットを、最新でもやり直す)、
`-y`(確認しない)、`--no-sandbox`、`--no-trace`。
全サブコマンド共通: `-C DIR`、`--variant NAME`、`-q`、`-v`、`--color`。

端末でなく `-y` もない場合、`fm run` は実行しない(CI では `-y` を付ける)。

ターゲットはグロブでも指定できる。`*` は名前の区切り 1 つ分、`**` は何段でも
(例: `fm run 'chip.*.synth'`、`fm run 'chip.**.sta'`)。シェルが展開しないよう引用符で囲む。
名前を指定すると、その配下もすべて対象になる。

## セッション

実行は、ワークディレクトリごとに 1 つ裏で動くセッションが行う。`fm run` や `fm tui` が必要なときに
自動で立ち上げ、実行中のものも待っているものもなくなったら自分で終了する。

- `fm run` の端末が閉じても(SSH が切れても)、ジョブはセッションの中で続く。Ctrl-C は「止める」指示として伝わる
- 実行の依頼が重なったら、順番に処理する
- サーバー自体が落ちた場合も、状態はファイルに残っている。もう一度実行すれば、完了したジョブは
  内容ハッシュで判定してとばし、残りから再開する

## TUI

```text
╭ jobs · run 20261121-093351 · ● 1 ───────────╮  Console (c)   Job detail (d)   Params (p)   Shell (t)   Help (h)
│job                   │  started │       took││╭ console: chip.fpu ──────────────────────╮
│──────────────────────┼──────────┼───────────││ synthesizing fpu at 500 MHz             │
│▾ ◓ chip              │          │        2/6││ Password: █                             │
│    ✔ lint            │ 09:33:51 │       0:00││                                         │
│    ⌨ fpu             │ 09:33:51 │       1:12││                                         │
│    ○ top             │          │           ││                                         │
╭ notices (1) ────────────────────────────────╮│                                         │
│⌨ chip.fpu is waiting for input              ││                                         │
╰─────────────────────────────────────────────╯╰─────────────────────────────────────────╯
 ● running  Run (r)  Reload (R)  Stop job (s)  Stop all (S)  Quit (q)  More… (m)
```

- **左上**: ジョブの階層。状態(○ 依存待ち、◌ 順番待ち、回転 実行中、⌨ 点滅 入力待ち、✔ 完了、暗い ✔ 最新で実行不要、
  ✘ 失敗、⊘ 上流の失敗で中止、↻ 前の結果のあとで入力・コマンドが変わった(上流が動くものも含む。次の実行で動く)。
  記号に加えて色と行の明るさでも区別する。凡例は Help タブ。1 つのジョブには 1 つの状態だけを出し、
  入力待ち > 失敗・停止 > 実行中 > 順番待ち > 依存待ち > 中止 > ↻ > 未実行 > 完了 > 最新 の順に優先する。
  ↻ は前回成功したものにだけ付く。階層の行には、配下でいちばん優先されるものを出す)・
  開始時刻・所要時間(罫線で区切った表)。配下が全部成功した階層は畳む(最上位は畳まない)。↑↓ で選び、←→ / Enter で開閉
  - ↻ を確かめ直すのは、起動時・TUI でファイルを編集して閉じた直後・実行前の確認のとき・実行の後と、
    `R`(Reload)を押したとき。ファイルを見張り続けることはしない。TUI の外で変えたら `R` を押す。
    Reload は Flowfile が変わっていれば `fm build` もやり直す
- **左下**: お知らせ(失敗・入力待ち・長い沈黙・ManagedTarget が生成した子・記述の更新)。
  クリックするか、Tab で移って Enter を押すと、そのジョブに飛ぶ。`c` で消す。同じ知らせは重ねない
- **右(タブ)**:
  - `c` Console: 選んだジョブの端末。出力を見る(ホイールか `[` `]` で遡る)。右ペインをクリックするか `i` で、
    そのジョブの標準入力に打てる。入力待ちのお知らせから飛ぶと、最初から打てる状態で開く
  - `d` Job detail: 選んだジョブの中身(種類・依存・入出力・Env・展開済みの Run)。namespace を選ぶと、その変数と配下のジョブ
    - Input をクリックすると `$VISUAL` / `$EDITOR`(なければ `vi`)で、Output は `$PAGER`(なければ `less`)で開く。
    - `e` か「defined at」のクリックで、ジョブを定義している行をエディタで開く(`+行番号` を渡す)。閉じると `fm build` をやり直す。
  - `p` Params: フローで使う値の表(種類・名前・値・定義の場所)。ジョブを選ぶと、そのジョブが使う変数・自分の
    Enable の引数・効いている Template の既定値だけ、namespace を選ぶとその中の値だけを出す(`a` で全部と切り替え)。
    名前は `${...}` で参照するときと同じ(`chip.alu.module` など)。Enter で書き換え、もう一度 Enter で確定すると、
    Flowfile の該当箇所の値だけを置き換えて(インデントとコメントはそのまま)`fm build` をやり直す。Esc で取り消し
  - `t` Shell: 普通のシェル(ここで `fm` コマンドも打てる)
  - `h` Help: 状態の記号の凡例とキー操作の一覧
  - 打っている状態から抜けるのは Ctrl-O
- **下(コマンド)**: よく使う `r` 選んだものを実行、`R` 読み直す(Reload)、`s` 選んだジョブを止める、`S` 実行全体を止める、`q` 閉じる。
  ほかのコマンドは `m`(More…)のメニューにある: `a` 全部を実行、`F` 選んだものを最新でもやり直す
  (乱数で結果が変わるジョブなど。依存先は普通に判定する)、`f` 失敗したものだけ。どのキーもメニューを開かずに直接使える。
  実行はどれも、最新のものは飛ばす。
- **実行前の確認**: 動くジョブを namespace ごとにまとめて(`chip  4 of 6: alu, fpu, …`)、動く元になった変更
  (`chip.alu: input src/alu.v changed` など)と一緒に出す。設定は同時に実行する数(`-j`)だけで、既定は CPU 数。
  `-` / `+` のボタンかキーで変えると、TUI を閉じるまで覚えておく。`Run (y)` か Enter で実行、`Cancel (Esc)` で取り消し
- 右のペインはホイールか `[` / `]` でスクロールする。Job detail と Help は、入りきらないと題に「lines 11-30 of 33」のように位置が出る。
- 左右の境界はドラッグで動かせる。`q` で閉じても、実行は裏で続く

## Flowfile

```text
cc = gcc                                  # 変数(単一代入。同じ名前を 2 回定義するとエラー)
Pool lic = 2                              # 同時に 2 つまで

Namespace chip:                           # スコープ。何度でも開き直せる
    freq = 500

    Template synth                        # Enable で実体化する定義
        Param
            module
            effort = medium               # 既定値
        Pool lic
        Input
            rtl = src/${module}.v
        Output
            net = out/${module}.v
        Env
            LM_LICENSE_FILE = $Env{LM_LICENSE_FILE}
        Run
            yosys -D FREQ=${freq} -p "read ${rtl}; synth; write ${net}"

    Enable synth module=alu As alu        # 実体 chip.alu
    Enable synth module=fpu As fpu

    Target top                            # 書けば常に有効
        Input
            alu = ${alu.net}              # 他ターゲットの出力を参照すると依存になる
            fpu = ${chip.fpu.net}
        Run
            ./scripts/top.sh ${alu} ${fpu}

Variant slow                              # fm --variant slow …
    chip.freq = 300
```

### 規則

- **予約語**は大文字 + 小文字で始まる語(`Namespace` `Target` `Template` `ManagedTarget`
  `ManagedTemplate` `Enable` `As` `Param` `Input` `Output` `Env` `Run` `Source` `Pool` `Priority`
  `Variant`)。この形の語は予約語専用。
- **名前**(変数・ターゲット・namespace)は小文字・数字・`_` だけ(`[a-z][a-z0-9_]*`)。
  同じ階層で namespace・変数・ターゲットの名前は重複できない。
- **参照**は `${name}` だけ。`$var` はシェルにそのまま渡る(Make のように `$$` と書く必要はない)。
  シェルに `${…}` を渡したいときは `$${…}`。
- **名前解決**: `${a.b.c}` の先頭 `a` を内側のスコープから外側へ探し、残りはその中を辿る。
  ドット付きの先頭は namespace かターゲットにだけ一致する。
- **環境変数**は `$Env{NAME}`: ターゲットの Env ブロック、なければ `fm build` 時の環境。
  参照した環境変数が変わると「`fm build` が必要」と警告する(値そのものは保存しない)。
- **ブロック**(`Param` `Input` `Output` `Env` `Run`)は各ターゲットに 1 回まで。推奨順に並べる
  (`fm fmt` が並べ替える)。`Param` は Template にだけ書ける。
- **Run** は 1 つのスクリプトとして `bash` で実行し、最初から `set -euo pipefail` が効いている
  (途中の行の失敗・未定義のシェル変数・パイプの途中の失敗で止まる)。成否は終了コードで決まる。
  標準入力と制御端末は fm が握る疑似端末(`/dev/tty` を直接読むツールも、入力待ちを検出できる)。
  標準出力と標準エラーはパイプで、ログに制御文字は混ざらない。
- **親子ジョブ**: Target の中に Target を書くと、親は子が全部終わってから完了する。
  親を参照すれば子を全部待ち、子を参照すればその子だけ待つ。
- **実行順**: 実行可能になったものは同時に始める。`-j` やプールで枠が足りないときは
  `Priority` の大きいもの → 記述に書いた順。表示順はトポロジカル順(同順位は書いた順)。
- **`Source path`** で別のファイルを、書いた場所の namespace に読み込む(同じファイルは 1 回まで)。
- 宣言した出力のディレクトリは fm が作る。出力はワークディレクトリの中に限る。

## ManagedTarget(実行時のグラフ拡張)

```text
ManagedTarget timing
    Input
        logs = ${alu.log} ${fpu.log}
    Run
        for m in $(grep -h '^ERROR timing' ${logs} | awk '{print $3}'); do
            Enable fix module=$m As $m          # Run の中でも同じ書き方
        done
    Template fix                                # 候補(普通の構文で書くので fm build で検査できる)
        Param
            module
        Output
            eco = out/${module}.eco
        Run
            make_eco ${module} > ${eco}
```

- Run の中でだけ `Enable` コマンドが使える(ManagedTarget の外には存在しない。Flowfile の
  他の Run に書くと `fm build` がエラーにする)。
- 普通のターゲットと同じく、上流が失敗したら実行しない。失敗の内容を見て処理を変えたいなら、
  上流は失敗のログを書いて終了コード 0 で終わり、そのログを Input に指定する。
- 生成した子は毎回作り直す(子自体は普通のハッシュ判定を受ける)。下流は子が全部終わるまで待つ。
- 入れ子(ManagedTemplate)は 8 段まで。生成した子は `.fm/runs/<id>/managed/` に残る。
- 上流の結果を調べるには、普通に `fm status` や `fm log` を使う。

## サンドボックスと監視

- 書き込めるのはワークディレクトリ、ジョブ専用の /tmp、/dev/shm だけ。$HOME を含め、ほかはすべて
  読み取り専用になる。ネットワークは制限しない(ライセンスサーバーなど)。
- 監視(x86_64)は、成功した `open`・`creat`・`rename`・`unlink`・`mkdir`・`link`・`truncate`・
  `execve` などを記録する。ワークディレクトリ内で宣言されていない読み込みは、すぐに次回の判定に使う。
- 宣言漏れは `.fm/suggestions.jsonl` に貯まり、`fm complete` が `Input` / `Output` に足す
  (Template の実体は、引数に依存しうるので手で直すよう案内する)。

## 条件(バリアント)

`fm --variant slow run` は、ワークディレクトリに overlayfs を重ねた中でジョブを実行する。上位層は
`$XDG_DATA_HOME/fm/variants/` の下に置く(overlayfs は層が重なることを許さないため)。
条件ごとに中間表現・状態・履歴が分かれ、同じパスの出力が条件ごとに別に保たれる。

## GUI

`fm gui` で開く。

- **Graph**: 依存グラフ(namespace の枠つき)。状態で色分けし、ドラッグとホイールで移動・拡大する。
- **Timeline**: ジョブごとの実行区間と、同時実行数の推移。並列度が落ちている区間が分かる。
- 左に階層、下に選んだジョブの詳細とログ。実行中ならセッションにつながり、変化をそのまま映す。
- 表示専用。実行・停止・入力は `fm tui` で行う。

## AI 連携(MCP)

fm は API キーを持たない。普段使っている AI クライアントから fm に接続する。

```bash
claude mcp add fm -- fm -C /path/to/project mcp
```

読み取り専用の道具: `graph`・`status`・`log`・`undeclared`(監視で見つけた宣言漏れ)・
`flowfile`・`lint`・`stats`。たとえば「個別に足された `.c` を `src/*.c` にまとめて」と頼むと、
AI が `undeclared` と `flowfile` を読んで Flowfile を直せる。

## `.fm/` の中身

| パス | 内容 |
|---|---|
| `graph` | 中間表現(`fm build` が書く) |
| `state.jsonl` | 各ターゲットの前回成功時の記録(ハッシュ) |
| `runs/<id>/` | 実行ごとの `jobs.jsonl`・`summary.json`・`logs/`・`managed/`・`trace/` |
| `suggestions.jsonl` | 監視で見つけた宣言漏れ |
| `run.sock` | セッションへの接続口(パスが長すぎるときは `$XDG_RUNTIME_DIR` に置く) |
| `session.log` | セッション自身のエラー出力 |
| `variants/<name>/` | 条件ごとの graph・state・runs |

## 制限

- 監視は ptrace なので、システムコールの多いジョブ(小さなコンパイルを大量に回すなど)は遅くなる。
  気になる場合は `--no-trace`。
- $HOME が読み取り専用になるので、ホームに書き込むツールはサンドボックス内で失敗する。
  その場合は `--no-sandbox`(条件の実行には使えない)。
- スクリプトが ssh で他のサーバーに投げた処理は監視できない。ssh 先の入力待ちも検出できない
  (入力は送れる。止まったままなら 1 時間の沈黙の警告で気づける)。
- 入力待ちの検出は x86_64 だけ。
- ManagedTarget は、入力・Run・候補が前回と同じなら判定のスクリプトを実行せず、前回の Enable の要求で子を作る。
  ログなどの入力が変われば判定をやり直す。
- ManagedTarget が生成した子は `fm status` に出ない(実行中の表示・TUI・GUI・履歴には出る)。

## ライセンス

次のどちらかを選んで利用できます。

- Apache License, Version 2.0([LICENSE-APACHE](LICENSE-APACHE))
- MIT License([LICENSE-MIT](LICENSE-MIT))

### コントリビューション

特に明示しない限り、あなたが本プロジェクトに意図的に提出したコントリビューションは、
Apache-2.0 ライセンスの定義に従い、追加の条件なしに上記のデュアルライセンスで提供されるものとします。
