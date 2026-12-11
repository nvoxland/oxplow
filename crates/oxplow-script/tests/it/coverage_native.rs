//! The bundled `cobertura` and `jacoco` collectors' native readers read
//! reports as the jq programs they replaced (`oxplow-config`'s `parsers/`,
//! kept as their reference) read them, and a large one within bounds.

use oxplow_coverage::CoverageReport;
use oxplow_script::runtime::{run_jaq, value_to_output};
use oxplow_script::{parse_report, Collector, CollectorKind, CollectorOutput};

fn by_jaq(name: &str, report: &str) -> CoverageReport {
    let program = oxplow_config::collectors::bundled_parser(name)
        .expect("bundled")
        .program;
    let tree = parse_report("xml", report).expect("xml");
    let value = run_jaq(program, &tree).expect("jaq");
    match value_to_output(CollectorKind::Coverage, value).expect("shape") {
        CollectorOutput::Coverage(c) => c,
        other => panic!("{other:?}"),
    }
}

fn native(name: &str, report: &str) -> CoverageReport {
    let out = Collector::bundled(name).expect("bundled").run(report);
    match out.expect("runs") {
        CollectorOutput::Coverage(c) => c,
        other => panic!("{other:?}"),
    }
}

fn same(name: &str, report: &str) {
    let native = native(name, report);
    assert_eq!(native, by_jaq(name, report), "{report}");
    assert!(!native.files.is_empty(), "{report}");
}

#[test]
fn a_cobertura_report_reads_as_the_jq_program_reads_it() {
    // A file in two classes, a method's own lines, a branch under both, a
    // number that isn't one, no hits, a class with no file, an escaped name.
    same(
        "cobertura",
        r#"<?xml version="1.0"?>
<!DOCTYPE coverage SYSTEM "x.dtd">
<coverage><sources><source>/a &amp; b</source><source> src </source><source/></sources>
<packages><package><classes>
  <class filename="a&amp;b.py"><methods>
      <method name="m" line-rate="0.5"><lines><line number="1" hits="2" condition-coverage="50% (1/2)"/></lines></method>
      <method name="n" line-rate="0"/><method name="o"/>
    </methods>
    <lines><line number="1" hits="2" condition-coverage="50% (1/2)"/><line number="2"/><line number="x" hits="1"/>
      <line number="3" hits="0.5" condition-coverage="none"/><line hits="1" condition-coverage="100% (2/2)"/></lines></class>
  <class filename="a&amp;b.py"><lines><line number="9" hits="1" condition-coverage="0% (0/4)"/></lines></class>
  <class name="nofile"><lines><line number="1" hits="1"/></lines></class>
  <class filename="empty.py"><lines/></class>
</classes></package></packages><line number="5" hits="1"/></coverage>"#,
    );
}

#[test]
fn a_jacoco_report_reads_as_the_jq_program_reads_it() {
    // Grouped packages, class counters beside the source file's, a counter
    // given twice, a file in two modules, the root package.
    same(
        "jacoco",
        r#"<report name="r"><sessioninfo id="s"/><group name="g"><package name="com/acme">
  <class name="com/acme/Foo"><method name="a"><counter type="METHOD" missed="5" covered="5"/></method><counter type="BRANCH" missed="9" covered="9"/></class>
  <sourcefile name="Foo.java"><line nr="1" mi="0" ci="4"/><line nr="2" mi="3" ci="0"/><line nr="x" ci="1"/><line nr="3"/>
    <counter type="BRANCH" missed="1" covered="3"/><counter type="BRANCH" missed="7" covered="7"/><counter type="METHOD" missed="1" covered="0"/><counter type="LINE" missed="1" covered="1"/></sourcefile>
  <sourcefile name="Bare.java"/><counter type="METHOD" missed="2" covered="2"/></package></group>
<group name="h"><package name="com/acme/"><sourcefile name="Foo.java"><line nr="8" ci="1"/></sourcefile></package></group>
<package name=""><sourcefile name="Root.java"><line nr="7" ci="1"/></sourcefile></package></report>"#,
    );
}

/// A project of 180,000 lines: the size of four that each ran the jq
/// program out of a worker's memory.
#[test]
fn a_big_coverage_report_is_read() {
    let lines = |one: &str| {
        let line = |n: u32| one.replace('N', &n.to_string());
        (1..=300).map(line).collect::<String>()
    };
    let cobertura = lines(r#"<line number="N" hits="1"/>"#);
    let jacoco = lines(r#"<line nr="N" mi="0" ci="4" mb="0" cb="0"/>"#);
    let (mut c, mut j) = (String::new(), String::new());
    for file in 0..600 {
        c += &format!(r#"<class filename="f{file}.py"><lines>{cobertura}</lines></class>"#);
        j += &format!(r#"<sourcefile name="F{file}.java">{jacoco}</sourcefile>"#);
    }
    let reports = [
        ("cobertura", format!("<coverage>{c}</coverage>")),
        (
            "jacoco",
            format!(r#"<report><package name="p">{j}</package></report>"#),
        ),
    ];
    for (name, report) in reports {
        let read = native(name, &report);
        let covered: usize = read.files.values().map(|f| f.covered.len()).sum();
        assert_eq!((read.files.len(), covered), (600, 180_000), "{name}");
    }
}
