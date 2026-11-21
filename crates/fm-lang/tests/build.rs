use std::collections::HashMap;
use std::path::Path;

use fm_graph::{Graph, Kind};
use fm_lang::{BuildOutput, Diag, EnableRequest, build_from, instantiate};

fn build_files(files: &[(&str, &str)]) -> Result<BuildOutput, Vec<Diag>> {
    let map: HashMap<String, String> = files
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let loader = move |p: &str| map.get(p).cloned();
    build_from("Flowfile", &loader, Path::new("/nonexistent"), None)
}

fn build(src: &str) -> Graph {
    match build_files(&[("Flowfile", src)]) {
        Ok(o) => o.graph,
        Err(e) => panic!(
            "{}",
            e.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

fn build_err(src: &str) -> String {
    match build_files(&[("Flowfile", src)]) {
        Ok(_) => panic!("expected an error"),
        Err(e) => e
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

const FLOW: &str = "\
cc: str = gcc

Namespace chip:
    freq: str = 500

    Template synth
        Param
            module: str
            effort: str = high
        Input
            rtl = src/${module}.v
        Output
            net = out/${module}.v
        Env
            LM_LICENSE_FILE = 1@${license}
        Run
            yosys -D FREQ=${freq} -e ${effort} -p \"read ${rtl}; write ${net}\"
            for f in $HOME; do echo \"$f\" $${f%.v}; done

    license: str = lic.example.com

    Enable synth module=alu As alu
    Enable synth module=fpu effort=low As fpu

    Target top
        Input
            alu = ${alu.net}
            fpu = ${chip.fpu.net}
        Output
            chip = out/chip.v
        Run
            ${cc} ${alu} ${fpu} -o ${chip}
";

#[test]
fn builds_templates_and_dependencies() {
    let g = build(FLOW);
    let names: Vec<&str> = g.targets.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["chip.alu", "chip.fpu", "chip.top"]);

    let alu = g.target("chip.alu").unwrap();
    assert_eq!(alu.template.as_deref(), Some("chip.synth"));
    assert_eq!(alu.inputs, vec![("rtl".into(), "src/alu.v".into())]);
    assert_eq!(alu.outputs, vec![("net".into(), "out/alu.v".into())]);
    assert_eq!(
        alu.env,
        vec![("LM_LICENSE_FILE".into(), "1@lic.example.com".into())]
    );
    assert_eq!(
        alu.run,
        vec![
            "yosys -D FREQ=500 -e high -p \"read src/alu.v; write out/alu.v\"",
            "for f in $HOME; do echo \"$f\" ${f%.v}; done",
        ]
    );
    assert!(g.target("chip.fpu").unwrap().run[0].contains("-e low"));

    let top = g.target("chip.top").unwrap();
    assert_eq!(top.deps, vec!["chip.alu", "chip.fpu"]);
    assert_eq!(top.run, vec!["gcc out/alu.v out/fpu.v -o out/chip.v"]);

    assert!(
        g.symbols
            .iter()
            .any(|s| s.name == "chip.freq" && s.value == "500")
    );
    assert!(
        g.symbols
            .iter()
            .any(|s| s.name == "chip.alu.net" && s.owner.as_deref() == Some("chip.alu"))
    );

    // テキスト形式を経由しても同じ。
    assert_eq!(Graph::from_text(&g.to_text()).unwrap(), g);
}

#[test]
fn path_matching_and_parent_child() {
    let g = build(
        "\
Target gen
    Output
        h = gen/config.h
    Run
        echo > gen/config.h
Target app
    Input
        cfg = gen/config.h
    Run
        cat gen/config.h
    Target part
        Run
            echo ${cfg}
",
    );
    assert_eq!(g.target("app").unwrap().deps, vec!["gen"]);
    let part = g.target("app.part").unwrap();
    assert_eq!(part.parent.as_deref(), Some("app"));
    // 親の入出力を参照しても親には依存しない(親は子を待つので循環になるため)。
    assert_eq!(part.deps, vec!["gen"]);
    assert_eq!(g.topo_order().unwrap(), vec!["gen", "app.part", "app"]);
}

#[test]
fn reports_errors() {
    let cases = [
        ("x: int = 1\nx: int = 2\n", "already defined"),
        (
            "Namespace a:\n    x: int = 1\nNamespace a:\n    x: int = 2\n",
            "'a.x' is already defined",
        ),
        (
            "a: int = 1\nNamespace a:\n    x: int = 1\n",
            "already defined",
        ),
        (
            "Target t\n    Run\n        echo ${nope}\n",
            "'nope' is not defined",
        ),
        (
            "a: str = ${b}\nb: str = ${a}\nTarget t\n    Run\n        echo ${a}\n",
            "reference cycle",
        ),
        ("Target t\n    Run\n        echo ${f%.v}\n", "$${f%.v}"),
        (
            "Template s\n    Param\n        m: str\nEnable s As x\n",
            "missing argument 'm'",
        ),
        (
            "Template s\n    Run\n        x\nEnable s q=1 As x\n",
            "has no parameter 'q'",
        ),
        (
            "Target t\n    Run\n        Enable foo As bar\n",
            "only be used in the Run block of a managed",
        ),
        (
            "ManagedTarget m\n    Run\n        Enable nope As x\n",
            "no candidate named 'nope'",
        ),
        (
            "ManagedTarget m\n    Template c\n        Run\n            x\nEnable m.c As x\n",
            "candidate of a managed target",
        ),
        (
            "Target t\n    Pool lic\n    Run\n        x\n",
            "pool 'lic' is not defined",
        ),
        (
            "Target t\n    Output\n        o = ../x\n",
            "outside the work directory",
        ),
        (
            "Target a\n    Output\n        o = x\nTarget b\n    Output\n        o = x\n",
            "produced by both",
        ),
        (
            "Target a\n    Input\n        i = ${b.o}\n    Output\n        o = a.txt\nTarget b\n    Input\n        i = ${a.o}\n    Output\n        o = b.txt\n",
            "dependency cycle",
        ),
        (
            "Namespace n:\n    x: int = 1\nTarget t\n    Run\n        echo ${n}\n",
            "namespace, not a value",
        ),
        // 型: 値は展開した後で確かめる。使われていない変数も、Template の既定値も。
        (
            "jobs: int(1..64) = 0\n",
            "'jobs' must be int(1..64): 0 is outside int(1..64)",
        ),
        (
            "base: str = 5x\nfreq: float = ${base}\n",
            "'freq' must be float: '5x' is not a number",
        ),
        (
            "Template s\n    Param\n        e: enum(low, high) = max\n",
            "the default of 'e' must be enum(low, high): 'max' is not one of low, high",
        ),
        (
            "Template s\n    Param\n        e: enum(low, high)\nEnable s e=mid As x\n",
            "'x.e' must be enum(low, high): 'mid' is not one of low, high",
        ),
        ("lib: path = a b\n", "'lib' must be path"),
    ];
    for (src, expected) in cases {
        let e = build_err(src);
        assert!(e.contains(expected), "{src:?}\n=> {e}");
    }
}

#[test]
fn lints() {
    let out = build_files(&[(
        "Flowfile",
        "\
unused: str = 1
x: str = 1
Template never
    Run
        x
Namespace n:
    x: str = 2
    Target t
        Run
            echo ${x}
        Input
            a = in.txt
",
    )])
    .unwrap();
    let text: Vec<String> = out.lints.iter().map(ToString::to_string).collect();
    let all = text.join("\n");
    assert!(all.contains("unused variable 'unused'"), "{all}");
    assert!(
        all.contains("unused template (never enabled) 'never'"),
        "{all}"
    );
    assert!(all.contains("'x' shadows 'x'"), "{all}");
    assert!(all.contains("recommended order"), "{all}");

    // Enable で作った実体は「使われていないテンプレート」ではない。
    let out = build_files(&[(
        "Flowfile",
        "Template t\n    Run\n        true\nEnable t As inst\n",
    )])
    .unwrap();
    assert!(out.lints.is_empty(), "{:?}", out.lints);
}

#[test]
fn instantiates_managed_candidates_at_run_time() {
    let g = build(
        "\
Namespace chip:
    level: str = warn
    Target synth
        Output
            log = out/synth.log
        Run
            run_synth > ${log}
    ManagedTarget check
        Input
            log = ${synth.log}
        Run
            grep -q ERROR ${log} && Enable fix module=alu As alu
        Template fix
            Param
                module: str
            Output
                report = out/${module}.fix
            Run
                fix ${module} ${log} ${level} > ${report}
        ManagedTemplate deeper
            Run
                true
            Template inner
                Run
                    true
",
    );
    let m = g.target("chip.check").unwrap();
    assert_eq!(m.kind, Kind::Managed);
    assert_eq!(m.deps, vec!["chip.synth"]);
    assert_eq!(m.lookup, vec!["chip.check", "chip", ""]);
    assert!(m.candidates[0].starts_with("Template fix"));

    let req = EnableRequest {
        template: "fix".into(),
        args: vec![("module".into(), "alu".into())],
        name: "alu".into(),
    };
    let out = instantiate(
        &g,
        "chip.check",
        std::slice::from_ref(&req),
        Path::new("/nonexistent"),
    )
    .unwrap();
    assert_eq!(out.targets.len(), 1);
    let t = &out.targets[0];
    assert_eq!(t.name, "chip.check.alu");
    assert_eq!(t.parent.as_deref(), Some("chip.check"));
    assert_eq!(t.run, vec!["fix alu out/synth.log warn > out/alu.fix"]);
    // 親(ManagedTarget)の入力を参照しても、親ではなく元の生成元に依存する。
    assert_eq!(t.deps, vec!["chip.synth"]);
    assert!(
        out.symbols
            .iter()
            .any(|s| s.name == "chip.check.alu.report")
    );

    let bad = EnableRequest {
        template: "nope".into(),
        args: vec![],
        name: "x".into(),
    };
    assert!(instantiate(&g, "chip.check", &[bad], Path::new("/x")).is_err());

    let deeper = EnableRequest {
        template: "deeper".into(),
        args: vec![],
        name: "d".into(),
    };
    let out = instantiate(&g, "chip.check", &[deeper], Path::new("/x")).unwrap();
    let d = &out.targets[0];
    assert_eq!(d.kind, Kind::Managed);
    assert_eq!(d.lookup[0], "chip.check.d");
    assert!(d.candidates[0].starts_with("Template inner"));
}

#[test]
fn sources_are_recorded() {
    let out = build_files(&[
        ("Flowfile", "Namespace lib:\n    Source lib/tools.flow\n"),
        (
            "lib/tools.flow",
            "cc: str = gcc\nTarget t\n    Run\n        ${cc} --version\n",
        ),
    ])
    .unwrap();
    let g = out.graph;
    assert_eq!(g.sources.len(), 2);
    assert_eq!(g.sources[1].path, "lib/tools.flow");
    assert_eq!(g.target("lib.t").unwrap().run, vec!["gcc --version"]);
}

#[test]
fn environment_variables() {
    let home = std::env::var("HOME").unwrap();
    let g = build(
        "\
root: str = $Env{HOME}/tools
Target t
    Env
        TOOL = /opt/tool
        PATH = $Env{TOOL}/bin:$Env{PATH}
    Run
        echo ${root} $Env{TOOL} $$Env{X}
",
    );
    let t = g.target("t").unwrap();
    assert_eq!(
        t.run,
        vec![format!("echo {home}/tools /opt/tool $Env{{X}}")]
    );
    let path = std::env::var("PATH").unwrap();
    assert_eq!(
        t.env[1],
        ("PATH".to_string(), format!("/opt/tool/bin:{path}"))
    );
    let names: Vec<&str> = g.environ.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["HOME", "PATH"]);

    let e = build_err("Target t\n    Run\n        echo $Env{FM_SURELY_UNSET_VARIABLE_42}\n");
    assert!(e.contains("is not set"), "{e}");
}

#[test]
fn variants_override_variables() {
    let src = "\
Namespace chip:
    freq: int(100..1000) = 500
    Target synth
        Run
            synth --freq ${freq}
Variant slow
    chip.freq = 300
Variant bad
    chip.synth = 1
Variant crawl
    chip.freq = 10
";
    let map: HashMap<String, String> = [("Flowfile".to_string(), src.to_string())].into();
    let loader = move |p: &str| map.get(p).cloned();
    let base = build_from("Flowfile", &loader, Path::new("/x"), None)
        .unwrap()
        .graph;
    assert_eq!(
        base.target("chip.synth").unwrap().run,
        vec!["synth --freq 500"]
    );
    let slow = build_from("Flowfile", &loader, Path::new("/x"), Some("slow"))
        .unwrap()
        .graph;
    assert_eq!(
        slow.target("chip.synth").unwrap().run,
        vec!["synth --freq 300"]
    );
    let e = build_from("Flowfile", &loader, Path::new("/x"), Some("bad")).unwrap_err();
    assert!(e[0].message.contains("not a variable"), "{:?}", e);
    let e = build_from("Flowfile", &loader, Path::new("/x"), Some("nope")).unwrap_err();
    assert!(
        e[0].hint.as_deref().unwrap_or("").contains("slow, bad"),
        "{:?}",
        e
    );
    // 差し替えた値も、変数の型で確かめる。
    let e = build_from("Flowfile", &loader, Path::new("/x"), Some("crawl")).unwrap_err();
    assert!(
        e[0].message
            .contains("'chip.freq' must be int(100..1000): 10 is outside"),
        "{:?}",
        e
    );
    assert_eq!(
        e[0].loc.as_ref().unwrap().line,
        11,
        "points at the override"
    );
}
