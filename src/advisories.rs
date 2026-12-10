//! Every open advisory of nixpkgs in one answer: `GET /api/v1/advisories`.
//! A tool reads the answer once and judges a system on the machine of its
//! owner, so no closure leaves that machine. `maintainer-mode audit` is that
//! tool.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::affected::Verdict;
use crate::area::Index;
use crate::health::{Advisory, Health};
use crate::severity::Worst;
use crate::web::Snapshot;

/// The version of the answer. A reader refuses a schema it does not know.
pub const SCHEMA: u32 = 1;

/// The answer of `GET /api/v1/advisories`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feed {
    pub schema: u32,
    /// The nixpkgs revision of the index that gave the master versions.
    pub rev: String,
    /// When the server last read the security tracker. An audit uses this
    /// time as "now", so the same feed always gives the same answer.
    pub tracker_at: Option<DateTime<Utc>>,
    /// attribute → the package and its open advisories.
    pub packages: BTreeMap<String, Package>,
}

/// One nixpkgs attribute with an open advisory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Package {
    pub pname: String,
    /// The version in master, at `rev`.
    pub version: String,
    /// The worst severity comes first.
    pub advisories: Vec<Entry>,
}

/// One open advisory, as `GET /api/v1/packages/<name>` gives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    #[serde(flatten)]
    pub advisory: Advisory,
    pub severity: Worst,
    /// The verdict against master and the channels that the server reads.
    pub verdict: Verdict,
}

/// The feed of the current index: each attribute of the index that has an
/// open advisory, whatever its verdict. An advisory fixed in master stays,
/// because the reader can run an older nixpkgs.
pub(crate) fn feed(s: &Snapshot, index: &Index, h: &Health) -> Feed {
    let mut packages = BTreeMap::new();
    for attr in h.advisories.keys() {
        // the tracker can name an attribute that nixpkgs no longer has
        let Some(indexed) = index.pkgs.get(attr) else {
            continue;
        };

        // an advisory whose nixpkgs issue is closed is not open
        let open: Vec<&Advisory> = crate::catalog::judged(h, s, attr)
            .into_iter()
            .map(|(advisory, _)| advisory)
            .collect();
        if open.is_empty() {
            continue;
        }

        let advisories = crate::catalog::package::rated(h, &open)
            .into_iter()
            .map(|(advisory, severity)| Entry {
                advisory: advisory.clone(),
                severity,
                verdict: h.verdict(attr, &advisory.code).clone(),
            })
            .collect();
        packages.insert(
            attr.clone(),
            Package {
                pname: indexed.pname.clone(),
                version: indexed.version.clone(),
                advisories,
            },
        );
    }
    Feed {
        schema: SCHEMA,
        rev: index.rev.clone(),
        tracker_at: h.tracker_at,
        packages,
    }
}

/// The feed of what the server holds now, as the JSON of the endpoint.
pub(crate) fn value(app: &crate::web::App) -> serde_json::Value {
    let s = app.snap();
    let h = app.health.read().unwrap().clone();
    let index = app.index.read().unwrap();
    serde_json::json!(feed(&s, &index, &h))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::affected::Ranges;
    use crate::area::Package as Indexed;
    use crate::channels::Channels;
    use crate::model::Issue;
    use crate::severity::{Band, Cve};
    use chrono::TimeZone;

    const CLOSED_ISSUE: u64 = 500_001;

    fn advisory(code: &str, cve: &str, title: &str, range: &str) -> Advisory {
        Advisory {
            code: code.into(),
            cves: vec![cve.into()],
            title: title.into(),
            issue: None,
            ranges: vec![Ranges {
                cve: Some(cve.into()),
                constraints: vec![("affected".into(), range.into())],
            }],
        }
    }

    /// An index, the health data and a snapshot with three attributes:
    /// `inetutils` 2.7 with a critical exploited advisory and a low one,
    /// `unbound` 1.26.1 with an advisory that master fixed, and `closed` with
    /// an advisory whose nixpkgs issue is closed.
    pub(crate) fn sample() -> (Snapshot, Index, Health) {
        let mut index = Index {
            rev: "696cd32ccac6".into(),
            ..Default::default()
        };
        for (attr, version) in [
            ("inetutils", "2.7"),
            ("unbound", "1.26.1"),
            ("closed", "1.0"),
        ] {
            index.pkgs.insert(
                attr.into(),
                Indexed {
                    pname: attr.into(),
                    version: version.into(),
                    ..Default::default()
                },
            );
        }

        let seen = Utc.with_ymd_and_hms(2026, 12, 10, 7, 0, 0).unwrap();
        let mut h = Health {
            tracker_at: Some(seen),
            ..Default::default()
        };
        h.cves.insert(
            "CVE-2026-24061".into(),
            Cve {
                band: Some(Band::Critical),
                cvss: Some(9.8),
                epss: Some(0.9925),
                exploitation: Some("active".into()),
                ..Default::default()
            },
        );
        h.cves.insert(
            "CVE-2026-32772".into(),
            Cve {
                band: Some(Band::Low),
                cvss: Some(3.4),
                ..Default::default()
            },
        );
        h.advisories.insert(
            "inetutils".into(),
            vec![
                advisory(
                    "NIXPKGS-2026-0659",
                    "CVE-2026-32772",
                    "telnet reads memory",
                    "=<2.7",
                ),
                advisory(
                    "NIXPKGS-2026-0082",
                    "CVE-2026-24061",
                    "telnetd bypass",
                    "=<2.7",
                ),
            ],
        );
        h.advisories.insert(
            "unbound".into(),
            vec![advisory(
                "NIXPKGS-2026-2615",
                "CVE-2026-26001",
                "unbound: security issues < 1.26.1",
                "<1.26.1",
            )],
        );
        let mut closed = advisory("NIXPKGS-2026-0001", "CVE-2026-0001", "closed", "<2.0");
        closed.issue = Some(CLOSED_ISSUE);
        h.advisories.insert("closed".into(), vec![closed]);
        // the tracker also names an attribute that the index does not have
        h.advisories.insert(
            "gone".into(),
            vec![advisory(
                "NIXPKGS-2026-0002",
                "CVE-2026-0002",
                "gone",
                "<2.0",
            )],
        );
        h.assess(&index, &Channels::default());

        let mut s = Snapshot {
            issues: vec![Issue {
                number: CLOSED_ISSUE,
                title: String::new(),
                url: String::new(),
                author: String::new(),
                state: "CLOSED".into(),
                created_at: seen,
                updated_at: seen,
                closed_at: Some(seen),
                labels: Vec::new(),
                comments: 0,
                mentions: Vec::new(),
            }],
            ..Default::default()
        };
        s.issue_at = [(CLOSED_ISSUE, 0)].into();
        (s, index, h)
    }

    /// The feed holds each indexed attribute with an open advisory, the worst
    /// advisory first, with its severity and its verdict. It builds the feed
    /// of the sample and compares the attributes and the fields of each entry.
    #[test]
    fn the_feed_holds_each_open_advisory_of_the_index() {
        let (s, index, h) = sample();
        let f = feed(&s, &index, &h);

        // an advisory with a closed issue and an attribute off the index are out
        assert_eq!(
            f.packages.keys().collect::<Vec<_>>(),
            ["inetutils", "unbound"]
        );
        assert_eq!((f.schema, f.rev.as_str()), (SCHEMA, "696cd32ccac6"));
        assert_eq!(f.tracker_at, h.tracker_at);

        // the critical advisory comes before the low one
        let inetutils = &f.packages["inetutils"];
        assert_eq!(
            (inetutils.pname.as_str(), inetutils.version.as_str()),
            ("inetutils", "2.7")
        );
        let codes: Vec<&str> = inetutils
            .advisories
            .iter()
            .map(|e| e.advisory.code.as_str())
            .collect();
        assert_eq!(codes, ["NIXPKGS-2026-0082", "NIXPKGS-2026-0659"]);
        let worst = &inetutils.advisories[0];
        assert_eq!(worst.severity.band, Some(Band::Critical));
        assert_eq!(worst.severity.exploitation.as_deref(), Some("active"));
        assert_eq!(worst.verdict, Verdict::Affects);

        // an advisory that master fixed stays, with the release that fixed it
        assert_eq!(
            f.packages["unbound"].advisories[0].verdict,
            Verdict::Fixed {
                fixed_in: Some("1.26.1".into())
            }
        );
    }

    /// A reader gets back the feed that the server wrote. It writes the feed
    /// of the sample as JSON, reads the JSON, and compares the two.
    #[test]
    fn the_feed_reads_back_from_its_json() {
        let (s, index, h) = sample();
        let f = feed(&s, &index, &h);
        let json = serde_json::to_string(&f).unwrap();
        assert_eq!(serde_json::from_str::<Feed>(&json).unwrap(), f);

        // the fields of an advisory sit next to its severity and its verdict
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        let first = &v["packages"]["inetutils"]["advisories"][0];
        assert_eq!(first["code"], "NIXPKGS-2026-0082");
        assert_eq!(first["verdict"]["status"], "affects_master");
        assert_eq!(first["ranges"][0]["constraints"][0][1], "=<2.7");
    }
}
