use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fm_engine::events::{Event, JobStatus};
use fm_engine::{Bus, RunOptions, StateDb, Workspace, compile, execute, plan, prepare};

struct Env {
    _dir: tempfile::TempDir,
    ws: Workspace,
}

fn setup(flow: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Flowfile"), flow).unwrap();
    let ws = Workspace::find(dir.path(), None).unwrap();
    Env { _dir: dir, ws }
}

fn write(env: &Env, rel: &str, text: &str) {
    let p = env.ws.root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn read(env: &Env, rel: &str) -> String {
    std::fs::read_to_string(env.ws.root.join(rel)).unwrap_or_default()
}

/// 実行して、ジョブごとの最終状態を (名前, 状態) の列で返す。
fn run_with(env: &Env, targets: &[&str], opts: RunOptions) -> (bool, Vec<(String, JobStatus)>) {
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    let bus = Arc::new(Bus::default());
    let rx = bus.subscribe();
    let targets: Vec<String> = targets.iter().map(|s| s.to_string()).collect();
    let prepared = prepare(&env.ws).unwrap();
    let out = execute(
        &env.ws,
        graph,
        state,
        &targets,
        &opts,
        bus,
        prepared,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    let mut finished = Vec::new();
    for e in rx.try_iter() {
        if let Event::JobFinished { name, status, .. } = e {
            finished.push((name, status));
        }
    }
    (out.ok, finished)
}

fn run(env: &Env, targets: &[&str]) -> (bool, Vec<(String, JobStatus)>) {
    run_with(
        env,
        targets,
        RunOptions {
            jobs: 4,
            ..RunOptions::default()
        },
    )
}

fn status_of(results: &[(String, JobStatus)], name: &str) -> JobStatus {
    results
        .iter()
        .rev()
        .find(|(n, _)| n == name)
        .map(|(_, s)| *s)
        .unwrap_or_else(|| panic!("no result for {name}: {results:?}"))
}

const CHAIN: &str = "\
Target gen
    Input
        src = in.txt
    Output
        out = gen.txt
    Run
        tr a-z A-Z < ${src} | cut -c1 > ${out}
        echo gen >> runs.log
Target app
    Input
        g = ${gen.out}
    Output
        out = app.txt
    Run
        cat ${g} ${g} > ${out}
        echo app >> runs.log
";

#[test]
fn reruns_only_what_changed_with_early_cutoff() {
    let env = setup(CHAIN);
    write(&env, "in.txt", "abc\n");
    let (ok, r) = run(&env, &[]);
    assert!(ok);
    assert_eq!(status_of(&r, "gen"), JobStatus::Ok);
    assert_eq!(status_of(&r, "app"), JobStatus::Ok);
    assert_eq!(read(&env, "app.txt"), "A\nA\n");

    // 何も変わっていなければ実行しない。
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "gen"), JobStatus::UpToDate);
    assert_eq!(status_of(&r, "app"), JobStatus::UpToDate);

    // 同じ内容で書き直しても実行しない(mtime ではなく内容で判定)。
    write(&env, "in.txt", "abc\n");
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "gen"), JobStatus::UpToDate);

    // 入力は変わったが gen の出力は同じ("A")→ app は実行しない(early cutoff)。
    write(&env, "in.txt", "axyz\n");
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "gen"), JobStatus::Ok);
    assert_eq!(status_of(&r, "app"), JobStatus::UpToDate);
    assert_eq!(read(&env, "runs.log"), "gen\napp\ngen\n");

    // 出力を外から書き換えたら作り直す。
    write(&env, "app.txt", "tampered");
    let (_, r) = run(&env, &["app"]);
    assert_eq!(status_of(&r, "app"), JobStatus::Ok);
    assert_eq!(read(&env, "app.txt"), "A\nA\n");
}

#[test]
fn plan_reports_reasons_and_missing_inputs() {
    let env = setup(CHAIN);
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    let p = plan(&env.ws, &graph, &state, &[], &RunOptions::default()).unwrap();
    assert_eq!(p.missing, vec![("gen".to_string(), "in.txt".to_string())]);
    assert_eq!(p.will_run["gen"], "never run successfully");
    assert_eq!(p.will_run["app"], "dependency gen will run");
    assert!(
        plan(
            &env.ws,
            &graph,
            &state,
            &["nope".into()],
            &RunOptions::default()
        )
        .is_err()
    );
}

#[test]
fn failures_skip_dependents_and_other_trees_go_on() {
    let flow = "\
Target bad
    Run
        exit 3
Target after
    Input
        x = ${bad}
    Run
        echo after
Target other
    Priority -1
    Run
        echo other > other.txt
";
    let env = setup(flow);
    let (ok, r) = run_with(
        &env,
        &[],
        RunOptions {
            jobs: 1,
            ..RunOptions::default()
        },
    );
    assert!(!ok);
    assert_eq!(status_of(&r, "bad"), JobStatus::Failed);
    assert_eq!(status_of(&r, "after"), JobStatus::Skipped);
    // -j1 で優先度が低いので bad の後に始まる。bad に依存しないので、失敗しても実行する。
    assert_eq!(status_of(&r, "other"), JobStatus::Ok);
}

#[test]
fn priority_and_declaration_order_with_one_job() {
    let flow = "\
Target a
    Run
        echo a >> order.log
Target b
    Run
        echo b >> order.log
Target c
    Priority 5
    Run
        echo c >> order.log
";
    let env = setup(flow);
    run_with(
        &env,
        &[],
        RunOptions {
            jobs: 1,
            ..RunOptions::default()
        },
    );
    assert_eq!(read(&env, "order.log"), "c\na\nb\n");
}

#[test]
fn pools_limit_concurrency() {
    let flow = "\
Pool lic = 1
Template job
    Param
        n: Str
    Pool lic
    Run
        if [ -e lock ]; then echo overlap >> bad.log; fi
        touch lock; sleep 0.2; rm lock
Enable job n=1 As j1
Enable job n=2 As j2
Enable job n=3 As j3
";
    let env = setup(flow);
    let (ok, _) = run_with(
        &env,
        &[],
        RunOptions {
            jobs: 8,
            ..RunOptions::default()
        },
    );
    assert!(ok);
    assert_eq!(read(&env, "bad.log"), "");
}

#[test]
fn managed_targets_extend_the_graph_at_run_time() {
    let flow = "\
Target synth
    Output
        log = synth.log
    Run
        printf 'ok\\nERROR alu\\nERROR fpu\\n' > ${log}
ManagedTarget check
    Input
        log = ${synth.log}
    Run
        for m in $(grep ERROR ${log} | cut -d' ' -f2); do
            printf 'fix\\tmodule=%s\\tAs\\t%s\\n' $m $m >> \"$FM_ENABLE_FILE\"
        done
    Template fix
        Param
            module: Str
        Output
            out = fixed/${module}.txt
        Run
            echo fixed ${module} > ${out}
Target report
    Input
        c = ${check}
    Run
        cat fixed/*.txt > report.txt
";
    let env = setup(flow);
    // synth はエラーをログに書いて終了コード 0 で終わる。check はそのログを見て子を作る。
    let (ok, r) = run(&env, &["report"]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "check.alu"), JobStatus::Ok);
    assert_eq!(status_of(&r, "check.fpu"), JobStatus::Ok);
    assert_eq!(status_of(&r, "check"), JobStatus::Ok);
    assert_eq!(status_of(&r, "report"), JobStatus::Ok);
    assert_eq!(read(&env, "report.txt"), "fixed alu\nfixed fpu\n");
    let latest = read(&env, ".fm/runs/latest");
    let generated = read(
        &env,
        &format!(".fm/runs/{}/managed/check.flow", latest.trim()),
    );
    assert!(generated.contains("check.alu"), "{generated}");
}

#[test]
fn managed_targets_do_not_run_after_an_upstream_failure() {
    let flow = "\
Target synth
    Run
        exit 1
ManagedTarget check
    Input
        s = ${synth}
    Run
        echo decided > decided.txt
";
    let env = setup(flow);
    let (ok, r) = run(&env, &["check"]);
    assert!(!ok);
    assert_eq!(status_of(&r, "check"), JobStatus::Skipped);
    assert_eq!(read(&env, "decided.txt"), "");
}

#[test]
fn parents_wait_for_children_and_aggregate() {
    let flow = "\
Target all
    Target one
        Output
            o = one.txt
        Run
            echo 1 > ${o}
    Target two
        Output
            o = two.txt
        Run
            echo 2 > ${o}
Target after
    Input
        a = ${all}
    Run
        cat ${a} > after.txt
";
    let env = setup(flow);
    let (ok, r) = run(&env, &["after"]);
    assert!(ok, "{r:?}");
    assert_eq!(read(&env, "after.txt"), "1\n2\n");
    assert_eq!(status_of(&r, "all"), JobStatus::Ok);
    let (_, r) = run(&env, &["after"]);
    assert_eq!(status_of(&r, "all"), JobStatus::UpToDate);
    assert_eq!(status_of(&r, "after"), JobStatus::UpToDate);
}

#[test]
fn history_is_text() {
    let env = setup("Target t\n    Run\n        echo hello\n");
    run(&env, &[]);
    let runs = fm_engine::history::runs(&env.ws);
    assert_eq!(runs.len(), 1);
    let jobs = fm_engine::history::read_jobs(&runs[0].1);
    assert_eq!(jobs[0].name, "t");
    assert_eq!(jobs[0].status, JobStatus::Ok);
    let log = std::fs::read_to_string(runs[0].1.join("logs/t.log")).unwrap();
    assert_eq!(log, "hello\n");
    assert!(fm_engine::history::read_summary(&runs[0].1).unwrap().ok);
    let _ = Path::new("");
}

#[test]
fn managed_targets_can_nest() {
    let flow = "\
ManagedTarget outer
    Run
        printf 'inner\\tAs\\tsub\\n' >> \"$FM_ENABLE_FILE\"
    ManagedTemplate inner
        Run
            printf 'leaf\\tAs\\tl1\\n' >> \"$FM_ENABLE_FILE\"
        Template leaf
            Output
                o = nested.txt
            Run
                echo deep > ${o}
Target after
    Input
        x = ${outer}
    Run
        cat nested.txt > after.txt
";
    let env = setup(flow);
    let (ok, r) = run(&env, &["after"]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "outer.sub.l1"), JobStatus::Ok);
    assert_eq!(status_of(&r, "outer.sub"), JobStatus::Ok);
    assert_eq!(status_of(&r, "outer"), JobStatus::Ok);
    assert_eq!(read(&env, "after.txt"), "deep\n");
}

#[test]
fn detects_input_wait_and_delivers_input() {
    let env = setup(
        "\
Target ask
    Output
        o = answer.txt
    Run
        echo computing
        sleep 0.3
        printf 'Name? '
        read name
        echo \"hello $name\" > ${o}
",
    );
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    let bus = Arc::new(Bus::default());
    let rx = bus.subscribe();
    let prepared = prepare(&env.ws).unwrap();
    let handle = prepared.handle.clone();
    let opts = RunOptions::default();
    let mut waits = Vec::new();
    std::thread::scope(|s| {
        let watcher = s.spawn(move || {
            let mut seen = Vec::new();
            for e in rx {
                match e {
                    Event::InputWait { name, waiting, .. } => {
                        if waiting {
                            handle.send_input(&name, b"bob\n");
                        }
                        seen.push(waiting);
                    }
                    Event::RunFinished { .. } => break,
                    _ => {}
                }
            }
            seen
        });
        let out = execute(
            &env.ws,
            graph,
            state,
            &[],
            &opts,
            Arc::clone(&bus),
            prepared,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert!(out.ok);
        drop(bus);
        waits = watcher.join().unwrap();
    });
    // 入力待ちになり(true)、入力を受け取って解除された(false)。計算中には入力待ちとしない。
    assert_eq!(waits, vec![true, false]);
    assert_eq!(read(&env, "answer.txt"), "hello bob\n");
}

#[test]
fn warns_when_output_stays_silent() {
    let env = setup("Target slow\n    Run\n        echo start\n        sleep 1\n");
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    let bus = Arc::new(Bus::default());
    let rx = bus.subscribe();
    let opts = RunOptions {
        silence_warning: std::time::Duration::from_millis(300),
        ..RunOptions::default()
    };
    let prepared = prepare(&env.ws).unwrap();
    let out = execute(
        &env.ws,
        graph,
        state,
        &[],
        &opts,
        bus,
        prepared,
        Arc::new(AtomicBool::new(false)),
    )
    .unwrap();
    assert!(out.ok);
    let silent: Vec<String> = rx
        .try_iter()
        .filter_map(|e| match e {
            Event::Silent { name, for_ms } if for_ms >= 300 => Some(name),
            _ => None,
        })
        .collect();
    assert_eq!(silent, vec!["slow"]);
}

#[test]
fn force_reruns_only_the_selected_targets() {
    let env = setup(CHAIN);
    write(&env, "in.txt", "abc\n");
    run(&env, &[]);
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let opts = RunOptions {
        jobs: 4,
        force: graph.select(&["app".to_string()]).unwrap(),
        ..RunOptions::default()
    };
    let (ok, r) = run_with(&env, &["app"], opts);
    assert!(ok);
    // 依存先(gen)は最新なのでそのまま、選んだ app だけやり直す。
    assert_eq!(status_of(&r, "gen"), JobStatus::UpToDate);
    assert_eq!(status_of(&r, "app"), JobStatus::Ok);
    assert_eq!(read(&env, "runs.log"), "gen\napp\napp\n");
}

#[test]
fn managed_targets_reuse_their_decision_when_inputs_are_unchanged() {
    let flow = "\
ManagedTarget gen
    Input
        list = items.txt
    Run
        echo decided >> decisions.log
        for m in $(cat ${list}); do
            printf 'item\\tname=%s\\tAs\\t%s\\n' $m $m >> \"$FM_ENABLE_FILE\"
        done
    Template item
        Param
            name: Str
        Output
            o = out/${name}.txt
        Run
            echo ${name} > ${o}
";
    let env = setup(flow);
    write(&env, "items.txt", "a b\n");
    let (ok, r) = run(&env, &[]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "gen.a"), JobStatus::Ok);

    // 入力が同じなら判定のスクリプトは実行せず、前回の要求で子を作る(子も最新)。
    let (ok, r) = run(&env, &[]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "gen"), JobStatus::UpToDate);
    assert_eq!(status_of(&r, "gen.b"), JobStatus::UpToDate);
    assert_eq!(read(&env, "decisions.log"), "decided\n");

    // 子の出力が消えていれば、判定は省いたまま子だけ作り直す。
    std::fs::remove_file(env.ws.root.join("out/a.txt")).unwrap();
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "gen.a"), JobStatus::Ok);
    assert_eq!(read(&env, "decisions.log"), "decided\n");

    // 入力が変われば判定をやり直す。
    write(&env, "items.txt", "a c\n");
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "gen.c"), JobStatus::Ok);
    assert_eq!(read(&env, "decisions.log"), "decided\ndecided\n");
}

#[test]
fn run_blocks_use_strict_bash() {
    let flow = "\
Target pipe
    Run
        false | cat
        echo reached > pipe.txt
Target unset
    Run
        echo $NO_SUCH_VARIABLE_FOR_FM > unset.txt
";
    let env = setup(flow);
    let (ok, r) = run_with(
        &env,
        &[],
        RunOptions {
            jobs: 2,
            ..RunOptions::default()
        },
    );
    assert!(!ok);
    // pipefail: パイプの途中の失敗で止まる。-u: 未定義の変数はエラー。
    assert_eq!(status_of(&r, "pipe"), JobStatus::Failed);
    assert_eq!(status_of(&r, "unset"), JobStatus::Failed);
    assert_eq!(read(&env, "pipe.txt"), "");
}

#[test]
fn generated_children_can_be_run_and_forced_by_name() {
    let flow = "\
ManagedTarget gen
    Input
        list = items.txt
    Run
        echo decided >> decisions.log
        for m in $(cat ${list}); do
            printf 'item\\tname=%s\\tAs\\t%s\\n' $m $m >> \"$FM_ENABLE_FILE\"
        done
    Template item
        Param
            name: Str
        Output
            o = out/${name}.txt
        Run
            echo ${name} >> made.log
            echo ${name} > ${o}
";
    let env = setup(flow);
    write(&env, "items.txt", "a b\n");
    run(&env, &[]);
    // 子を名前で指定すると、親が子を作り直し、最新なら何もしない。
    let (ok, r) = run(&env, &["gen.a"]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "gen.a"), JobStatus::UpToDate);
    // 強制すると、その子だけをやり直す(親の判定は省く)。
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let opts = RunOptions {
        jobs: 2,
        force: graph.select(&["gen.a".to_string()]).unwrap(),
        ..RunOptions::default()
    };
    let (ok, r) = run_with(&env, &["gen.a"], opts);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "gen.a"), JobStatus::Ok);
    assert_eq!(status_of(&r, "gen.b"), JobStatus::UpToDate);
    assert_eq!(read(&env, "decisions.log"), "decided\n");
    // 最初の実行では a と b が並んで動くので、その 2 行の順番は決まらない。
    let made = read(&env, "made.log");
    let mut lines: Vec<&str> = made.lines().collect();
    assert_eq!(lines.pop(), Some("a"), "{made:?}");
    lines.sort_unstable();
    assert_eq!(lines, ["a", "b"], "{made:?}");
}

#[test]
fn two_runs_at_once_do_not_run_the_same_job_twice() {
    let flow = "\
Target slow
    Output
        o = out/slow.txt
    Run
        echo run >> count.log
        sleep 1
        echo done > ${o}
Target other
    Output
        o = out/other.txt
    Run
        echo other > ${o}
";
    let env = setup(flow);
    let opts = || RunOptions {
        jobs: 2,
        ..RunOptions::default()
    };
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| run_with(&env, &["slow"], opts()));
        // A が slow を動かし始めてから、B も slow(と別のジョブ)を頼む。
        std::thread::sleep(std::time::Duration::from_millis(400));
        let b = s.spawn(|| run_with(&env, &["slow", "other"], opts()));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.0 && b.0, "{a:?} {b:?}");
    // slow は 1 回だけ動き、B は待ってから「最新」として飛ばす。別のジョブはすぐ動く。
    assert_eq!(read(&env, "count.log"), "run\n");
    assert_eq!(status_of(&a.1, "slow"), JobStatus::Ok);
    assert_eq!(status_of(&b.1, "slow"), JobStatus::UpToDate);
    assert_eq!(status_of(&b.1, "other"), JobStatus::Ok);
}

#[test]
fn a_branch_is_a_full_copy_and_merges_what_changed() {
    let flow = "\
Target lib
    Input
        c = src/lib.c
        h = shared.h
    Output
        o = out/lib.txt
    Run
        cat ${c} ${h} > ${o}
Namespace app:
    Target bin
        Input
            c = src/app.c
            h = shared.h
            lib = ${lib.o}
        Output
            o = out/app.txt
        Run
            cat ${c} ${lib} > ${o}
";
    let env = setup(flow);
    write(&env, "src/lib.c", "lib\n");
    write(&env, "src/app.c", "app\n");
    write(&env, "shared.h", "h\n");
    write(&env, "notes.txt", "untracked\n");
    let (ok, _) = run(&env, &[]);
    assert!(ok);
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    let meta = fm_engine::branch::create(&env.ws, &graph, &state, "dev", &["app".into()]).unwrap();
    drop(state);
    assert_eq!(meta.targets.iter().collect::<Vec<_>>(), ["app.bin"]);
    // ワークディレクトリを丸ごとコピーする(宣言していないファイルも)。
    let dir = fm_engine::branch::branch_dir(&env.ws, "dev");
    for f in ["src/lib.c", "notes.txt", "out/lib.txt", "Flowfile"] {
        assert!(dir.join(f).exists(), "{f} is copied");
    }
    assert!(
        !dir.join(".fm/branches").exists(),
        "the branch does not copy itself"
    );

    // ブランチの中: 最新から始まり、スコープだけが動く。
    let branch = Env {
        _dir: tempfile::tempdir().unwrap(),
        ws: Workspace::find(&dir, None).unwrap(),
    };
    let (ok, r) = run(&branch, &[]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "app.bin"), JobStatus::UpToDate);
    assert_eq!(status_of(&r, "lib"), JobStatus::UpToDate);
    write(&branch, "src/app.c", "app v2\n");
    write(&branch, "notes.txt", "edited in the branch\n");
    let (ok, r) = run(&branch, &[]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "app.bin"), JobStatus::Ok);
    assert_eq!(
        read(&env, "out/app.txt"),
        "app\nlib\nh\n",
        "main is untouched"
    );

    // マージ: ブランチで変わったファイルだけを運ぶ。スコープの外の変更には印が付く。
    use fm_engine::merge::{self, ChangeKind, Status};
    merge::request(&branch.ws, "faster app").unwrap();
    assert_eq!(merge::status(&env.ws, "dev"), Status::Pending);
    let changes = merge::changes(&env.ws, "dev").unwrap();
    let got: Vec<(&str, ChangeKind, bool, bool)> = changes
        .iter()
        .map(|c| (c.path.as_str(), c.kind, c.conflict, c.outside_scope))
        .collect();
    assert_eq!(
        got,
        [
            ("notes.txt", ChangeKind::Modified, false, true),
            ("out/app.txt", ChangeKind::Modified, false, false),
            ("src/app.c", ChangeKind::Modified, false, false),
        ]
    );
    let merged = merge::accept(&env.ws, "dev", false).unwrap();
    assert_eq!(merged.kept, ["app.bin"]);
    assert_eq!(read(&env, "src/app.c"), "app v2\n");
    // 記録を運んだので本体で作り直さずに最新になり、ブランチでのログも本体の履歴に入る。
    let (ok, r) = run(&env, &[]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "app.bin"), JobStatus::UpToDate);
    let imported = fm_engine::history::runs(&env.ws)
        .into_iter()
        .filter(|(id, _)| id.ends_with("-dev"))
        .count();
    assert_eq!(imported, 2);
    assert!(merge::changes(&env.ws, "dev").unwrap().is_empty());

    // 衝突: 同じファイルを本体でも別の中身に変えていたら、上書きを指定しないかぎり取り込まない。
    write(&branch, "src/lib.c", "lib from branch\n");
    write(&env, "src/lib.c", "lib from main\n");
    merge::request(&branch.ws, "").unwrap();
    let err = merge::accept(&env.ws, "dev", false)
        .unwrap_err()
        .to_string();
    assert!(err.contains("src/lib.c"), "{err}");
    assert_eq!(read(&env, "src/lib.c"), "lib from main\n");
    merge::reject(&env.ws, "dev").unwrap();
    assert_eq!(merge::status(&env.ws, "dev"), Status::Rejected);
}

#[test]
fn outputs_must_be_updated_by_the_job_with_some_grace() {
    let flow = "\
Target stale
    Output
        o = out/stale.txt
    Run
        echo 'did nothing'
Target late
    Output
        o = out/late.txt
    Run
        (sleep 1; echo late > ${o}) &
Target missing
    Output
        o = out/missing.txt
    Run
        true
";
    let env = setup(flow);
    write(&env, "out/stale.txt", "old\n");
    let (ok, r) = run_with(
        &env,
        &[],
        RunOptions {
            jobs: 4,
            output_wait: std::time::Duration::from_secs(3),
            ..RunOptions::default()
        },
    );
    assert!(!ok);
    // 書き換えなかった出力・作らなかった出力は失敗。遅れて書かれた出力は待って成功。
    assert_eq!(status_of(&r, "stale"), JobStatus::Failed);
    assert_eq!(status_of(&r, "missing"), JobStatus::Failed);
    assert_eq!(status_of(&r, "late"), JobStatus::Ok);
    assert_eq!(read(&env, "out/late.txt"), "late\n");
}

#[test]
fn a_branch_shows_only_its_scope_and_what_it_depends_on() {
    let flow = "\
Target lib
    Output
        o = out/lib.txt
    Run
        echo lib > ${o}
Target app
    Input
        lib = ${lib.o}
    Output
        o = out/app.txt
    Run
        cat ${lib} > ${o}
Target after
    Input
        app = ${app.o}
    Run
        cat ${app}
Target other
    Run
        echo unrelated
";
    let env = setup(flow);
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    // lib はまだ作られていないので、ブランチで作れるようにスコープに足す。
    let meta = fm_engine::branch::create(&env.ws, &graph, &state, "dev", &["app".into()]).unwrap();
    drop(state);
    assert_eq!(meta.added.iter().collect::<Vec<_>>(), ["lib"]);
    assert_eq!(meta.targets.iter().collect::<Vec<_>>(), ["app", "lib"]);
    // ブランチの中では、スコープと上流だけが見える(下流と関係のないものは隠す)。
    let branch = Env {
        _dir: tempfile::tempdir().unwrap(),
        ws: Workspace::find(&fm_engine::branch::branch_dir(&env.ws, "dev"), None).unwrap(),
    };
    let g = compile(&branch.ws)
        .unwrap_or_else(|e| panic!("{e:?}"))
        .graph;
    let names: Vec<&str> = g.targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["lib", "app"]);
    let (ok, r) = run(&branch, &[]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "lib"), JobStatus::Ok);
    assert_eq!(status_of(&r, "app"), JobStatus::Ok);
    // 隠したものは名前を指定しても動かない。
    let state = StateDb::open(&branch.ws.state_dir()).unwrap();
    let err = plan(
        &branch.ws,
        &g,
        &state,
        &["other".into()],
        &RunOptions::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("unknown target 'other'"), "{err}");
}

#[test]
fn touched_files_stay_up_to_date_and_accept_skips_a_rerun() {
    let flow = "\
Target app
    Input
        c = src/app.c
    Output
        o = out/app.txt
    Run
        echo built >> runs.log
        cat ${c} > ${o}
Target after
    Input
        a = ${app.o}
    Output
        o = out/after.txt
    Run
        cat ${a} > ${o}
";
    let env = setup(flow);
    write(&env, "src/app.c", "int x;\n");
    let (ok, _) = run(&env, &[]);
    assert!(ok);
    let state_lines = || read(&env, ".fm/state.jsonl").lines().count();

    // タイムスタンプだけ変わった: 再実行しない。記録の側を合わせるので、次からはハッシュを計算し直さない。
    let p = env.ws.root.join("src/app.c");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let (ok, r) = run(&env, &[]);
    assert!(ok);
    assert_eq!(status_of(&r, "app"), JobStatus::UpToDate);
    let after_refresh = state_lines();
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "app"), JobStatus::UpToDate);
    assert_eq!(
        state_lines(),
        after_refresh,
        "the record is only rewritten once"
    );
    let rec = StateDb::open(&env.ws.state_dir()).unwrap();
    let mtime = rec.get("app").unwrap().inputs[0].1.mtime_ns;
    drop(rec);
    let on_disk = std::fs::metadata(&p)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    assert_eq!(i128::from(mtime), i128::try_from(on_disk).unwrap());

    // 中身は変わったが意味は同じ: accept すると、実行せずに最新として扱う。
    write(&env, "src/app.c", "int  x;\n");
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let done = fm_engine::accept(&env.ws, &graph, &["app".into()])
        .unwrap()
        .done;
    assert_eq!(done, ["app"]);
    let (ok, r) = run(&env, &[]);
    assert!(ok);
    assert_eq!(status_of(&r, "app"), JobStatus::UpToDate);
    assert_eq!(status_of(&r, "after"), JobStatus::UpToDate);
    assert_eq!(read(&env, "runs.log"), "built\n", "app ran only once");
    // 印を付けると、何も変わっていなくても次の実行で一度だけ動く。accept でも消える。
    let mark = || {
        fm_engine::mark_changed(&env.ws, &graph, &["app".into()])
            .unwrap()
            .done
    };
    assert_eq!(mark(), ["app"]);
    let checked = fm_engine::check::check(&env.ws).unwrap().outdated;
    assert_eq!(checked["app"], "marked as changed by hand");
    assert_eq!(checked["after"], "dependency app will run");
    fm_engine::accept(&env.ws, &graph, &["app".into()]).unwrap();
    assert!(
        fm_engine::check::check(&env.ws)
            .unwrap()
            .outdated
            .is_empty()
    );
    mark();
    let (ok, r) = run(&env, &[]);
    assert!(ok);
    assert_eq!(status_of(&r, "app"), JobStatus::Ok);
    assert_eq!(read(&env, "runs.log"), "built\nbuilt\n");
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "app"), JobStatus::UpToDate);
    // 出力がないジョブは受け付けない。
    std::fs::remove_file(env.ws.root.join("out/after.txt")).unwrap();
    let r = fm_engine::accept(&env.ws, &graph, &["app".into(), "after".into()]).unwrap();
    assert_eq!(r.done, ["app"], "what can be accepted still is");
    assert_eq!(r.skipped[0].0, "after");
    assert!(r.skipped[0].1.contains("no output out/after.txt"), "{r:?}");
}

#[test]
fn a_changed_parameter_reruns_and_says_which() {
    let env = setup(
        "level: Int = 1\nunused: Int = 1\nTarget t\n    Output\n        o = out.txt\n    Run\n        echo ${level} > ${o}\n",
    );
    let (ok, _) = run(&env, &[]);
    assert!(ok);
    // 使っていない変数を変えても再実行しない。
    write(
        &env,
        "Flowfile",
        "level: Int = 1\nunused: Int = 2\nTarget t\n    Output\n        o = out.txt\n    Run\n        echo ${level} > ${o}\n",
    );
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "t"), JobStatus::UpToDate);
    // 使っている変数を変えると再実行し、理由にどれが変わったかを出す。
    write(
        &env,
        "Flowfile",
        "level: Int = 2\nunused: Int = 2\nTarget t\n    Output\n        o = out.txt\n    Run\n        echo ${level} > ${o}\n",
    );
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    let p = plan(&env.ws, &graph, &state, &[], &RunOptions::default()).unwrap();
    assert_eq!(p.will_run["t"], "parameter level changed (1 → 2)");
}

#[test]
fn files_in_a_file_list_are_inputs() {
    let flow = "\
rtl: FileList = rtl/chip.f
Target sim
    Input
        files = ${rtl}
    Output
        o = out/sim.txt
    Run
        echo sim >> sims.log
        cat ${files} > ${o}
";
    let env = setup(flow);
    write(
        &env,
        "rtl/chip.f",
        "+incdir+inc\ntop.v\n-v lib.v  // cells\n",
    );
    write(&env, "rtl/top.v", "top\n");
    write(&env, "rtl/lib.v", "lib\n");
    write(&env, "rtl/other.v", "not listed\n");
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    assert_eq!(graph.target("sim").unwrap().filelists, ["rtl/chip.f"]);
    let (ok, _) = run(&env, &[]);
    assert!(ok);
    // 一覧に書かれていないファイルは関係ない。
    write(&env, "rtl/other.v", "changed\n");
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "sim"), JobStatus::UpToDate);
    // 一覧に書かれたファイルを変えると再実行する。
    write(&env, "rtl/lib.v", "lib v2\n");
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    let p = plan(&env.ws, &graph, &state, &[], &RunOptions::default()).unwrap();
    assert_eq!(p.will_run["sim"], "input rtl/lib.v changed");
    drop(state);
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "sim"), JobStatus::Ok);
    // 一覧にファイルを足すと、それも入力になる。
    write(
        &env,
        "rtl/chip.f",
        "+incdir+inc\ntop.v\n-v lib.v\nother.v\n",
    );
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "sim"), JobStatus::Ok);
    write(&env, "rtl/other.v", "changed again\n");
    let (_, r) = run(&env, &[]);
    assert_eq!(status_of(&r, "sim"), JobStatus::Ok);
    assert_eq!(read(&env, "sims.log"), "sim\nsim\nsim\nsim\n");
}

#[test]
fn a_pool_is_shared_by_runs_at_the_same_time() {
    let job = |n: &str| {
        format!(
            "Target {n}\n    Pool lic\n    Run\n        if [ -e busy ]; then echo overlap >> bad.log; fi\n        touch busy\n        sleep 0.4\n        rm busy\n"
        )
    };
    let env = setup(&format!("Pool lic = 1\n{}{}", job("a"), job("b")));
    compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}"));
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| run(&env, &["a"]));
        std::thread::sleep(std::time::Duration::from_millis(150));
        let b = s.spawn(|| run(&env, &["b"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.0 && b.0, "{a:?} {b:?}");
    assert_eq!(read(&env, "bad.log"), "", "both held the only slot");
}

#[test]
fn branches_take_in_main_and_each_other() {
    use fm_engine::merge::{self, OnConflict};
    let job = |n: &str| {
        format!(
            "Target {n}\n    Input\n        s = {n}.src\n        c = common.txt\n    Output\n        o = out/{n}\n    Run\n        cat ${{s}} ${{c}} > ${{o}}\n"
        )
    };
    let main = setup(&format!("{}{}", job("a"), job("b")));
    for f in ["a.src", "b.src", "common.txt", "note.txt"] {
        write(&main, f, "v1\n");
    }
    assert!(run(&main, &[]).0);
    let make = |name: &str, scope: &str| {
        let graph = compile(&main.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
        let state = StateDb::open(&main.ws.state_dir()).unwrap();
        fm_engine::branch::create(&main.ws, &graph, &state, name, &[scope.into()]).unwrap();
        let dir = fm_engine::branch::branch_dir(&main.ws, name);
        // `fm switch` は本体をここに重ねて見せる。試験では symlink で代える。
        std::fs::remove_dir(dir.join(".fm/main")).unwrap();
        std::os::unix::fs::symlink(&main.ws.root, dir.join(".fm/main")).unwrap();
        Env {
            _dir: tempfile::tempdir().unwrap(),
            ws: Workspace::find(&dir, None).unwrap(),
        }
    };
    let paths = |c: Vec<merge::Change>| c.into_iter().map(|c| c.path).collect::<Vec<_>>();

    // sub1 を作った後に本体が進み、その本体から sub2 を作る。
    let sub1 = make("sub1", "a");
    write(&sub1, "a.src", "sub1\n");
    assert!(run(&sub1, &[]).0);
    write(&main, "common.txt", "main v2\n");
    write(&main, "note.txt", "main v2\n");
    assert!(run(&main, &[]).0);
    let sub2 = make("sub2", "b");
    write(&sub2, "b.src", "sub2\n");
    assert!(run(&sub2, &[]).0);

    // 本体から一部だけ取り込む。残りは後でも取り込める。
    let m = merge::pull(
        &sub1.ws,
        None,
        "main",
        &["note.txt".into()],
        OnConflict::Refuse,
    )
    .unwrap();
    assert_eq!(m.files, 1);
    assert_eq!(read(&sub1, "common.txt"), "v1\n");
    assert!(merge::pull(&sub1.ws, None, "main", &["nope".into()], OnConflict::Refuse).is_err());
    // 残り。両方で作り直した out/a は衝突にせず、sub1 のものを残す。
    let list = merge::incoming(&sub1.ws, None, "main", &[]).unwrap();
    assert!(
        list.iter()
            .any(|c| c.path == "out/a" && c.rebuilt && !c.conflict)
    );
    let m = merge::pull(&sub1.ws, None, "main", &[], OnConflict::Refuse).unwrap();
    assert_eq!(m.kept, ["b"], "main's result for b comes along");
    assert_eq!(read(&sub1, "common.txt"), "main v2\n");
    assert_eq!(read(&sub1, "out/a"), "sub1\nv1\n");
    // 本体から来た変更は、sub1 での変更にならない。
    assert_eq!(
        paths(merge::changes(&main.ws, "sub1").unwrap()),
        ["a.src", "out/a"]
    );

    // sub2 を合わせると、b も sub1 で動かせるようになり、sub2 での結果をそのまま使う。
    let m = merge::pull(&sub1.ws, None, "sub2", &[], OnConflict::Refuse).unwrap();
    assert_eq!(
        (m.added_scope, m.kept),
        (vec!["b".into()], vec!["b".into()])
    );
    let (ok, r) = run(&sub1, &[]);
    assert!(ok, "{r:?}");
    assert_eq!(status_of(&r, "a"), JobStatus::Ok, "common.txt changed");
    assert_eq!(status_of(&r, "b"), JobStatus::UpToDate);
    assert_eq!(read(&sub1, "out/a"), "sub1\nmain v2\n");
    assert_eq!(read(&sub1, "out/b"), "sub2\nmain v2\n");
    // 本体に戻すと、両方の変更が行く。
    assert_eq!(
        paths(merge::changes(&main.ws, "sub1").unwrap()),
        ["a.src", "b.src", "out/a", "out/b"]
    );

    // 両方で変えたソースは衝突。自分のものを残すと決めれば、本体に戻すときはもう衝突しない。
    write(&main, "a.src", "main edit\n");
    let err = merge::pull(&sub1.ws, None, "main", &[], OnConflict::Refuse).unwrap_err();
    assert!(err.to_string().contains("a.src"), "{err}");
    let m = merge::pull(&sub1.ws, None, "main", &[], OnConflict::Mine).unwrap();
    assert_eq!(m.mine, ["a.src"]);
    assert_eq!(read(&sub1, "a.src"), "sub1\n");
    assert!(
        merge::changes(&main.ws, "sub1")
            .unwrap()
            .iter()
            .all(|c| !c.conflict)
    );
    // 使っているジョブが動いている間は、取り込まない。
    write(&main, "common.txt", "main v3\n");
    let lock = fm_engine::lock::JobLock::try_acquire(&sub1.ws, "a", "run X").unwrap();
    let err = merge::pull(&sub1.ws, None, "main", &[], OnConflict::Refuse).unwrap_err();
    assert!(err.to_string().contains("running in run X"), "{err}");
    drop(lock);
    merge::pull(&sub1.ws, None, "main", &[], OnConflict::Refuse).unwrap();
    assert_eq!(read(&sub1, "common.txt"), "main v3\n");
}

#[test]
fn a_copied_branch_is_tried_and_merged_without_asking() {
    use fm_engine::merge::{self, OnConflict, Status};
    use fm_engine::{branch, history};
    let job = |n: &str| {
        format!(
            "Target {n}\n    Input\n        s = {n}.src\n    Output\n        o = out/{n}\n    Run\n        cp ${{s}} ${{o}}\n"
        )
    };
    let main = setup(&format!("{}{}", job("a"), job("b")));
    write(&main, "a.src", "v1\n");
    write(&main, "b.src", "v1\n");
    assert!(run(&main, &[]).0);
    let graph = compile(&main.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&main.ws.state_dir()).unwrap();
    for n in ["a", "b"] {
        branch::create(&main.ws, &graph, &state, &format!("dev_{n}"), &[n.into()]).unwrap();
    }
    drop(state);
    let dir = |n: &str| branch::branch_dir(&main.ws, n);
    std::fs::write(dir("dev_a").join("a.src"), "a2\n").unwrap();
    std::fs::write(dir("dev_b").join("b.src"), "b2\n").unwrap();

    // 複製は、変更も比べる元も同じ。元のブランチには触らない。
    let meta = branch::copy(&main.ws, "dev_a", "try").unwrap();
    assert_eq!(meta.copied_from.as_deref(), Some("dev_a"));
    assert!(branch::copy(&main.ws, "dev_a", "try").is_err());
    assert!(branch::copy(&main.ws, "nope", "x").is_err());
    let paths = |n: &str| -> Vec<String> {
        let c = merge::changes(&main.ws, n).unwrap();
        c.into_iter().map(|c| c.path).collect()
    };
    assert_eq!(paths("try"), paths("dev_a"));
    merge::merge_between(&main.ws, "try", "dev_b", OnConflict::Refuse).unwrap();
    assert_eq!(paths("try"), ["a.src", "b.src"]);
    assert_eq!(paths("dev_a"), ["a.src"]);

    // 本体の複製は、全部のジョブを動かせる。
    let all = branch::copy(&main.ws, "main", "all").unwrap();
    assert_eq!(
        (all.scope_text().as_str(), all.targets.len()),
        ("everything", 2)
    );
    assert!(paths("all").is_empty());

    // 依頼がなくても本体に取り込める。相手には何も書かない。
    assert_eq!(merge::status(&main.ws, "try"), Status::None);
    merge::accept(&main.ws, "try", false).unwrap();
    assert_eq!(
        std::fs::read_to_string(main.ws.root.join("a.src")).unwrap(),
        "a2\n"
    );
    assert_eq!(
        std::fs::read_to_string(main.ws.root.join("b.src")).unwrap(),
        "b2\n"
    );
    assert_eq!(merge::status(&main.ws, "try"), Status::None);
    assert!(!dir("try").join(".fm/request.json").exists());
    // 開いているほかの画面が気づけるように、取り込んだ側に印が残る。
    assert_eq!(merge::read_mark(&main.ws).unwrap().from, "try");
    assert!(!history::runs(&main.ws).is_empty());
}

#[test]
fn a_branch_tells_if_it_is_clean_and_runs_jobs_added_in_it() {
    use fm_engine::{branch, health::health};
    let main = setup(
        "Namespace g:\n    Target a\n        Input\n            s = a.src\n        Output\n            o = out/a\n        Run\n            grep -q good ${s}\n            cp ${s} ${o}\nTarget other\n    Run\n        true\n",
    );
    write(&main, "a.src", "good\n");
    assert!(run(&main, &[]).0);
    assert!(health(&main.ws).unwrap().is_clean());
    let graph = compile(&main.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&main.ws.state_dir()).unwrap();
    branch::create(&main.ws, &graph, &state, "dev", &["g".into()]).unwrap();
    drop(state);
    let dir = branch::branch_dir(&main.ws, "dev");
    let dev = Env {
        _dir: tempfile::tempdir().unwrap(),
        ws: Workspace::find(&dir, None).unwrap(),
    };
    let look = || health(&dev.ws).unwrap();
    // 作った直後は、範囲のジョブだけを見て、クリーン。編集もまだ。
    let h = look();
    assert_eq!((h.jobs, h.is_clean(), h.edited), (1, true, None));
    let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
    pause();
    write(&dev, "a.src", "bad\n");
    let h = look();
    assert_eq!(h.to_run, ["g.a"]);
    assert_eq!(h.edited.unwrap().1, "a.src");
    pause();
    assert!(!run(&dev, &[]).0);
    let h = look();
    assert_eq!((h.failed, h.to_run), (vec!["g.a".to_string()], vec![]));
    // 失敗のあとで直したら、結果はまだ分からない。
    pause();
    write(&dev, "a.src", "good again\n");
    let h = look();
    assert_eq!((h.failed, h.to_run), (vec![], vec!["g.a".to_string()]));
    assert!(run(&dev, &[]).0);
    assert!(look().is_clean());

    // ブランチで足したジョブは、範囲に入っていれば動く。外のものは隠れたまま。
    let flow = std::fs::read_to_string(dir.join("Flowfile")).unwrap();
    let added = "Target extra\n    Run\n        true\nNamespace g:\n    Target b\n        Output\n            o = out/b\n        Run\n            echo b > ${o}\n";
    std::fs::write(dir.join("Flowfile"), format!("{flow}{added}")).unwrap();
    let graph = compile(&dev.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    assert!(graph.target("g.b").is_some());
    assert!(graph.target("extra").is_none());
    assert_eq!(look().to_run, ["g.b"]);
    assert!(run(&dev, &[]).0);
    assert!(dir.join("out/b").exists());
    assert!(look().is_clean());
}

#[test]
fn marking_reaches_generated_jobs_and_refuses_what_a_branch_does_not_run() {
    use fm_engine::{FIXED, branch, mark_changed};
    let env = setup(
        r#"ManagedTarget m
    Run
        printf 't\tAs\ta\nt\tAs\tb\n' >> "$FM_ENABLE_FILE"
    Template t
        Run
            true
Target up
    Run
        true
Target down
    Input
        l = plain.txt
    Run
        cat ${l}
"#,
    );
    write(&env, "plain.txt", "x\n");
    assert!(run(&env, &[]).0);
    let graph = compile(&env.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    // 作られた子が混ざっていても、ほかのジョブと一緒に効く。親にも付く。
    let r = mark_changed(&env.ws, &graph, &["m.a".into(), "down".into()]).unwrap();
    assert_eq!(r.done, ["down", "m", "m.a"], "{r:?}");
    let (ok, got) = run(&env, &[]);
    assert!(ok);
    assert_eq!(status_of(&got, "m.a"), JobStatus::Ok);
    assert_eq!(status_of(&got, "m.b"), JobStatus::UpToDate);
    assert!(mark_changed(&env.ws, &graph, &["typo".into()]).is_err());

    // ブランチの範囲外のジョブは動かないので、付いたことにしない。
    let state = StateDb::open(&env.ws.state_dir()).unwrap();
    branch::create(&env.ws, &graph, &state, "dev", &["down".into()]).unwrap();
    drop(state);
    let dev = Workspace::find(&branch::branch_dir(&env.ws, "dev"), None).unwrap();
    let r = mark_changed(&dev, &graph, &["up".into(), "down".into()]).unwrap();
    assert_eq!(r.done, ["down"]);
    assert_eq!(r.skipped, [("up".to_string(), FIXED.to_string())]);
}

#[test]
fn a_run_tells_how_many_jobs_it_may_use_while_it_goes() {
    let env = setup(
        "Target a\n    Run\n        sleep 0.6\nTarget b\n    Run\n        sleep 0.6\nTarget c\n    Input\n        a = ${a}\n    Run\n        sleep 0.6\n",
    );
    let mine = || -> usize {
        let all = fm_engine::load::running();
        let mine = all.iter().filter(|l| l.root == env.ws.root);
        mine.map(|l| l.jobs).sum()
    };
    assert_eq!(mine(), 0);
    let seen = std::thread::scope(|s| {
        let run = s.spawn(|| {
            let opts = RunOptions {
                jobs: 2,
                ..RunOptions::default()
            };
            run_with(&env, &[], opts)
        });
        let mut seen = Vec::new();
        while !run.is_finished() {
            let n = mine();
            if seen.last() != Some(&n) {
                seen.push(n);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(run.join().unwrap().0);
        seen
    });
    // 残りが 3 つでも上限の 2、最後は残りの 1。
    let busy: Vec<usize> = seen.into_iter().filter(|n| *n > 0).collect();
    assert_eq!(busy, [2, 1]);
    assert_eq!(mine(), 0);
}

#[test]
fn renaming_a_branch_takes_what_points_to_it_along() {
    use fm_engine::lock::{JobLock, TryLock};
    use fm_engine::merge::{self, Status};
    let main = setup("Target a\n    Input\n        s = a.src\n    Run\n        cat ${s}\n");
    write(&main, "a.src", "v1\n");
    assert!(run(&main, &[]).0);
    let graph = compile(&main.ws).unwrap_or_else(|e| panic!("{e:?}")).graph;
    let state = StateDb::open(&main.ws.state_dir()).unwrap();
    use fm_engine::branch;
    branch::create(&main.ws, &graph, &state, "one", &["a".into()]).unwrap();
    drop(state);
    let at = |n: &str| Workspace {
        root: branch::branch_dir(&main.ws, n),
        variant: None,
    };
    merge::request(&at("one"), "please").unwrap();
    merge::reject(&main.ws, "one").unwrap();
    branch::copy(&main.ws, "one", "copy").unwrap();
    std::fs::write(at("one").root.join("a.src"), "v2\n").unwrap();

    let rename = |a: &str, b: &str| branch::rename(&main.ws, a, b);
    for (a, b) in [
        ("one", "copy"),
        ("one", "Bad Name"),
        ("one", "main"),
        ("main", "x"),
        ("no", "x"),
    ] {
        assert!(rename(a, b).is_err(), "{a} -> {b}");
    }
    // 動いている間は変えない。
    let held = JobLock::try_acquire(&at("one"), "a", "run").unwrap();
    assert!(
        rename("one", "two")
            .unwrap_err()
            .to_string()
            .contains("running")
    );
    assert!(matches!(held, TryLock::Acquired(_)));
    drop(held);

    rename("one", "two").unwrap();
    assert!(!at("one").root.exists());
    let two = branch::current(&at("two")).unwrap();
    assert_eq!(two.name, "two");
    assert_eq!(merge::status(&main.ws, "two"), Status::Rejected);
    let changed = merge::changes(&main.ws, "two").unwrap();
    assert_eq!(changed[0].path, "a.src");
    let copy = branch::current(&at("copy")).unwrap();
    assert_eq!(copy.copied_from.as_deref(), Some("two"));
}
