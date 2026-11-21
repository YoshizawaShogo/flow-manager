//! `fm` コマンドを実際に動かす通しのテスト。

use std::path::Path;
use std::process::{Command, Output};

fn fm(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fm"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .expect("run fm")
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn sandbox_available(dir: &Path) -> bool {
    Command::new(env!("CARGO_BIN_EXE_fm"))
        .args(["__sandbox", "--root"])
        .arg(dir)
        .arg("--probe")
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn build_run_and_status() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(d.join("in.txt"), "hello\n").unwrap();
    std::fs::write(
        d.join("Flowfile"),
        "\
Namespace demo:
    Target upper
        Input
            src = in.txt
        Output
            out = out/upper.txt
        Run
            tr a-z A-Z < ${src} > ${out}
",
    )
    .unwrap();
    let o = fm(d, &["run", "-y", "--no-sandbox"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        std::fs::read_to_string(d.join("out/upper.txt")).unwrap(),
        "HELLO\n"
    );

    let o = fm(d, &["run", "-y", "--no-sandbox"]);
    assert!(
        text(&o).contains("everything is up to date"),
        "{}",
        text(&o)
    );

    let o = fm(d, &["status"]);
    let t = text(&o);
    assert!(
        t.contains("demo/") && t.contains("upper") && t.contains("up to date"),
        "{t}"
    );

    // 確認なしでは端末がないので実行しない。
    std::fs::write(d.join("in.txt"), "changed\n").unwrap();
    let o = fm(d, &["run", "--no-sandbox"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("pass -y/--yes"), "{}", text(&o));

    let o = fm(d, &["log", "demo.upper"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = fm(d, &["stats"]);
    assert!(text(&o).contains("demo.upper"), "{}", text(&o));
}

#[test]
fn sandbox_blocks_outside_writes_and_complete_adds_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    if !sandbox_available(d) {
        eprintln!("skipping: unprivileged user namespaces are not available here");
        return;
    }
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("escaped.txt");
    std::fs::write(d.join("top.v"), "`include \"defs.vh\"\n").unwrap();
    std::fs::write(d.join("defs.vh"), "`define W 8\n").unwrap();
    std::fs::write(
        d.join("Flowfile"),
        format!(
            "\
Target synth
    Input
        rtl = top.v
    Output
        net = net.txt
    Run
        cat ${{rtl}} defs.vh > ${{net}}
Target escape
    Run
        echo x > {}
",
            target.display()
        ),
    )
    .unwrap();
    let o = fm(d, &["run", "-y", "synth"]);
    assert!(o.status.success(), "{}", text(&o));
    // 宣言していない読み込みは、知らせるだけ。
    assert!(
        text(&o).contains("read 1 file(s) not declared as inputs"),
        "{}",
        text(&o)
    );
    let o = fm(d, &["run", "-y", "escape"]);
    assert!(!o.status.success(), "{}", text(&o));
    assert!(!target.exists());

    // 宣言していない defs.vh を変えても、判定には使わない(fm は提案するだけ)。
    std::fs::write(d.join("defs.vh"), "`define W 16\n").unwrap();
    let o = fm(d, &["run", "-y", "synth"]);
    assert!(text(&o).contains("up to date"), "{}", text(&o));

    // 提案を取り込むと、普通の入力として判定に入る。
    let o = fm(d, &["complete", "-y"]);
    assert!(o.status.success(), "{}", text(&o));
    let flow = std::fs::read_to_string(d.join("Flowfile")).unwrap();
    assert!(flow.contains("defs = defs.vh"), "{flow}");
    let o = fm(d, &["build"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = fm(d, &["run", "-y", "synth"]);
    assert!(text(&o).contains("✔ synth"), "{}", text(&o));
    std::fs::write(d.join("defs.vh"), "`define W 32\n").unwrap();
    let o = fm(d, &["run", "-y", "synth"]);
    assert!(text(&o).contains("✔ synth"), "{}", text(&o));
}

#[test]
fn managed_target_uses_enable_command() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    std::fs::write(
        d.join("Flowfile"),
        "\
ManagedTarget gen
    Run
        for m in a b; do
            Enable item name=$m As $m
        done
    Template item
        Param
            name: Str
        Output
            o = items/${name}.txt
        Run
            echo ${name} > ${o}
Target outside
    Run
        Enable item name=x As x
",
    )
    .unwrap();
    // ManagedTarget 以外で Enable を使うと fm build で止まる。
    let o = fm(d, &["build"]);
    assert!(!o.status.success());
    assert!(
        text(&o).contains("only be used in the Run block of a managed"),
        "{}",
        text(&o)
    );

    let flow = std::fs::read_to_string(d.join("Flowfile")).unwrap();
    let flow = flow.split("Target outside").next().unwrap().to_string();
    std::fs::write(d.join("Flowfile"), flow).unwrap();
    let o = fm(d, &["run", "-y", "--no-sandbox"]);
    assert!(o.status.success(), "{}", text(&o));
    assert_eq!(
        std::fs::read_to_string(d.join("items/a.txt")).unwrap(),
        "a\n"
    );
    assert_eq!(
        std::fs::read_to_string(d.join("items/b.txt")).unwrap(),
        "b\n"
    );

    // ManagedTarget の外には Enable コマンドはない。
    let o = Command::new("sh")
        .arg("-c")
        .arg("command -v Enable")
        .output()
        .unwrap();
    assert!(!o.status.success());
}

#[test]
fn variants_see_their_own_files_at_the_same_paths() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    if !sandbox_available(d) {
        eprintln!("skipping: unprivileged user namespaces are not available here");
        return;
    }
    let data = tempfile::tempdir().unwrap();
    std::fs::write(
        d.join("Flowfile"),
        "\
freq: Str = 500
Target synth
    Output
        rpt = out/rpt.txt
    Run
        echo ${freq} > ${rpt}
Variant slow
    freq = 300
",
    )
    .unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fm"))
            .args(args)
            .current_dir(d)
            .env("NO_COLOR", "1")
            .env("XDG_DATA_HOME", data.path())
            .output()
            .unwrap()
    };
    let o = run(&["run", "-y"]);
    assert!(o.status.success(), "{}", text(&o));
    let o = run(&["--variant", "slow", "run", "-y"]);
    assert!(o.status.success(), "{}", text(&o));
    // 既定の実行の結果は変わらず、条件の結果は別の層にある。
    assert_eq!(
        std::fs::read_to_string(d.join("out/rpt.txt")).unwrap(),
        "500\n"
    );
    let o = run(&["--variant", "slow", "run", "-y"]);
    assert!(
        text(&o).contains("everything is up to date"),
        "{}",
        text(&o)
    );
    let o = run(&["variants"]);
    assert!(text(&o).contains("slow"), "{}", text(&o));
    let o = run(&["--variant", "nope", "build"]);
    assert!(!o.status.success());
    assert!(text(&o).contains("defined variants: slow"), "{}", text(&o));
}
