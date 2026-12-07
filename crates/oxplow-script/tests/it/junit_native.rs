//! The bundled `junit` collector's native reader reads reports as the jq
//! program it replaced (`oxplow-config`'s `parsers/junit.jq`, kept as its
//! reference) reads them, and holds little more than the report itself.

use oxplow_script::runtime::{run_jaq, value_to_output};
use oxplow_script::{parse_report, CollectorKind, CollectorOutput};

fn by_jaq(report: &str) -> oxplow_coverage::TestReport {
    let program = oxplow_config::collectors::bundled_parser("junit")
        .expect("bundled")
        .program;
    let tree = parse_report("xml", report).expect("xml");
    let value = run_jaq(program, &tree).expect("jaq");
    match value_to_output(CollectorKind::Test, value).expect("shape") {
        CollectorOutput::Test(t) => t,
        other => panic!("{other:?}"),
    }
}

fn same(report: &str) {
    assert_eq!(
        oxplow_script::helpers::junit_tests(report).expect("native"),
        by_jaq(report),
        "{report}"
    );
}

#[test]
fn a_bun_report_with_nested_suites_reads_as_the_jq_program_reads_it() {
    same(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="bun test" tests="3">
  <testsuite name="src/a.test.ts" file="src/a.test.ts" tests="2">
    <testcase name="adds" classname="" time="0.000072" file="src/a.test.ts" />
    <testsuite name="describe block">
      <testcase name="nested" classname="describe" time="1.5"><skipped/></testcase>
    </testsuite>
    <testcase name="breaks" classname="" time="0.25"><failure message="expected 1 &amp; got 2" type="AssertionError">at a.test.ts:9
  &lt;detail&gt; &#65; &quot;q&quot;</failure></testcase>
  </testsuite>
  <testsuite name="empty"/>
</testsuites>"#,
    );
}

#[test]
fn the_edges_read_as_the_jq_program_reads_them() {
    // A bare testsuite root; an error beats a skip; the first failure's
    // message wins; a failure with no message and no text has none; a case
    // with no time; a case outside any suite; a nested testcase's failure
    // counts for its outer case; CDATA text.
    same(
        r#"<testsuite name="s">
  <testcase classname="c" name="e"><skipped/><error message="boom"/></testcase>
  <testcase classname="c" name="f"><failure message="first">one</failure><failure message="second">two</failure></testcase>
  <testcase classname="c" name="g"><failure/></testcase>
  <testcase classname="c" name="h"/>
  <testcase classname="c" name="i"><system-out><failure message="deep"/></system-out></testcase>
  <testcase classname="c" name="j"><failure><![CDATA[<raw> & text]]></failure></testcase>
  <testcase classname="c" name="k" time="2"/>
</testsuite>"#,
    );
    same(
        r#"<root><testcase name="lost"/><other><testsuite name="deep"><testcase name="x"/></testsuite></other></root>"#,
    );
}

/// A 25 MB report (the size that ran the jq program out of a worker's
/// 512 MB) is read in one linear pass: within a budget that program took
/// minutes to meet, and holding about what the report is, not twenty times it.
#[test]
fn a_big_report_is_read_within_a_budget_and_a_memory_bound() {
    let one = r#"<testsuite name="s"><testcase classname="c" name="a" time="0.5"/><testcase classname="c" name="b"><failure message="m">body</failure></testcase></testsuite>"#;
    let big = format!("<testsuites>{}</testsuites>", one.repeat(160_000));
    assert!(big.len() > 20 * 1000 * 1000, "{}", big.len());
    let before = max_rss();
    let started = std::time::Instant::now();
    let out = oxplow_script::Collector::bundled("junit")
        .expect("bundled")
        .run(&big)
        .expect("runs");
    let suites = out.as_test().map_or(0, |t| t.suites.len());
    assert_eq!(suites, 160_000);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    // The output (a few strings a case) and slack: not 20 times the report.
    let grew = max_rss() - before;
    assert!(
        grew < 5 * big.len() as u64,
        "grew {} MB",
        grew / (1024 * 1024)
    );
}

/// The most memory this process has held, in bytes.
fn max_rss() -> u64 {
    // SAFETY: `getrusage` fills the struct it is given.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    // Bytes on macOS, kilobytes on Linux.
    let rss = usage.ru_maxrss as u64;
    if cfg!(target_os = "macos") {
        rss
    } else {
        rss * 1024
    }
}
