//! `maintainer-mode audit`: the open advisories of the packages that a
//! system holds, judged on the machine of its owner. It reads the feed of
//! `GET /api/v1/advisories`, the store paths of a closure, and what the
//! owner's own package set says about each attribute of the feed. It sends
//! nothing.
//!
//! The join is by derivation name. The evaluation of the owner gives the
//! name of each attribute of the feed, such as `inetutils-2.7`, and a store
//! path holds that name after its hash. No name is parsed into a package
//! and a version: the version comes from the evaluation too.

use anyhow::{Context, Result, bail};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use crate::advisories::{Entry, Feed, SCHEMA};
use crate::affected::{self, Check, Verdict};
use crate::severity::{Band, Worst};

/// The exit code of an audit with a finding that fails the policy, so a
/// script can tell a broken tool apart from an answer it did not want.
pub const EXIT_POLICY_FAILED: i32 = 4;

/// The files that `--out` writes in its directory.
pub const REPORT_TEXT: &str = "report.txt";
pub const REPORT_JSON: &str = "report.json";
pub const SUMMARY: &str = "summary";

/// A store path is `<store>/<hash>-<name>`, and the hash has 32 characters.
const STORE_HASH_LEN: usize = 32;

/// CISA's word for an advisory that is exploited in the wild.
const EXPLOITED: &str = "active";

/// The text report names an EPSS chance from this value up. Most CVEs are
/// far below it, and "EPSS 0%" on each line says nothing.
const EPSS_SHOWN: f64 = 0.01;

/// A title longer than this is cut in the text report.
const TITLE_WIDTH: usize = 72;

/// What the owner's package set says about one attribute of the feed.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Candidate {
    pub attr: String,
    /// The derivation name, such as `inetutils-2.7`.
    pub name: String,
    pub version: String,
    /// The output names. A store path of another output than `out` ends
    /// with the output name, such as `inetutils-2.7-man`.
    #[serde(default)]
    pub outputs: Vec<String>,
}

/// When an affected advisory fails the audit. Each rule that is set counts
/// alone: one rule that matches is enough.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailOn {
    /// CISA saw the advisory exploited in the wild.
    #[serde(default)]
    pub exploited: bool,
    /// The EPSS chance of exploitation is at or over this, from 0 to 1.
    #[serde(default)]
    pub epss: Option<f64>,
    /// The worst CVE of the advisory is in this band or a worse one.
    #[serde(default)]
    pub severity: Option<Band>,
}

/// An advisory that the owner accepts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allow {
    /// A tracker code such as `NIXPKGS-2026-0082`, or a CVE id.
    pub id: String,
    pub reason: String,
    /// The last day the entry counts. Without it, the entry never expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<NaiveDate>,
}

/// The policy of an audit. The default fails nothing and allows nothing:
/// every finding is a warning.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default)]
    pub fail: FailOn,
    #[serde(default)]
    pub allow: Vec<Allow>,
}

/// How sure the audit is that the version of the system is affected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    /// An affected range holds the version.
    Affected,
    /// The ranges do not tell. The advisory counts as open, as on the site,
    /// but it never fails the policy.
    UnknownRange,
}

/// What the policy makes of a finding. The order is the order of the text
/// report: the worst comes last, where a failed build shows its log.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Allowed {
        reason: String,
        until: Option<NaiveDate>,
    },
    Warn {
        /// An allow entry for the advisory that is past its last day.
        expired: Option<NaiveDate>,
    },
    Fail {
        /// The rules of the policy that match, as text.
        rules: Vec<String>,
        expired: Option<NaiveDate>,
    },
}

impl Outcome {
    fn rank(&self) -> u8 {
        match self {
            Outcome::Allowed { .. } => 0,
            Outcome::Warn { .. } => 1,
            Outcome::Fail { .. } => 2,
        }
    }

    fn word(&self) -> &'static str {
        match self {
            Outcome::Allowed { .. } => "allow",
            Outcome::Warn { .. } => "warn",
            Outcome::Fail { .. } => "fail",
        }
    }
}

/// Master is not affected: a newer nixpkgs clears the finding.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Fix {
    /// The version in master.
    pub master: String,
    /// The release that fixed the advisory, when the ranges name it.
    pub fixed_in: Option<String>,
}

/// One open advisory on one package of the closure.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    pub attr: String,
    /// The derivation name that the closure holds.
    pub name: String,
    pub version: String,
    pub code: String,
    pub cves: Vec<String>,
    pub title: String,
    pub url: String,
    pub severity: Worst,
    #[serde(rename = "match")]
    pub matched: Match,
    pub fix: Option<Fix>,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// The count of findings of each outcome.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Counts {
    pub packages: usize,
    pub fail: usize,
    pub warn: usize,
    pub allowed: usize,
    /// Findings that a newer nixpkgs clears, of any outcome.
    pub fixed_in_master: usize,
}

/// The answer of an audit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    /// The nixpkgs revision of the feed.
    pub rev: String,
    /// The day the audit takes as today: the day the feed read the tracker.
    pub today: Option<NaiveDate>,
    /// The store paths read.
    pub closure: usize,
    pub counts: Counts,
    /// Sorted for the text report: allowed, then warnings, then failures.
    pub findings: Vec<Finding>,
}

impl Report {
    pub fn failed(&self) -> bool {
        self.counts.fail > 0
    }
}

/// The name of a store path: what follows the hash. A line that is not a
/// store path gives nothing.
fn store_name(path: &str) -> Option<&str> {
    let base = path.trim().rsplit('/').next()?;
    let (hash, name) = base.split_at_checked(STORE_HASH_LEN)?;
    let name = name.strip_prefix('-')?;
    (hash.chars().all(|c| c.is_ascii_alphanumeric()) && !name.is_empty()).then_some(name)
}

/// The names of the store paths of a closure, one path per line.
pub fn closure_names(paths: &str) -> HashSet<&str> {
    paths.lines().filter_map(store_name).collect()
}

/// The name under which the closure holds an output of the candidate.
fn held<'a>(c: &'a Candidate, names: &HashSet<&str>) -> Option<&'a str> {
    if names.contains(c.name.as_str()) {
        return Some(&c.name);
    }
    c.outputs
        .iter()
        .any(|o| names.contains(format!("{}-{o}", c.name).as_str()))
        .then_some(&c.name)
}

/// The allow entry of an advisory: one that names its code or one of its
/// CVEs. An entry that still counts wins over an expired one.
fn allowed<'a>(
    policy: &'a Policy,
    e: &Entry,
    today: Option<NaiveDate>,
) -> Option<(&'a Allow, bool)> {
    let live = |a: &Allow| match (a.until, today) {
        (Some(until), Some(today)) => today <= until,
        // no last day, or a feed that does not say when it was read
        _ => true,
    };
    let mut matching = policy
        .allow
        .iter()
        .filter(|a| a.id == e.advisory.code || e.advisory.cves.contains(&a.id))
        .map(|a| (a, live(a)));
    let first = matching.next()?;
    if first.1 {
        return Some(first);
    }
    Some(matching.find(|(_, live)| *live).unwrap_or(first))
}

/// The rules of the policy that an affected advisory matches.
fn broken_rules(fail: &FailOn, severity: &Worst) -> Vec<String> {
    let mut rules = Vec::new();
    if fail.exploited && severity.exploitation.as_deref() == Some(EXPLOITED) {
        rules.push("exploited in the wild".to_string());
    }
    if let (Some(limit), Some(epss)) = (fail.epss, severity.epss) {
        if epss >= limit {
            rules.push(format!(
                "EPSS {} is at or over {}",
                percent(epss),
                percent(limit)
            ));
        }
    }
    if let (Some(limit), Some(band)) = (fail.severity, severity.band) {
        if band >= limit {
            rules.push(format!("{} is at or over {}", band.word(), limit.word()));
        }
    }
    rules
}

fn percent(chance: f64) -> String {
    format!("{:.0}%", chance * 100.0)
}

/// What the policy makes of one advisory on one package.
fn outcome(policy: &Policy, e: &Entry, matched: Match, today: Option<NaiveDate>) -> Outcome {
    // an entry that still counts ends the question
    let expired = match allowed(policy, e, today) {
        Some((a, true)) => {
            return Outcome::Allowed {
                reason: a.reason.clone(),
                until: a.until,
            };
        }
        Some((a, false)) => a.until,
        None => None,
    };

    // a range that does not tell never fails: the data can be wrong
    if matched == Match::UnknownRange {
        return Outcome::Warn { expired };
    }

    let rules = broken_rules(&policy.fail, &e.severity);
    if rules.is_empty() {
        return Outcome::Warn { expired };
    }
    Outcome::Fail { rules, expired }
}

/// Master is not affected by this advisory, and since which release.
fn fix_of(e: &Entry, master: &str) -> Option<Fix> {
    let fixed_in = match &e.verdict {
        Verdict::Behind { fixed_in, .. } | Verdict::Fixed { fixed_in } => fixed_in.clone(),
        Verdict::Affects | Verdict::Unknown => return None,
    };
    Some(Fix {
        master: master.to_string(),
        fixed_in,
    })
}

/// Judges each candidate that the closure holds against the advisories of
/// its attribute, with the version that the candidate has.
pub fn audit(feed: &Feed, candidates: &[Candidate], closure: &str, policy: &Policy) -> Report {
    let names = closure_names(closure);
    let today = feed.tracker_at.map(|t| t.date_naive());
    let mut findings = Vec::new();
    // two attributes can give the same derivation, such as an alias
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();

    for c in candidates {
        let Some(package) = feed.packages.get(&c.attr) else {
            continue;
        };
        let Some(name) = held(c, &names) else {
            continue;
        };

        for e in &package.advisories {
            let a = &e.advisory;
            let matched = match affected::check(&a.ranges, &a.title, &c.attr, &c.version) {
                Check::NotAffected => continue,
                Check::Affected => Match::Affected,
                Check::Unknown => Match::UnknownRange,
            };
            if !seen.insert((name.to_string(), a.code.clone())) {
                continue;
            }
            findings.push(Finding {
                attr: c.attr.clone(),
                name: name.to_string(),
                version: c.version.clone(),
                code: a.code.clone(),
                cves: a.cves.clone(),
                title: a.title.clone(),
                url: a.url(),
                severity: e.severity.clone(),
                matched,
                fix: fix_of(e, &package.version),
                outcome: outcome(policy, e, matched, today),
            });
        }
    }

    // a package goes where its worst finding goes, and its findings stay together
    let mut worst: BTreeMap<String, u8> = BTreeMap::new();
    for f in &findings {
        let rank = worst.entry(f.name.clone()).or_default();
        *rank = (*rank).max(f.outcome.rank());
    }
    findings.sort_by(|a, b| {
        (worst[&a.name], &a.name, a.outcome.rank())
            .cmp(&(worst[&b.name], &b.name, b.outcome.rank()))
            .then(a.severity.band.cmp(&b.severity.band))
            .then(a.code.cmp(&b.code))
    });

    let count = |rank: u8| findings.iter().filter(|f| f.outcome.rank() == rank).count();
    let counts = Counts {
        packages: worst.len(),
        allowed: count(0),
        warn: count(1),
        fail: count(2),
        fixed_in_master: findings.iter().filter(|f| f.fix.is_some()).count(),
    };
    Report {
        rev: feed.rev.clone(),
        today,
        closure: names.len(),
        counts,
        findings,
    }
}

/// `critical 9.8, exploited in the wild, EPSS 99%`.
fn severity_text(s: &Worst) -> String {
    let mut parts = Vec::new();
    match (s.band, s.cvss) {
        (Some(band), Some(cvss)) => parts.push(format!("{} {cvss:.1}", band.word())),
        (Some(band), None) => parts.push(band.word().to_string()),
        _ => parts.push("no score".to_string()),
    }
    if s.exploitation.as_deref() == Some(EXPLOITED) {
        parts.push("exploited in the wild".to_string());
    }
    if let Some(epss) = s.epss.filter(|e| *e >= EPSS_SHOWN) {
        parts.push(format!("EPSS {}", percent(epss)));
    }
    parts.join(", ")
}

fn cut(title: &str) -> String {
    if title.chars().count() <= TITLE_WIDTH {
        return title.to_string();
    }
    let short: String = title.chars().take(TITLE_WIDTH).collect();
    format!("{}…", short.trim_end())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Report {
    /// One line that says what the audit found.
    pub fn summary(&self) -> String {
        let c = &self.counts;
        if self.findings.is_empty() {
            return format!(
                "maintainer-mode audit: no open advisory in {}",
                plural(self.closure, "store path", "store paths")
            );
        }
        let mut line = format!(
            "maintainer-mode audit: {} with an open advisory: {} the policy, {} warn, {} allowed",
            plural(c.packages, "package", "packages"),
            plural(c.fail, "advisory fails", "advisories fail"),
            c.warn,
            c.allowed,
        );
        if c.fixed_in_master > 0 {
            line.push_str(&format!(
                "; a newer nixpkgs clears {} of them",
                c.fixed_in_master
            ));
        }
        line
    }

    /// The report as text: one block per package, the failures last, then
    /// the summary. A failed build shows the end of its log.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let mut package = "";
        for f in &self.findings {
            // the heading of a package, once
            if f.name != package {
                package = &f.name;
                out.push_str(&format!("\n{} ({})\n", f.name, f.attr));
            }

            out.push_str(&format!(
                "  {:<5} {}  {}\n",
                f.outcome.word(),
                f.code,
                severity_text(&f.severity)
            ));
            out.push_str(&format!("        {}\n", cut(&f.title)));
            if f.matched == Match::UnknownRange {
                out.push_str("        the affected range is unknown\n");
            }
            if let Some(fix) = &f.fix {
                let since = fix
                    .fixed_in
                    .as_ref()
                    .map(|v| format!(", fixed in {v}"))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "        master has {}{since}: a newer nixpkgs clears it\n",
                    fix.master
                ));
            }

            // why the policy says so
            match &f.outcome {
                Outcome::Allowed { reason, until } => {
                    let until = until.map(|d| format!(" until {d}")).unwrap_or_default();
                    out.push_str(&format!("        allowed{until}: {reason}\n"));
                }
                Outcome::Warn { expired } | Outcome::Fail { expired, .. } => {
                    if let Some(day) = expired {
                        out.push_str(&format!("        its allow entry ended on {day}\n"));
                    }
                }
            }
            if let Outcome::Fail { rules, .. } = &f.outcome {
                out.push_str(&format!("        fails the policy: {}\n", rules.join("; ")));
                out.push_str(&format!("        {}\n", f.url));
            }
        }
        if !self.findings.is_empty() {
            out.push('\n');
        }
        out.push_str(&self.summary());
        out.push('\n');
        out
    }

    /// Writes the text, the JSON and the summary line in a directory.
    pub fn write(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let files = [
            (REPORT_TEXT, self.text()),
            (REPORT_JSON, serde_json::to_string_pretty(self)?),
            (SUMMARY, format!("{}\n", self.summary())),
        ];
        for (name, text) in files {
            let path = dir.join(name);
            std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))?;
        }
        Ok(())
    }
}

fn read<T: serde::de::DeserializeOwned>(path: &Path, what: &str) -> Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not {what}", path.display()))
}

/// A feed of a schema that this version reads.
pub fn checked(feed: Feed) -> Result<Feed> {
    if feed.schema != SCHEMA {
        bail!(
            "the advisories have schema {}, and this version reads schema {SCHEMA}",
            feed.schema
        );
    }
    Ok(feed)
}

pub fn load_feed(path: &Path) -> Result<Feed> {
    checked(read(path, "a copy of /api/v1/advisories")?)
}

pub fn load_candidates(path: &Path) -> Result<Vec<Candidate>> {
    read(path, "a list of attr, name, version and outputs")
}

pub fn load_policy(path: &Path) -> Result<Policy> {
    read(path, "a policy")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advisories::tests::sample;

    const HASH: &str = "6x42rryzanpwg062zw72v5mbhijfrdbh";
    const EXPLOITED_CODE: &str = "NIXPKGS-2026-0082";
    const LOW_CODE: &str = "NIXPKGS-2026-0659";

    fn feed() -> Feed {
        let (s, index, h) = sample();
        crate::advisories::feed(&s, &index, &h)
    }

    fn candidate(attr: &str, version: &str, outputs: &[&str]) -> Candidate {
        Candidate {
            attr: attr.into(),
            name: format!("{attr}-{version}"),
            version: version.into(),
            outputs: outputs.iter().map(|o| o.to_string()).collect(),
        }
    }

    fn closure(names: &[&str]) -> String {
        names
            .iter()
            .map(|n| format!("/nix/store/{HASH}-{n}\n"))
            .collect()
    }

    fn codes(r: &Report) -> Vec<(&str, &str)> {
        r.findings
            .iter()
            .map(|f| (f.code.as_str(), f.outcome.word()))
            .collect()
    }

    /// A package of the closure with an affected version gives one finding
    /// per open advisory, and the default policy only warns. It audits a
    /// closure that holds inetutils 2.7 and reads the findings.
    #[test]
    fn an_affected_package_of_the_closure_is_a_warning_by_default() {
        let r = audit(
            &feed(),
            &[candidate("inetutils", "2.7", &["out"])],
            &closure(&["inetutils-2.7", "hello-2.12"]),
            &Policy::default(),
        );
        assert_eq!(codes(&r), [(LOW_CODE, "warn"), (EXPLOITED_CODE, "warn")]);
        assert_eq!((r.closure, r.counts.packages, r.counts.warn), (2, 1, 2));
        assert!(!r.failed());
        let f = &r.findings[1];
        assert_eq!(
            (f.attr.as_str(), f.name.as_str()),
            ("inetutils", "inetutils-2.7")
        );
        assert_eq!(f.matched, Match::Affected);
        assert_eq!(
            f.url,
            "https://tracker.security.nixos.org/issues/NIXPKGS-2026-0082"
        );
    }

    /// The join is the whole derivation name, alone or with an output name.
    /// It audits closures that hold another output, a name that only starts
    /// the same, and no output at all.
    #[test]
    fn a_store_path_matches_by_its_whole_name_or_an_output_of_it() {
        let c = [candidate("inetutils", "2.7", &["out", "man"])];
        let found = |names: &[&str]| {
            !audit(&feed(), &c, &closure(names), &Policy::default())
                .findings
                .is_empty()
        };
        assert!(found(&["inetutils-2.7-man"]));
        assert!(!found(&["inetutils-2.7-dev"]));
        assert!(!found(&["inetutils-2.7.1"]));
        assert!(!found(&["hello-2.12"]));
        // a line that is not a store path is not read
        assert!(closure_names("inetutils-2.7\n\n/nix/store/short-x\n").is_empty());
    }

    /// The version of the system decides, not the version of master. It
    /// audits unbound at the fixed version, then at an older version, and
    /// reads the hint that a newer nixpkgs clears the finding.
    #[test]
    fn the_version_of_the_system_decides() {
        let run = |version: &str| {
            audit(
                &feed(),
                &[candidate("unbound", version, &["out"])],
                &closure(&[&format!("unbound-{version}")]),
                &Policy::default(),
            )
        };
        assert!(run("1.26.1").findings.is_empty());

        let r = run("1.25.0");
        assert_eq!(codes(&r), [("NIXPKGS-2026-2615", "warn")]);
        assert_eq!(
            r.findings[0].fix,
            Some(Fix {
                master: "1.26.1".into(),
                fixed_in: Some("1.26.1".into())
            })
        );
        assert_eq!(r.counts.fixed_in_master, 1);
        assert!(
            r.text()
                .contains("master has 1.26.1, fixed in 1.26.1: a newer nixpkgs clears it")
        );
    }

    /// Each rule of the policy fails an advisory alone, and a rule that is
    /// not set fails nothing. It audits inetutils 2.7 under one rule at a
    /// time and reads which advisory fails and why.
    #[test]
    fn a_rule_of_the_policy_fails_the_advisory_that_matches() {
        let run = |fail: FailOn| {
            audit(
                &feed(),
                &[candidate("inetutils", "2.7", &["out"])],
                &closure(&["inetutils-2.7"]),
                &Policy {
                    fail,
                    allow: Vec::new(),
                },
            )
        };
        let rules = |r: &Report| match &r.findings.last().unwrap().outcome {
            Outcome::Fail { rules, .. } => rules.clone(),
            other => panic!("not a failure: {other:?}"),
        };

        let r = run(FailOn {
            exploited: true,
            ..Default::default()
        });
        assert_eq!(codes(&r), [(LOW_CODE, "warn"), (EXPLOITED_CODE, "fail")]);
        assert_eq!(rules(&r), ["exploited in the wild"]);
        assert!(r.failed());

        let r = run(FailOn {
            epss: Some(0.5),
            ..Default::default()
        });
        assert_eq!(rules(&r), ["EPSS 99% is at or over 50%"]);

        let r = run(FailOn {
            severity: Some(Band::High),
            ..Default::default()
        });
        assert_eq!(rules(&r), ["critical is at or over high"]);
        assert_eq!(r.counts.fail, 1);

        // the low advisory fails only from its own band down
        let r = run(FailOn {
            severity: Some(Band::Low),
            ..Default::default()
        });
        assert_eq!(r.counts.fail, 2);
    }

    /// A range that the audit cannot read warns and never fails. It audits a
    /// version that is no release under the strictest policy.
    #[test]
    fn an_unknown_range_never_fails() {
        let r = audit(
            &feed(),
            &[candidate("inetutils", "0-unstable-2026-01-01", &["out"])],
            &closure(&["inetutils-0-unstable-2026-01-01"]),
            &Policy {
                fail: FailOn {
                    exploited: true,
                    epss: Some(0.0),
                    severity: Some(Band::Low),
                },
                allow: Vec::new(),
            },
        );
        assert_eq!(r.counts.warn, 2);
        assert!(r.findings.iter().all(|f| f.matched == Match::UnknownRange));
        assert!(r.text().contains("the affected range is unknown"));
    }

    /// An allow entry takes an advisory off the failures until its last
    /// day, by tracker code or by CVE. The day of the feed is today: the
    /// sample feed read the tracker on 2026-12-10. It audits with an entry
    /// that ends later, one that ends that day, and one that ended before.
    #[test]
    fn an_allow_entry_counts_until_its_last_day() {
        let run = |id: &str, until: Option<&str>| {
            audit(
                &feed(),
                &[candidate("inetutils", "2.7", &["out"])],
                &closure(&["inetutils-2.7"]),
                &Policy {
                    fail: FailOn {
                        exploited: true,
                        ..Default::default()
                    },
                    allow: vec![Allow {
                        id: id.into(),
                        reason: "telnetd is not enabled".into(),
                        until: until.map(|d| d.parse().unwrap()),
                    }],
                },
            )
        };

        let r = run(EXPLOITED_CODE, Some("2027-01-15"));
        assert_eq!(codes(&r), [(EXPLOITED_CODE, "allow"), (LOW_CODE, "warn")]);
        assert!(!r.failed());
        assert!(
            r.text()
                .contains("allowed until 2027-01-15: telnetd is not enabled")
        );

        assert!(!run("CVE-2026-24061", None).failed());
        assert!(!run(EXPLOITED_CODE, Some("2026-12-10")).failed());

        let r = run(EXPLOITED_CODE, Some("2026-12-09"));
        assert!(r.failed());
        assert!(r.text().contains("its allow entry ended on 2026-12-09"));
    }

    /// The text ends with the failures and the summary, because a failed
    /// build shows the end of its log. It audits two packages, one of which
    /// fails, and reads the order of the text.
    #[test]
    fn the_text_ends_with_the_failures_and_the_summary() {
        let r = audit(
            &feed(),
            &[
                candidate("inetutils", "2.7", &["out"]),
                candidate("unbound", "1.25.0", &["out"]),
            ],
            &closure(&["inetutils-2.7", "unbound-1.25.0"]),
            &Policy {
                fail: FailOn {
                    exploited: true,
                    ..Default::default()
                },
                allow: Vec::new(),
            },
        );
        let text = r.text();
        let at = |needle: &str| {
            text.find(needle)
                .unwrap_or_else(|| panic!("{needle}: {text}"))
        };
        assert!(at("unbound-1.25.0 (unbound)") < at("inetutils-2.7 (inetutils)"));
        assert!(
            at("fail  NIXPKGS-2026-0082  critical 9.8, exploited in the wild, EPSS 99%")
                < at("maintainer-mode audit:")
        );
        assert!(text.ends_with(
            "maintainer-mode audit: 2 packages with an open advisory: 1 advisory fails the policy, 2 warn, 0 allowed; a newer nixpkgs clears 1 of them\n"
        ));

        let clean = audit(&feed(), &[], &closure(&["hello-2.12"]), &Policy::default());
        assert_eq!(
            clean.text(),
            "maintainer-mode audit: no open advisory in 1 store path\n"
        );
    }

    /// A policy with a misspelt field and a feed of another schema are
    /// errors, not an audit that passes. It reads both from JSON.
    #[test]
    fn a_misspelt_policy_and_another_schema_are_refused() {
        assert!(serde_json::from_str::<Policy>(r#"{"fail": {"exploted": true}}"#).is_err());
        let p: Policy = serde_json::from_str(
            r#"{"fail": {"severity": "high"}, "allow": [{"id": "CVE-1", "reason": "r", "until": "2027-01-15"}]}"#,
        )
        .unwrap();
        assert_eq!(p.fail.severity, Some(Band::High));
        assert_eq!(p.allow[0].until, "2027-01-15".parse().ok());

        let mut f = feed();
        f.schema = SCHEMA + 1;
        assert!(checked(f).is_err());
    }
}
