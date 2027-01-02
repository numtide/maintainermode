//! Package health from public sources: the newest upstream version from
//! repology and from the sources themselves, advisories from the nixpkgs
//! security tracker and OSV, CVE scores from the CVE records, NVD and EPSS,
//! and the last build on Hydra. The bulk sweeps keep a day; Hydra is asked
//! by the script of a page, within a limit, and cached.

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::affected::{self, Verdict};
use crate::web::App;

const REPOLOGY: &str = "https://repology.org/api/v1/projects";
const REPOLOGY_REPO: &str = "nix_unstable";
/// repology asks for no more than one request a second.
const REPOLOGY_PAUSE: Duration = Duration::from_millis(1100);
const REPOLOGY_PAGES: usize = 100;
/// The status sweep reads every project of `nix_unstable`: about 600 pages
/// of 2.6 MB in 2026-11. A week between sweeps, and so many pages a pass,
/// so a restart loses one pass and repology sees a steady trickle.
const STATUS_EVERY: chrono::Duration = chrono::Duration::days(7);
const STATUS_PAGES: usize = 100;
/// The statuses kept: the ones that say why there is nothing to compare,
/// and the two that say the comparison was made. `outdated` is in
/// `upstream`, with the version.
const STATUSES: [&str; 9] = [
    "ignored",
    "untrusted",
    "incorrect",
    "noscheme",
    "legacy",
    "devel",
    "rolling",
    "unique",
    "newest",
];
const TRACKER: &str = "https://tracker.security.nixos.org/api/v1/issues";
/// The tracker accepts up to 100 issues per page with `page_size`.
const TRACKER_PAGES: usize = 400;
/// The tracker answers 429 after about 30 quick pages.
const TRACKER_PAUSE: Duration = Duration::from_millis(2500);
pub(crate) const HYDRA: &str = "https://hydra.nixos.org";
/// So that the Hydra admins know who asks, and how to reach them.
pub(crate) const HYDRA_AGENT: &str = "maintainer-mode (+https://maintainermode.org)";
const HYDRA_TTL: Duration = Duration::from_secs(3600);
/// A failed request is asked again sooner than an answer.
const HYDRA_RETRY: Duration = Duration::from_secs(300);
const HYDRA_CONCURRENT: usize = 4;
const HYDRA_PER_MINUTE: u32 = 30;
/// How long a part of a page waits for Hydra: less than the timeout of
/// the client, so the part always answers.
const PART_WAIT: Duration = Duration::from_secs(4);
const HYDRA_CACHE_MAX: usize = 20_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Advisory {
    /// `NIXPKGS-2026-3072`.
    pub code: String,
    pub cves: Vec<String>,
    pub title: String,
    /// The nixpkgs issue the tracker opened for it.
    pub issue: Option<u64>,
    /// The affected ranges of each CVE for this attribute.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ranges: Vec<crate::affected::Ranges>,
}

impl Advisory {
    /// Several suggestions can describe the same CVE. Check them together.
    pub(crate) fn ranges_for<'a>(
        &'a self,
        id: &'a str,
    ) -> impl Iterator<Item = &'a affected::Ranges> + Clone {
        self.ranges
            .iter()
            .filter(move |r| r.cve.as_deref() == Some(id))
    }

    pub fn url(&self) -> String {
        format!("https://tracker.security.nixos.org/issues/{}", self.code)
    }

    pub fn issue_url(&self) -> Option<String> {
        self.issue
            .map(|n| format!("https://github.com/NixOS/nixpkgs/issues/{n}"))
    }
}

/// Keep the verdict for the issue as a whole for counts and backports.
/// A CVE with a different range can have a different verdict.
#[derive(Debug, Clone)]
pub(crate) struct Assessment {
    pub verdict: Verdict,
    pub cves: BTreeMap<String, Verdict>,
}

impl Assessment {
    pub fn for_cve(&self, id: &str) -> &Verdict {
        self.cves.get(id).unwrap_or(&affected::UNKNOWN)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Health {
    /// attribute → newest upstream version, only where nixpkgs is behind.
    pub upstream: BTreeMap<String, String>,
    /// attribute → advisories the tracker attaches to it.
    pub advisories: BTreeMap<String, Vec<Advisory>>,
    pub repology_at: Option<DateTime<Utc>>,
    pub tracker_at: Option<DateTime<Utc>>,
    /// attribute → the upstream version and when a refresh first saw it, so
    /// a daily refresh does not make an old release new again.
    #[serde(default)]
    pub upstream_seen: BTreeMap<String, (String, DateTime<Utc>)>,
    /// CVE id → severity and EPSS, for the CVEs of the tracker advisories and
    /// of the OSV matches.
    #[serde(default)]
    pub cves: BTreeMap<String, crate::severity::Cve>,
    #[serde(default)]
    pub epss_at: Option<DateTime<Utc>>,
    /// attribute → the newest release from its git tags or its registry.
    #[serde(default)]
    pub direct: BTreeMap<String, crate::upstream::Direct>,
    /// attribute → the OSV ids that match the version nixpkgs ships.
    #[serde(default)]
    pub osv: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub osv_vulns: BTreeMap<String, crate::osv::Vuln>,
    /// OSV id → failures in a row and the last one, for the backoff.
    #[serde(default)]
    pub osv_failed: BTreeMap<String, (u32, DateTime<Utc>)>,
    #[serde(default)]
    pub osv_at: Option<DateTime<Utc>>,
    /// source → what its last pass did.
    #[serde(default)]
    pub runs: BTreeMap<String, Run>,
    /// repology srcname → repology's status of the `nix_unstable` package,
    /// one of [`STATUSES`]. The reason a package has nothing to compare.
    #[serde(default)]
    pub statuses: BTreeMap<String, String>,
    #[serde(default)]
    pub statuses_at: Option<DateTime<Utc>>,
    /// A status sweep in progress, carried from pass to pass.
    #[serde(default)]
    pub statuses_sweep: Option<Sweep>,
    /// attribute → advisory code → its verdict against master and the
    /// channels. Derived, so never stored; see [`Health::assess`].
    #[serde(skip)]
    pub(crate) verdicts: HashMap<String, HashMap<String, Assessment>>,
    /// The index and channel revisions the verdicts were made from.
    #[serde(skip)]
    pub assessed: String,
}

/// A paged read of repology that spans passes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Sweep {
    /// The last project name read; empty before the first page.
    pub cursor: String,
    pub pages: usize,
    pub found: BTreeMap<String, String>,
}

/// What one source did on its last pass, for `/sync`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub at: DateTime<Utc>,
    pub ok: bool,
    pub line: String,
}

impl Run {
    pub fn ok(line: String) -> Run {
        Run {
            at: Utc::now(),
            ok: true,
            line,
        }
    }

    pub fn failed(line: String) -> Run {
        Run {
            at: Utc::now(),
            ok: false,
            line,
        }
    }
}

impl Health {
    /// The first fill dates every release to the epoch: a backlog is not news.
    pub fn set_upstream(&mut self, upstream: BTreeMap<String, String>, now: DateTime<Utc>) {
        let first = self.upstream_seen.is_empty();
        let mut seen = std::mem::take(&mut self.upstream_seen);
        self.upstream_seen = upstream
            .iter()
            .map(|(attr, v)| {
                let at = match seen.remove(attr) {
                    Some((old, at)) if old == *v => at,
                    _ if first => DateTime::UNIX_EPOCH,
                    _ => now,
                };
                (attr.clone(), (v.clone(), at))
            })
            .collect();
        self.upstream = upstream;
        self.repology_at = Some(now);
    }

    /// What repology says of the package, when it is not behind: the
    /// status, and whether the sweep has read every project yet. `None`
    /// with a complete sweep means repology does not know the srcname.
    pub fn repology_status(&self, srcname: &str) -> (Option<&str>, bool) {
        (
            self.statuses.get(srcname).map(String::as_str),
            self.statuses_at.is_some(),
        )
    }

    /// When `version` of `attr` was first seen upstream.
    pub fn upstream_since(&self, attr: &str, version: &str) -> Option<DateTime<Utc>> {
        let direct = self
            .direct
            .get(attr)
            .filter(|d| d.latest.as_deref() == Some(version))
            .map(|d| d.seen_at);
        let repology = self
            .upstream_seen
            .get(attr)
            .filter(|(v, _)| v == version)
            .map(|(_, at)| *at);
        direct.into_iter().chain(repology).min()
    }

    /// A verdict not made yet is unknown, which keeps the advisory open.
    pub(crate) fn assessment(&self, attr: &str, code: &str) -> &Assessment {
        static UNKNOWN: Assessment = Assessment {
            verdict: Verdict::Unknown,
            cves: BTreeMap::new(),
        };
        self.verdicts
            .get(attr)
            .and_then(|m| m.get(code))
            .unwrap_or(&UNKNOWN)
    }

    pub fn verdict(&self, attr: &str, code: &str) -> &Verdict {
        &self.assessment(attr, code).verdict
    }

    /// Rate master by the CVEs that could affect it. If only channels
    /// remain affected, rate the CVEs that still need a backport.
    pub(crate) fn advisory_severity(&self, attr: &str, a: &Advisory) -> crate::severity::Worst {
        let assessment = self.assessment(attr, &a.code);
        crate::severity::worst(
            self,
            a.cves.iter().filter(|id| {
                let v = assessment.for_cve(id);
                if assessment.verdict.open() {
                    v.open()
                } else {
                    !v.fixed()
                }
            }),
        )
    }

    fn assess_key(&self, index: &crate::area::Index, ch: &crate::channels::Channels) -> String {
        let tracker = self.tracker_at.map(|t| t.to_rfc3339()).unwrap_or_default();
        [tracker.as_str(), index.rev.as_str()]
            .into_iter()
            .chain(ch.list.iter().map(|c| c.rev.as_str()))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The verdicts were made from this index, these channels and this sweep.
    pub fn assessed_for(&self, index: &crate::area::Index, ch: &crate::channels::Channels) -> bool {
        self.assessed == self.assess_key(index, ch)
    }

    pub fn assess(&mut self, index: &crate::area::Index, ch: &crate::channels::Channels) {
        let key = self.assess_key(index, ch);
        let mut out: HashMap<String, HashMap<String, Assessment>> = HashMap::new();
        for (attr, list) in &self.advisories {
            let Some(p) = index.pkgs.get(attr) else {
                continue;
            };
            let seen = ch.of(attr, &p.version);
            let channels: Vec<(&str, &str, bool)> = seen
                .iter()
                .filter_map(|s| Some((s.channel.label(), s.version?, s.channel.stable())))
                .collect();
            let m = out.entry(attr.clone()).or_default();
            for a in list {
                let verdict = affected::judge(&a.ranges, &a.title, attr, &p.version, &channels);
                let cves = a
                    .cves
                    .iter()
                    .map(|id| {
                        // A suggestion without an ID belongs only to the issue.
                        let v = if a.ranges.iter().all(|r| r.cve.as_ref() == Some(id)) {
                            verdict.clone()
                        } else {
                            affected::judge(a.ranges_for(id), &a.title, attr, &p.version, &channels)
                        };
                        (id.clone(), v)
                    })
                    .collect();
                m.insert(a.code.clone(), Assessment { verdict, cves });
            }
        }
        self.verdicts = out;
        self.assessed = key;
    }

    /// OSV matches the tracker does not already name by a CVE.
    pub fn osv_extra(&self, attr: &str) -> Vec<(&str, Option<&crate::osv::Vuln>)> {
        let tracked: std::collections::HashSet<&String> = self
            .advisories
            .get(attr)
            .into_iter()
            .flatten()
            .flat_map(|a| a.cves.iter())
            .collect();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        let mut out = Vec::new();
        for id in self.osv.get(attr).into_iter().flatten() {
            let v = self.osv_vulns.get(id);
            if seen.contains(id.as_str())
                || v.is_some_and(|v| {
                    v.cves.iter().any(|c| tracked.contains(c))
                        || v.aliases.iter().any(|a| seen.contains(a.as_str()))
                })
            {
                continue;
            }
            seen.insert(id);
            seen.extend(
                v.into_iter()
                    .flat_map(|v| v.aliases.iter().map(String::as_str)),
            );
            out.push((id.as_str(), v));
        }
        out
    }

    /// The newest upstream release when it is newer than `current`, and
    /// where it comes from. The package's own tags or registry overrule
    /// repology; repology counts only for a release on the same numbering
    /// scheme.
    pub fn newest(&self, attr: &str, current: &str) -> Option<(&str, &str)> {
        if let Some(d) = self.direct.get(attr) {
            if let Some(v) = &d.latest {
                return (crate::version::compare(v, current) == std::cmp::Ordering::Greater)
                    .then_some((v.as_str(), d.from.as_str()));
            }
        }
        let r = self.upstream.get(attr)?;
        crate::upstream::newer(r, current).then_some((r.as_str(), "repology"))
    }
}

/// The health sources run in their own task, so a slow source never holds
/// back the pull request and issue sync.
pub const PASS: Duration = Duration::from_secs(600);

/// Never done, or done more than `d` ago.
pub(crate) fn older(t: Option<DateTime<Utc>>, d: chrono::Duration) -> bool {
    t.is_none_or(|t| Utc::now() - t > d)
}

fn stale(t: Option<DateTime<Utc>>) -> bool {
    older(t, chrono::Duration::hours(24))
}

/// 1, 2, 4 … 32 days after a run of failures.
pub(crate) fn backoff_days(failures: u32) -> i64 {
    1 << failures.saturating_sub(1).min(5)
}

fn publish(app: &App, h: &Health) {
    match serde_json::to_string(h) {
        Ok(s) => {
            if let Err(e) = app.store.set("health", &s) {
                tracing::warn!("health: {e:#}");
            }
        }
        Err(e) => tracing::warn!("health: {e:#}"),
    }
    let mut h = h.clone();
    {
        let index = app.index.read().unwrap();
        let ch = app.channels.read().unwrap().clone();
        h.assess(&index, &ch);
    }
    *app.health.write().unwrap() = Arc::new(h);
    app.recompute_packages();
}

/// Replace the whole sweep so a package ignored since the last read also
/// leaves the cache, the feeds and the unread counts.
fn publish_tracker(app: &App, h: &mut Health, advisories: BTreeMap<String, Vec<Advisory>>) {
    h.advisories = advisories;
    h.tracker_at = Some(Utc::now());
    publish(app, h);
    crate::notify::recount(app);
}

/// One attribute per package name, plus every attribute someone maintains
/// or watches, with a source that can be asked directly.
fn candidates(app: &App) -> Vec<crate::upstream::Candidate> {
    use crate::catalog::Subject;
    let index = app.index.read().unwrap();
    let mut first: std::collections::HashSet<String> = std::collections::HashSet::new();
    for m in app.store.members().unwrap_or_default() {
        for (sub, _) in crate::catalog::maintained(&index, &m.login).packages {
            if let Subject::Pkg(a) = sub {
                first.insert(a);
            }
        }
    }
    for key in app.store.watched_by_anyone().unwrap_or_default() {
        if let Some(Subject::Pkg(a)) = Subject::parse(&key) {
            first.insert(a);
        }
    }
    let attrs: std::collections::BTreeSet<&String> =
        index.by_pname.values().chain(first.iter()).collect();
    let series = crate::upstream::series_map(&index);
    attrs
        .into_iter()
        .filter_map(|attr| {
            let p = index.pkgs.get(attr)?;
            let url = p.facts.as_ref()?.src_url.as_deref()?;
            Some(crate::upstream::Candidate {
                attr: attr.clone(),
                pname: p.pname.clone(),
                version: p.version.clone(),
                origin: crate::upstream::origin(url)?,
                first: first.contains(attr),
                series: series.get(attr).cloned(),
            })
        })
        .filter(|c| !c.version.is_empty())
        .collect()
}

fn osv_queries(app: &App) -> Vec<crate::osv::Query> {
    let index = app.index.read().unwrap();
    index
        .pkgs
        .iter()
        .filter_map(|(attr, p)| {
            let url = p.facts.as_ref().and_then(|f| f.src_url.as_deref());
            crate::osv::query(attr, &p.pname, &p.version, url)
        })
        .collect()
}

fn note(h: &mut Health, source: &str, r: Run) {
    if r.ok {
        tracing::info!("{source}: {}", r.line);
    } else {
        tracing::warn!("{source}: {}", r.line);
    }
    h.runs.insert(source.to_string(), r);
}

/// Reads only the sources that are due, so a source that is down is asked
/// again on the next pass while the others keep their day.
pub async fn run(app: Arc<App>, nvd_key: Option<crate::secret::Secret>) {
    let mut h: Health = (**app.health.read().unwrap()).clone();
    loop {
        if stale(h.repology_at) {
            match repology().await {
                Ok(u) => {
                    h.set_upstream(u, Utc::now());
                    publish(&app, &h);
                }
                Err(e) => tracing::warn!("repology: {e:#}"),
            }
        }
        if h.statuses_sweep.is_some() || older(h.statuses_at, STATUS_EVERY) {
            let r = repology_statuses(&mut h).await;
            note(&mut h, "repology-status", r);
            publish(&app, &h);
        }
        if stale(h.tracker_at) {
            match tracker().await {
                Ok(a) => publish_tracker(&app, &mut h, a),
                Err(e) => tracing::warn!("security tracker: {e:#}"),
            }
        }
        let r = crate::severity::records(&mut h).await;
        note(&mut h, "cve", r);
        publish(&app, &h);
        let key = nvd_key.as_ref().map(|k| k.get());
        let r = crate::severity::nvd(&mut h, key.as_deref()).await;
        note(&mut h, "nvd", r);
        if h.tracker_at.is_some() && stale(h.epss_at) {
            let r = crate::severity::epss(&mut h).await;
            if r.ok {
                h.epss_at = Some(r.at);
            }
            note(&mut h, "epss", r);
        }
        publish(&app, &h);
        if stale(h.osv_at) {
            let q = osv_queries(&app);
            if !q.is_empty() {
                let r = crate::osv::matches(&mut h, q).await;
                note(&mut h, "osv", r);
            }
        }
        if !h.osv.is_empty() {
            let r = crate::osv::details(&mut h).await;
            note(&mut h, "osv-records", r);
        }
        publish(&app, &h);
        let c = candidates(&app);
        let r = if c.is_empty() {
            Run::ok("waiting for an index with source URLs".into())
        } else {
            crate::upstream::pass(&mut h, c).await
        };
        note(&mut h, "upstream", r);
        publish(&app, &h);
        tokio::time::sleep(PASS).await;
    }
}

/// The client of the health passes: repology, the tracker, the CVE
/// records, NVD, EPSS, OSV and the upstream sources.
pub(crate) fn http(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .user_agent("maintainer-mode (+https://github.com/numtide/maintainermode)")
        .timeout(timeout)
        .build()
        .expect("http client")
}

/// One page of projects in nixpkgs unstable, 200 at most, from the
/// project after `cursor`.
async fn repology_page(
    http: &reqwest::Client,
    cursor: &str,
    filter: &str,
) -> Result<BTreeMap<String, Vec<Value>>> {
    let url = if cursor.is_empty() {
        format!("{REPOLOGY}/?inrepo={REPOLOGY_REPO}{filter}")
    } else {
        format!(
            "{REPOLOGY}/{}/?inrepo={REPOLOGY_REPO}{filter}",
            crate::github::urlencode(cursor)
        )
    };
    Ok(http
        .get(&url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

/// The status of every project of nixpkgs unstable, [`STATUS_PAGES`] pages
/// a pass. The map is swapped in whole when the last page is read, so a
/// page view never sees half a sweep.
pub async fn repology_statuses(h: &mut Health) -> Run {
    let http = http(Duration::from_secs(60));
    let mut sweep = h.statuses_sweep.take().unwrap_or_default();
    for _ in 0..STATUS_PAGES {
        // a connection repology closes under a page is tried once more
        let mut page = repology_page(&http, &sweep.cursor, "").await;
        if page.is_err() {
            tokio::time::sleep(REPOLOGY_PAUSE).await;
            page = repology_page(&http, &sweep.cursor, "").await;
        }
        let page = match page {
            Ok(p) => p,
            Err(e) => {
                let line = format!("page {} failed: {e:#}", sweep.pages + 1);
                h.statuses_sweep = Some(sweep);
                return Run::failed(line);
            }
        };
        sweep.pages += 1;
        let count = page.len();
        for (project, entries) in &page {
            for e in entries.iter().filter(|e| e["repo"] == REPOLOGY_REPO) {
                let (Some(name), Some(status)) = (e["srcname"].as_str(), e["status"].as_str())
                else {
                    continue;
                };
                if STATUSES.contains(&status) {
                    sweep.found.insert(name.to_string(), status.to_string());
                }
            }
            if *project > sweep.cursor {
                sweep.cursor = project.clone();
            }
        }
        if count < 200 {
            let line = format!(
                "{} pages read · {} attributes have a status",
                sweep.pages,
                sweep.found.len()
            );
            h.statuses = sweep.found;
            h.statuses_at = Some(Utc::now());
            return Run::ok(line);
        }
        tokio::time::sleep(REPOLOGY_PAUSE).await;
    }
    let line = format!(
        "{} pages read so far, up to {} · {} attributes have a status · continues next pass",
        sweep.pages,
        sweep.cursor,
        sweep.found.len()
    );
    h.statuses_sweep = Some(sweep);
    Run::ok(line)
}

/// Every project repology calls outdated in nixpkgs unstable, page by page.
/// The cursor is the last project name of a page.
pub async fn repology() -> Result<BTreeMap<String, String>> {
    let http = http(Duration::from_secs(60));
    let mut out = BTreeMap::new();
    let mut cursor = String::new();
    for _ in 0..REPOLOGY_PAGES {
        let page = repology_page(&http, &cursor, "&outdated=1").await?;
        let count = page.len();
        for (project, entries) in &page {
            let Some(newest) = entries
                .iter()
                .find(|e| e["status"] == "newest")
                .and_then(|e| e["version"].as_str())
            else {
                continue;
            };
            for e in entries
                .iter()
                .filter(|e| e["repo"] == REPOLOGY_REPO && e["status"] == "outdated")
            {
                if let Some(attr) = e["srcname"].as_str() {
                    out.insert(attr.to_string(), newest.to_string());
                }
            }
            if *project > cursor {
                cursor = project.clone();
            }
        }
        if count < 200 {
            break;
        }
        tokio::time::sleep(REPOLOGY_PAUSE).await;
    }
    Ok(out)
}

fn issue_number(url: &str) -> Option<u64> {
    url.strip_prefix("https://github.com/NixOS/nixpkgs/issues/")?
        .parse()
        .ok()
}

/// Some tracker fields can come as JSON inside a string.
fn field(v: &Value, key: &str) -> Value {
    match &v[key] {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        other => other.clone(),
    }
}

/// A triager's decision on a suggestion, independent of branch versions.
#[derive(Debug, PartialEq, Eq)]
enum PackageStatus {
    Active,
    Ignored,
    Unknown,
}

impl PackageStatus {
    fn of(entry: &Value) -> Self {
        match entry["status"].as_str() {
            Some("active") => Self::Active,
            Some("ignored") => Self::Ignored,
            _ => Self::Unknown,
        }
    }
}

/// The ranges one suggestion gives each of its attributes.
fn suggestion_ranges(
    s: &Value,
    unknown: &mut usize,
) -> Result<Vec<(String, crate::affected::Ranges)>> {
    let products = field(s, "affected_products");
    let products: Vec<&Value> = products.as_array().into_iter().flatten().collect();
    let names: Vec<&str> = products
        .iter()
        .map(|p| p["name"].as_str().unwrap_or(""))
        .collect();
    let packages = field(s, "packages");
    let cve = s["cve_id"].as_str().map(String::from);
    Ok(packages
        .as_object()
        .context("missing or malformed suggestion packages")?
        .iter()
        .filter(|(_, entry)| match PackageStatus::of(entry) {
            PackageStatus::Active => true,
            PackageStatus::Ignored => false,
            PackageStatus::Unknown => {
                *unknown += 1;
                true
            }
        })
        .map(|(attr, _)| {
            let constraints = crate::affected::products_for(attr, &names)
                .into_iter()
                .flat_map(|i| products[i]["version_constraints"].as_array())
                .flatten()
                .filter_map(|c| Some((c[0].as_str()?.to_string(), c[1].as_str()?.to_string())))
                .collect();
            (
                attr.clone(),
                crate::affected::Ranges {
                    cve: cve.clone(),
                    constraints,
                },
            )
        })
        .collect())
}

/// Issues with no active packages still count towards a complete sweep.
#[derive(Default)]
struct TrackerSweep {
    codes: HashSet<String>,
    advisories: BTreeMap<String, Vec<Advisory>>,
    unknown: usize,
}

fn read_page(page: &Value, out: &mut TrackerSweep) -> Result<()> {
    for issue in page["results"]
        .as_array()
        .context("missing tracker results")?
    {
        let code = issue["code"]
            .as_str()
            .context("missing tracker issue code")?;
        ensure!(
            out.codes.insert(code.to_string()),
            "duplicate tracker issue {code}"
        );
        let number = issue["github_issue"]["number"]
            .as_u64()
            .or_else(|| issue["github_issue_url"].as_str().and_then(issue_number));
        let mut by_attr: BTreeMap<String, Vec<crate::affected::Ranges>> = BTreeMap::new();
        for s in issue["suggestions"]
            .as_array()
            .context("missing tracker suggestions")?
        {
            for (attr, r) in suggestion_ranges(s, &mut out.unknown)? {
                by_attr.entry(attr).or_default().push(r);
            }
        }
        for (attr, ranges) in by_attr {
            let mut cves: Vec<String> = ranges.iter().filter_map(|r| r.cve.clone()).collect();
            cves.sort();
            cves.dedup();
            out.advisories.entry(attr).or_default().push(Advisory {
                code: code.to_string(),
                cves,
                title: issue["title"].as_str().unwrap_or(code).to_string(),
                issue: number,
                ranges,
            });
        }
    }
    Ok(())
}

/// A partial sweep would drop older advisories until tomorrow. Leave the
/// last complete sweep in place and retry on the next health pass instead.
pub async fn tracker() -> Result<BTreeMap<String, Vec<Advisory>>> {
    let http = http(Duration::from_secs(60));
    tracker_pages(TRACKER_PAGES, TRACKER_PAUSE, |url| {
        let request = http.get(url);
        async move { Ok(request.send().await?.error_for_status()?.json().await?) }
    })
    .await
}

async fn tracker_pages<F: std::future::Future<Output = Result<Value>>>(
    limit: usize,
    pause: Duration,
    mut fetch: impl FnMut(String) -> F,
) -> Result<BTreeMap<String, Vec<Advisory>>> {
    let mut out = TrackerSweep::default();
    let mut url = format!("{TRACKER}?expand=suggestions&page_size=100");
    let mut expected = None;
    for n in 1..=limit {
        if n > 1 {
            tokio::time::sleep(pause).await;
        }
        let page = fetch(url)
            .await
            .with_context(|| format!("tracker page {n}"))?;
        let count = page["count"].as_u64().context("missing tracker count")?;
        ensure!(
            *expected.get_or_insert(count) == count,
            "tracker count changed during sweep"
        );
        read_page(&page, &mut out)?;
        let seen = out.codes.len() as u64;
        match page.get("next") {
            Some(Value::String(next)) if !next.is_empty() && seen < count => {
                url = next.replacen("http://", "https://", 1);
            }
            Some(Value::Null) if seen == count => {
                if out.unknown > 0 {
                    tracing::warn!(
                        matches = out.unknown,
                        "kept tracker matches with missing or unknown package status"
                    );
                }
                return Ok(out.advisories);
            }
            _ => anyhow::bail!("inconsistent tracker pagination at {seen} of {count} issues"),
        }
    }
    anyhow::bail!("tracker exceeded {limit} pages")
}

#[derive(Debug, Clone, Serialize)]
pub struct Build {
    pub id: u64,
    pub ok: bool,
    /// Hydra's words for `buildstatus`.
    pub status: &'static str,
    /// When Hydra queued the build: the API gives no finish time.
    pub at: Option<DateTime<Utc>>,
    /// The last [`crate::builds::HISTORY`] finished builds, the newest first.
    pub history: Vec<crate::builds::Past>,
}

impl Build {
    pub fn url(&self) -> String {
        format!("{HYDRA}/build/{}", self.id)
    }
}

pub(crate) fn status_word(code: i64) -> &'static str {
    match code {
        0 => "succeeded",
        1 => "failed",
        2 => "dependency failed",
        3 | 4 => "aborted",
        6 => "failed with output",
        7 => "timed out",
        10 => "log limit exceeded",
        11 => "output limit exceeded",
        _ => "failed",
    }
}

/// What a page learns about a Hydra job.
#[derive(Debug, Clone)]
pub enum Last {
    Build(Build),
    /// Hydra knows no finished build of the job.
    Missing,
    /// Hydra did not answer in time, or answered with an error.
    NoAnswer,
    /// The limit was reached, so no request was made.
    NotAsked,
    /// A part stopped waiting; the answer goes to the cache for the next view.
    Asking,
    /// Not in the cache. A page never waits for Hydra: its script asks
    /// for the part.
    Later,
}

impl Last {
    pub fn build(&self) -> Option<&Build> {
        match self {
            Last::Build(b) => Some(b),
            _ => None,
        }
    }

    pub fn state(&self) -> &'static str {
        match self {
            Last::Build(_) => "build",
            Last::Missing => "no finished build",
            Last::NoAnswer => "no answer",
            Last::NotAsked => "not asked yet",
            Last::Asking => "asking",
            Last::Later => "later",
        }
    }

    fn ttl(&self) -> Duration {
        match self {
            Last::NoAnswer | Last::Asking | Last::Later => HYDRA_RETRY,
            _ => HYDRA_TTL,
        }
    }
}

/// A fixed one-minute window.
pub(crate) struct Window {
    start: Instant,
    used: u32,
}

impl Window {
    pub(crate) fn new() -> Self {
        Window {
            start: Instant::now(),
            used: 0,
        }
    }

    pub(crate) fn take(&mut self, now: Instant, cap: u32) -> bool {
        if now.duration_since(self.start) >= Duration::from_secs(60) {
            self.start = now;
            self.used = 0;
        }
        if self.used >= cap {
            return false;
        }
        self.used += 1;
        true
    }
}

/// The last finished Hydra build of a job, cached an hour. The script of a
/// page asks for it, so a crawler that runs scripts would reach Hydra
/// through us: a few requests at a time and a cap a minute keep that small.
pub struct Hydra {
    http: reqwest::Client,
    base: String,
    cache: Mutex<HashMap<String, (Instant, Last)>>,
    running: tokio::sync::Semaphore,
    /// Jobs a page is asking for now, so a second view asks again neither
    /// Hydra nor its patience.
    asking: Mutex<std::collections::HashSet<String>>,
    window: Mutex<Window>,
    per_minute: u32,
    not_asked: AtomicU64,
    pub builds: crate::builds::Builds,
    /// The failing jobs of the release, for `/zhf`.
    pub zhf: crate::zhf::Zhf,
}

impl Default for Hydra {
    fn default() -> Self {
        Self::new(HYDRA, HYDRA_CONCURRENT, HYDRA_PER_MINUTE)
    }
}

impl Hydra {
    fn new(base: &str, concurrent: usize, per_minute: u32) -> Self {
        Self {
            http: reqwest::Client::builder()
                .user_agent(HYDRA_AGENT)
                .timeout(Duration::from_secs(5))
                .build()
                .expect("http client"),
            base: base.to_string(),
            cache: Mutex::new(HashMap::new()),
            running: tokio::sync::Semaphore::new(concurrent),
            asking: Mutex::new(Default::default()),
            window: Mutex::new(Window::new()),
            per_minute,
            not_asked: AtomicU64::new(0),
            builds: Default::default(),
            zhf: Default::default(),
        }
    }

    pub fn package_job(attr: &str) -> String {
        format!("nixpkgs/unstable/{attr}.x86_64-linux")
    }

    pub fn test_job(name: &str) -> String {
        format!("nixos/trunk-combined/nixos.tests.{name}.x86_64-linux")
    }

    pub fn job_url(job: &str) -> String {
        format!("{HYDRA}/job/{job}")
    }

    /// The limits and the counts, for `/sync`.
    pub fn stats(&self) -> Value {
        serde_json::json!({
            "concurrent": HYDRA_CONCURRENT,
            "per_minute": self.per_minute,
            "kept_seconds": HYDRA_TTL.as_secs(),
            "cached": self.cache.lock().unwrap().len(),
            "not_asked": self.not_asked.load(Ordering::Relaxed),
        })
    }

    /// [`Hydra::last`] for a part of a page: after [`PART_WAIT`] the part
    /// goes on with [`Last::Asking`], and the request ends in the background.
    pub async fn last_for_part(app: &crate::web::Shared, job: &str) -> Last {
        if let Some(last) = app.hydra.known(job) {
            return last;
        }
        if !app.hydra.asking.lock().unwrap().insert(job.to_string()) {
            return Last::Asking;
        }
        let (app, job) = (app.clone(), job.to_string());
        let ask = tokio::spawn(async move {
            let last = app.hydra.last(&job).await;
            app.hydra.asking.lock().unwrap().remove(&job);
            last
        });
        match tokio::time::timeout(PART_WAIT, ask).await {
            Ok(Ok(last)) => last,
            Ok(Err(_)) => Last::NoAnswer,
            Err(_) => Last::Asking,
        }
    }

    /// What the cache holds about a job; it never asks Hydra.
    pub fn known(&self, job: &str) -> Option<Last> {
        let cache = self.cache.lock().unwrap();
        let (at, last) = cache.get(job)?;
        (at.elapsed() < last.ttl()).then(|| last.clone())
    }

    fn keep(&self, job: &str, last: &Last) {
        let mut cache = self.cache.lock().unwrap();
        if cache.len() >= HYDRA_CACHE_MAX {
            cache.retain(|_, (at, l)| at.elapsed() < l.ttl());
        }
        cache.insert(job.to_string(), (Instant::now(), last.clone()));
    }

    fn refuse(&self) -> Last {
        self.not_asked.fetch_add(1, Ordering::Relaxed);
        Last::NotAsked
    }

    /// Over the limit, the answer is `NotAsked` and nothing is sent.
    pub async fn last(&self, job: &str) -> Last {
        if let Some(last) = self.known(job) {
            return last;
        }
        let Ok(_permit) = self.running.try_acquire() else {
            return self.refuse();
        };
        if !self
            .window
            .lock()
            .unwrap()
            .take(Instant::now(), self.per_minute)
        {
            return self.refuse();
        }
        let last = self.ask(job).await;
        self.keep(job, &last);
        last
    }

    /// `latest-finished` would be one request too, but it gives the last
    /// successful build, so a failing job looked green.
    async fn ask(&self, job: &str) -> Last {
        let mut parts = job.splitn(3, '/');
        let (Some(project), Some(jobset), Some(name)) = (parts.next(), parts.next(), parts.next())
        else {
            return Last::Missing;
        };
        let url = crate::builds::latest_url(
            &self.base,
            (project, jobset),
            Some(name),
            crate::builds::HISTORY,
        );
        let Ok(resp) = self.http.get(url).send().await else {
            return Last::NoAnswer;
        };
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Last::Missing;
        }
        if !resp.status().is_success() {
            return Last::NoAnswer;
        }
        let Ok(rows) = resp.json::<Vec<crate::builds::Row>>().await else {
            return Last::NoAnswer;
        };
        let Some(r) = crate::builds::telling(&rows).or(rows.first()) else {
            return Last::Missing;
        };
        let code = r.buildstatus.unwrap_or(1);
        if crate::builds::recent(r.timestamp, Utc::now()) {
            self.builds.saw(job, r.id, code);
        }
        Last::Build(Build {
            id: r.id,
            ok: code == 0,
            status: status_word(code),
            at: r.timestamp.and_then(|t| DateTime::from_timestamp(t, 0)),
            history: crate::builds::history(&rows),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tracker_issue_link_gives_the_issue_number() {
        assert_eq!(
            issue_number("https://github.com/NixOS/nixpkgs/issues/574783"),
            Some(574783)
        );
        assert_eq!(issue_number("https://example.org/1"), None);
    }

    #[test]
    fn only_a_package_status_decides_whether_a_match_is_ignored() {
        use serde_json::json;
        assert_eq!(
            PackageStatus::of(&json!({"status":"active","added":true})),
            PackageStatus::Active
        );
        assert_eq!(
            PackageStatus::of(&json!({"status":"ignored"})),
            PackageStatus::Ignored
        );
        for entry in [
            json!({"package":{"status":"ignored"}}),
            json!({"status":"new"}),
            json!({"status":null}),
        ] {
            assert_eq!(PackageStatus::of(&entry), PackageStatus::Unknown);
        }
    }

    #[tokio::test]
    async fn only_a_complete_tracker_sweep_replaces_the_cache() {
        use serde_json::json;
        let first = json!({"count":2, "next":"https://example.org/2", "results":[{
            "code":"A", "suggestions":[{"packages":{"a":{"status":"active"}}}]
        }]});
        let last = json!({"count":2, "next":null, "results":[{
            "code":"B", "suggestions":[{"packages":{"b":{"status":"ignored"}}}]
        }]});
        let fetch = async |limit, second: Result<Value>| {
            let mut pages = [Ok(first.clone()), second].into_iter();
            tracker_pages(limit, Duration::ZERO, |_| {
                std::future::ready(pages.next().unwrap())
            })
            .await
        };
        let complete = fetch(2, Ok(last.clone())).await.unwrap();
        assert_eq!(complete.keys().collect::<Vec<_>>(), ["a"]);
        assert!(fetch(1, Ok(last)).await.is_err());
        assert!(fetch(2, Err(anyhow::anyhow!("throttled"))).await.is_err());
        for bad in [
            json!({"count":2, "next":null, "results":[]}),
            json!({"count":1, "next":null, "results":[]}),
            json!({"count":2, "next":null, "results":first["results"]}),
            json!({"count":2, "next":null, "results":[{"code":"B","suggestions":[3]}]}),
            json!({"count":2, "next":null}),
        ] {
            assert!(fetch(2, Ok(bad)).await.is_err());
        }
    }

    #[tokio::test]
    async fn a_tracker_refresh_drops_ignored_matches_even_from_the_cache_and_inbox() {
        let app = crate::sets::tests::app(&["perlPackages.Clone", "rclone-ui"]);
        {
            let mut index = app.index.write().unwrap();
            for (attr, version) in [("perlPackages.Clone", "0.46"), ("rclone-ui", "3.7.7")] {
                let p = index.pkgs.get_mut(attr).unwrap();
                p.pname = attr.into();
                p.version = version.into();
                p.maintainers.push("alice".into());
                index.by_pname.insert(attr.into(), attr.into());
            }
        }
        *app.snapshot.write().unwrap() = Arc::new(crate::web::Snapshot {
            issues: vec![crate::catalog::tests::dated_issue(603612, Utc::now())],
            issue_at: [(603612, 0)].into(),
            ..Default::default()
        });
        app.store.put_member("alice", &[]).unwrap();
        app.store.watch("alice", "pkg:rclone-ui").unwrap();
        app.hydra
            .keep(&Hydra::package_job("rclone-ui"), &Last::Missing);

        // Trimmed from /api/v1/issues/NIXPKGS-2026-3980?expand=suggestions.
        let issue: Value =
            serde_json::from_str(include_str!("testdata/NIXPKGS-2026-3980.json")).unwrap();
        let read = |issue: Value| {
            let mut out = TrackerSweep::default();
            read_page(&serde_json::json!({"results": [issue]}), &mut out).unwrap();
            out.advisories
        };
        // Before triage, a match without a usable range still counts.
        let mut earlier = issue.clone();
        earlier["suggestions"][0]["packages"]["rclone-ui"]["status"] = "active".into();
        let mut h = Health::default();
        publish_tracker(&app, &mut h, read(earlier));
        let detail = crate::catalog::package::value(&app, "rclone-ui")
            .await
            .unwrap();
        assert_eq!(
            detail["advisories"][0]["cves"],
            serde_json::json!(["CVE-2026-151077"])
        );
        assert_eq!(
            detail["advisories"][0]["verdict"]["status"],
            "unknown_range"
        );
        assert_eq!(
            detail["advisories"][0]["cve_verdicts"]["CVE-2026-151077"]["status"],
            "unknown_range"
        );
        assert_eq!(detail["flags"]["risk"], 5);
        assert_eq!(app.packages.read().unwrap().with_advisories, 2);
        assert_eq!(app.inbox.get("alice"), 1);

        let mut h = crate::web::load_health(&app.store);
        publish_tracker(&app, &mut h, read(issue));
        let cached = crate::web::load_health(&app.store);
        assert_eq!(cached.advisories.len(), 2);
        let clone = &cached.advisories["perlPackages.Clone"][0];
        assert_eq!(
            clone.cves,
            ["CVE-2026-151077", "CVE-2026-151078", "CVE-2026-154483"]
        );
        assert_eq!(clone.ranges.len(), 3);
        assert_eq!(clone.issue, Some(603612));
        let detail = crate::catalog::package::value(&app, "rclone-ui")
            .await
            .unwrap();
        assert_eq!(detail["advisories"], serde_json::json!([]));
        assert_eq!(detail["flags"]["risk"], 0);
        assert_eq!(app.packages.read().unwrap().with_advisories, 1);
        assert_eq!(app.inbox.get("alice"), 0);
        let index = app.index.read().unwrap();
        for id in ["NIXPKGS-2026-3980", "CVE-2026-151077"] {
            let hits = crate::search::find(&app, &app.snap(), &index, &cached, id);
            assert_eq!(
                hits.advisories[0].packages,
                ["perl5Packages.Clone", "perlPackages.Clone"]
            );
        }
    }

    #[test]
    fn a_tracker_page_keeps_the_ranges_of_each_attribute() {
        let page = serde_json::json!({ "results": [{
            "code": "NIXPKGS-2026-3072",
            "title": "cups: security issues < 2.4.20",
            "github_issue_url": "https://github.com/NixOS/nixpkgs/issues/574783",
            "suggestions": [
                {
                    "cve_id": "CVE-2026-1",
                    "affected_products": [
                        { "name": "libcups", "version_constraints": [["affected", "<9"]] },
                        { "name": "cups", "version_constraints": [["affected", "==< 2.4.20"]] }
                    ],
                    "packages": { "cups": { "branches": {} }, "cups-filters": { "status": "ignored" } }
                },
                {
                    "cve_id": "CVE-2026-2",
                    "affected_products": "[{\"name\":\"CUPS\",\"version_constraints\":[[\"unaffected\",\"==2.4.20\"],[\"affected\",\"<2.4.20\"]]}]",
                    "packages": r#"{"cups":{},"cups-filters":{"status":"future"},"other":{"status":"ignored"}}"#
                }
            ]
        }]});
        let mut sweep = TrackerSweep::default();
        read_page(&page, &mut sweep).unwrap();
        assert_eq!(sweep.unknown, 3);
        let out = sweep.advisories;
        let cups = &out["cups"][0];
        assert_eq!(cups.cves, ["CVE-2026-1", "CVE-2026-2"]);
        assert_eq!(cups.issue, Some(574783));
        assert_eq!(cups.ranges.len(), 2);
        assert_eq!(
            cups.ranges[0].constraints,
            [("affected".to_string(), "==< 2.4.20".to_string())]
        );
        assert_eq!(cups.ranges[1].constraints.len(), 2);
        let filters = &out["cups-filters"][0];
        assert_eq!(filters.cves, ["CVE-2026-2"]);
        assert_eq!(filters.ranges.len(), 1);
        assert_eq!(filters.ranges[0].cve.as_deref(), Some("CVE-2026-2"));
        assert!(filters.ranges[0].constraints.is_empty());
        assert!(!out.contains_key("other"));
        let v = serde_json::to_value(cups).unwrap();
        let back: Advisory = serde_json::from_value(v).unwrap();
        assert_eq!(back.ranges, cups.ranges);
        let old: Advisory =
            serde_json::from_str(r#"{"code":"A","cves":[],"title":"t","issue":null}"#).unwrap();
        assert!(old.ranges.is_empty());
    }

    #[test]
    fn an_osv_match_shows_once_and_not_beside_its_tracker_advisory() {
        let mut h = Health::default();
        h.advisories.insert(
            "requests".into(),
            vec![Advisory {
                code: "NIXPKGS-1".into(),
                cves: vec!["CVE-1".into()],
                title: String::new(),
                issue: None,
                ranges: vec![],
            }],
        );
        h.osv.insert(
            "requests".into(),
            vec!["GHSA-a".into(), "GHSA-b".into(), "PYSEC-b".into()],
        );
        let v = |cves: &[&str], aliases: &[&str]| crate::osv::Vuln {
            cves: cves.iter().map(|s| s.to_string()).collect(),
            aliases: aliases.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        };
        h.osv_vulns
            .insert("GHSA-a".into(), v(&["CVE-1"], &["CVE-1"]));
        h.osv_vulns.insert("GHSA-b".into(), v(&[], &[]));
        h.osv_vulns.insert("PYSEC-b".into(), v(&[], &["GHSA-b"]));
        let ids: Vec<&str> = h
            .osv_extra("requests")
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec!["GHSA-b"]);
    }

    #[test]
    fn the_minute_window_stops_at_its_cap_and_opens_again() {
        let t0 = Instant::now();
        let mut w = Window { start: t0, used: 0 };
        assert!(w.take(t0, 2));
        assert!(w.take(t0, 2));
        assert!(!w.take(t0 + Duration::from_secs(59), 2));
        assert!(w.take(t0 + Duration::from_secs(60), 2));
    }

    /// A Hydra stand-in that answers 404 and counts the requests.
    async fn not_found_server() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                h.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let _ = s
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            }
        });
        (base, hits)
    }

    #[tokio::test]
    async fn a_missing_job_is_kept_and_not_asked_again() {
        let (base, hits) = not_found_server().await;
        let hydra = Hydra::new(&base, 4, 30);
        assert!(matches!(hydra.last("p/s/a").await, Last::Missing));
        assert!(matches!(hydra.last("p/s/a").await, Last::Missing));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn over_the_minute_cap_nothing_is_sent() {
        let (base, hits) = not_found_server().await;
        let hydra = Hydra::new(&base, 4, 1);
        assert!(matches!(hydra.last("p/s/a").await, Last::Missing));
        assert!(matches!(hydra.last("p/s/b").await, Last::NotAsked));
        assert!(matches!(hydra.last("p/s/a").await, Last::Missing));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(hydra.stats()["not_asked"], 1);
        assert_eq!(hydra.stats()["cached"], 1);
    }

    #[tokio::test]
    async fn with_every_request_running_nothing_more_is_sent() {
        let (base, hits) = not_found_server().await;
        let hydra = Hydra::new(&base, 1, 30);
        let held = hydra.running.try_acquire().unwrap();
        assert!(matches!(hydra.last("p/s/a").await, Last::NotAsked));
        drop(held);
        assert!(matches!(hydra.last("p/s/a").await, Last::Missing));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn no_answer_is_kept_a_short_time() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let hydra = Hydra::new(&base, 4, 1);
        assert!(matches!(hydra.last("p/s/a").await, Last::NoAnswer));
        assert!(matches!(hydra.last("p/s/a").await, Last::NoAnswer));
        assert_eq!(hydra.stats()["not_asked"], 0);
        assert_eq!(Last::NoAnswer.ttl(), HYDRA_RETRY);
    }
}
