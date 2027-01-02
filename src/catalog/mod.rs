//! A page per package, NixOS module and path area: health, then the issues
//! and pull requests attached to it. Anyone may read them; a person who
//! logged in can subscribe, and reads what changed in a private Atom feed.

use axum::extract::{Form, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

use crate::affected::Verdict;
use crate::area::{Index, under};
use crate::attrs::{License, Meta};
use crate::channels::{Channel, Channels};
use crate::health::{Advisory, Health, Hydra, Last};
use crate::html::{Html, html};
use crate::hygiene;
use crate::links::{module_key, module_name, pkg_key};
use crate::model::{Issue, Pr};
use crate::score::{self, Score};
use crate::severity::{self, Worst};
use crate::ui::{Page, Section, Tab, Tone, badge, empty, item_row, kv};
use crate::web::{Shared, Snapshot, ago, icon, octicon, random_id};

pub(crate) mod area;
pub(crate) mod filter;
pub(crate) mod maintains;
pub(crate) mod module;
pub(crate) mod package;

use filter::Traits;
use package::{Wait, build_body, channel_names, hover, hydra_last, hydra_value, osv_worst};

const LIST: usize = 100;
const META_GUIDE: &str =
    "https://github.com/NixOS/nixpkgs/blob/master/pkgs/README.md#meta-attributes";
pub(crate) const FEED_DAYS: i64 = 30;
/// At most this many set events reach a feed, so the watched packages keep
/// their place in it.
const SET_EVENTS: usize = 50;
/// Directories a reader starts from; `ci/OWNERS` adds its own.
const TOP_AREAS: [&str; 14] = [
    "lib",
    "doc",
    "ci",
    "maintainers",
    "nixos/lib",
    "nixos/modules",
    "nixos/tests",
    "pkgs/stdenv",
    "pkgs/build-support",
    "pkgs/top-level",
    "pkgs/by-name",
    "pkgs/development/python-modules",
    "pkgs/development/haskell-modules",
    "pkgs/os-specific/linux",
];

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/packages", get(browse))
        .route("/p/:attr", get(package::page))
        .route("/m/*file", get(module::page))
        .route("/part/p/:attr", get(package::hydra_part))
        .route("/part/bot/:attr", get(package::bot_part))
        .route("/part/m/*file", get(module::hydra_part))
        .route("/a/*path", get(area::page))
        .route("/me/watch", post(add_watch))
        .route("/me/watch/remove", post(remove_watch))
        .route("/me/watch/maintained", post(watch_maintained))
        .route("/me/feed", post(new_feed))
        .route("/feed/:token", get(feed))
        .route("/api/v1/find/*name", get(api_find))
}

/// Counted once per pull request, for every ancestor of every file it
/// changes, so an area's count is a lookup.
pub fn open_by_dir(prs: &[Pr]) -> HashMap<String, usize> {
    let mut out: HashMap<String, usize> = HashMap::new();
    for pr in prs
        .iter()
        .filter(|p| p.is_open() && crate::links::TooLarge::of(p).is_none())
    {
        let mut dirs: HashSet<&str> = HashSet::new();
        for f in &pr.files {
            let mut p = f.as_str();
            while let Some((parent, _)) = p.rsplit_once('/') {
                dirs.insert(parent);
                p = parent;
            }
        }
        for d in dirs {
            *out.entry(d.to_string()).or_default() += 1;
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Subject {
    Pkg(String),
    Module(String),
    Area(String),
}

fn valid_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 200
        && !p.contains("..")
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./+".contains(c))
}

pub(crate) fn valid_login(l: &str) -> bool {
    !l.is_empty() && l.len() <= 39 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// What `q` names, with a directory only when something lives under it, so
/// a typo still lists what contains it.
fn known(s: &Snapshot, index: &Index, q: &str) -> Option<Subject> {
    match Subject::resolve(index, q)? {
        Subject::Area(p)
            if !s.open_by_dir.contains_key(&p)
                && !index.modules.keys().any(|f| under(f, &p))
                && !index
                    .pkgs
                    .values()
                    .any(|x| x.file.as_deref().is_some_and(|f| under(f, &p))) =>
        {
            None
        }
        sub => Some(sub),
    }
}

pub(crate) fn exact(s: &Snapshot, index: &Index, q: &str) -> Option<String> {
    known(s, index, q).map(|sub| sub.href())
}

/// `ci/OWNERS` names files too; their last segment has an extension.
fn is_file(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .is_some_and(|last| last.find('.').is_some_and(|i| i > 0))
}

impl Subject {
    pub fn key(&self) -> String {
        match self {
            Subject::Pkg(a) => pkg_key(a),
            Subject::Module(f) => module_key(f),
            Subject::Area(p) => format!("area:{p}"),
        }
    }

    pub fn parse(key: &str) -> Option<Subject> {
        let (kind, rest) = key.split_once(':')?;
        if !valid_path(rest) {
            return None;
        }
        match kind {
            "pkg" => Some(Subject::Pkg(rest.into())),
            "module" => Some(Subject::Module(rest.into())),
            "area" => Some(Subject::Area(rest.into())),
            _ => None,
        }
    }

    /// What a person types: an attribute, a package name, `nixos/NAME`, a
    /// module file, or a path.
    pub fn resolve(index: &Index, input: &str) -> Option<Subject> {
        let s = input.trim().trim_matches('/');
        if !valid_path(s) {
            return None;
        }
        if let Some(attr) = index.resolve(s) {
            return Some(Subject::Pkg(attr.to_string()));
        }
        if index.modules.contains_key(s) {
            return Some(Subject::Module(s.to_string()));
        }
        if s.starts_with("nixos/") && !s.starts_with("nixos/modules/") {
            if let Some(f) = index.modules.keys().find(|f| module_name(f) == s) {
                return Some(Subject::Module(f.clone()));
            }
        }
        s.contains('/').then(|| Subject::Area(s.to_string()))
    }

    pub fn href(&self) -> String {
        match self {
            Subject::Pkg(a) => format!("/p/{a}"),
            Subject::Module(f) => format!("/m/{f}"),
            Subject::Area(p) => format!("/a/{p}"),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Subject::Pkg(a) => a.clone(),
            Subject::Module(f) => module_name(f),
            Subject::Area(p) => format!("{p}/"),
        }
    }

    pub(crate) fn icon(&self) -> Html {
        match self {
            Subject::Pkg(_) => icon(octicon!("package")),
            Subject::Module(_) => icon(octicon!("gear")),
            Subject::Area(_) => icon(octicon!("file-directory")),
        }
    }
}

/// Pull requests and issues of a subject, newest first. The treewide pull
/// requests come after the others.
pub(crate) fn attached<'a>(
    s: &'a Snapshot,
    index: &Index,
    subject: &Subject,
) -> (Vec<&'a Pr>, Vec<&'a Issue>) {
    let (mut prs, issues) = attached_newest_first(s, index, subject);
    prs.sort_by_key(|p| p.treewide.is_some());
    (prs, issues)
}

fn attached_newest_first<'a>(
    s: &'a Snapshot,
    index: &Index,
    subject: &Subject,
) -> (Vec<&'a Pr>, Vec<&'a Issue>) {
    let pr = |n: &u64| s.pr_at.get(n).map(|&i| &s.pr_data[i]);
    let issue = |n: &u64| s.issue_at.get(n).map(|&i| &s.issues[i]);
    match subject {
        Subject::Pkg(_) | Subject::Module(_) => {
            let key = subject.key();
            (
                s.links
                    .prs
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .filter_map(pr)
                    .collect(),
                s.links
                    .issues
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .filter_map(issue)
                    .collect(),
            )
        }
        Subject::Area(path) => {
            let mut prs: Vec<&Pr> = s
                .pr_data
                .iter()
                .filter(|p| crate::links::TooLarge::of(p).is_none())
                .filter(|p| p.files.iter().any(|f| under(f, path)))
                .collect();
            prs.sort_by_key(|p| std::cmp::Reverse(p.number));
            let mut numbers: HashSet<u64> = HashSet::new();
            for (attr, p) in &index.pkgs {
                if p.file.as_deref().is_some_and(|f| under(f, path)) {
                    numbers.extend(s.links.issues.get(&pkg_key(attr)).into_iter().flatten());
                }
            }
            for f in index.modules.keys().filter(|f| under(f, path)) {
                numbers.extend(s.links.issues.get(&module_key(f)).into_iter().flatten());
            }
            for i in &s.issues {
                if i.mentions.iter().any(|m| under(m, path)) {
                    numbers.insert(i.number);
                }
            }
            let mut issues: Vec<&Issue> = numbers.iter().filter_map(issue).collect();
            issues.sort_by_key(|i| std::cmp::Reverse(i.number));
            (prs, issues)
        }
    }
}

/// Advisories whose nixpkgs issue is still open, or not synced yet. The sync
/// keeps only issues open or updated in its window, so once every open issue
/// is read, an issue it does not have closed long ago.
fn open_advisories<'a>(h: &'a Health, s: &Snapshot, attr: &str) -> Vec<&'a Advisory> {
    h.advisories
        .get(attr)
        .into_iter()
        .flatten()
        .filter(|a| match a.issue {
            None => true,
            Some(n) => match s.issue_at.get(&n) {
                Some(&i) => s.issues[i].is_open(),
                None => !s.issues_complete,
            },
        })
        .collect()
}

/// The open advisories with their verdict against master and the channels.
pub(crate) fn judged<'a>(
    h: &'a Health,
    s: &Snapshot,
    attr: &str,
) -> Vec<(&'a Advisory, &'a Verdict)> {
    open_advisories(h, s, attr)
        .into_iter()
        .map(|a| (a, h.verdict(attr, &a.code)))
        .collect()
}

/// The open advisories that can affect master: affected, or range unknown.
fn affecting<'a>(h: &'a Health, s: &Snapshot, attr: &str) -> Vec<&'a Advisory> {
    judged(h, s, attr)
        .into_iter()
        .filter(|(_, v)| v.open())
        .map(|(a, _)| a)
        .collect()
}

/// The newest upstream release and its source, unless nixpkgs already
/// carries it: under this attribute, or under another of the same package,
/// like `openssl_3`.
fn upstream_from<'a>(
    s: &Snapshot,
    index: &Index,
    h: &'a Health,
    attr: &str,
) -> Option<(&'a str, &'a str)> {
    let p = index.pkgs.get(attr)?;
    let (newest, from) = h.newest(attr, &p.version)?;
    // a release that nixpkgs carries under another attribute, or one off
    // the series this package tracks, is no news
    let carried = s.versions.get(&p.pname).is_some_and(|v| v.contains(newest));
    let off = s
        .series
        .get(attr)
        .is_some_and(|series| !crate::upstream::in_series(newest, series));
    (!carried && !off).then_some((newest, from))
}

pub(crate) fn upstream<'a>(
    s: &Snapshot,
    index: &Index,
    h: &'a Health,
    attr: &str,
) -> Option<&'a str> {
    upstream_from(s, index, h, attr).map(|(v, _)| v)
}

/// The text of the upstream badge of a row.
fn upstream_badge(version: &str) -> Html {
    html!(
        "<span title=\"Upstream released a newer version than nixpkgs has\">{version} available</span>"
    )
}

fn score_label(s: &Score) -> Html {
    let why = if s.reasons.is_empty() {
        "nothing to fix".to_string()
    } else {
        s.reasons
            .iter()
            .map(|r| format!("+{} {}", r.points, r.text))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let why = format!("Maintainer Mode's own score: {why}");
    crate::html::html!(
        "<span class=\"Label {}\" title=\"{}\">risk {}</span>",
        s.label_class(),
        why,
        s.risk
    )
}

/// The score of a package from everything the health sources know.
fn score_of(s: &Snapshot, index: &Index, h: &Health, attr: &str) -> Option<Score> {
    let p = index.pkgs.get(attr)?;
    let advisories = judged(h, s, attr);
    let osv: Vec<Worst> = h
        .osv_extra(attr)
        .into_iter()
        .map(|(_, v)| osv_worst(h, v))
        .collect();
    let gaps = hygiene::gaps(attr, p);
    Some(score::score(
        h,
        &score::Input {
            attr,
            package: p,
            advisories: &advisories,
            osv: &osv,
            upstream: upstream(s, index, h, attr),
            hygiene: gaps.as_deref(),
        },
    ))
}

/// Packages with an open advisory, by the worst band among their advisories.
#[derive(Debug, Default, Serialize, PartialEq)]
pub(crate) struct Bands {
    pub(crate) critical: usize,
    pub(crate) high: usize,
    pub(crate) medium: usize,
    pub(crate) low: usize,
    pub(crate) unscored: usize,
}

/// All of nixpkgs in numbers, one package per package name. Public data
/// only: the index, the health sources and the pull requests.
#[derive(Debug, Default, Serialize, PartialEq)]
pub(crate) struct PackageStats {
    pub(crate) rev: String,
    pub(crate) packages: usize,
    pub(crate) behind_upstream: usize,
    pub(crate) with_advisories: usize,
    pub(crate) advisories_by_band: Bands,
    pub(crate) unmaintained: usize,
    pub(crate) broken: usize,
    pub(crate) insecure: usize,
    pub(crate) with_packaging_gaps: usize,
    pub(crate) open_bumps: usize,
    pub(crate) bumps_median_age_days: Option<f64>,
    /// Packages whose open advisories master already fixes, while a channel
    /// still carries an affected version.
    pub(crate) fixed_in_master_only: usize,
    /// How the packages and modules spread over their maintainers.
    pub(crate) maintainers: crate::load::Spread,
    /// Open tracker issues that master and every channel already fix.
    pub(crate) tracker_issues_to_close: Vec<ToClose>,
    /// The canonical attribute of each package name, with what a search
    /// filter reads of it. The counts above are made from it.
    #[serde(skip)]
    pub(crate) traits: HashMap<String, Traits>,
}

/// An open tracker issue that nixpkgs already fixes everywhere.
#[derive(Debug, Serialize, PartialEq)]
pub(crate) struct ToClose {
    pub(crate) attr: String,
    pub(crate) code: String,
    pub(crate) title: String,
    pub(crate) issue: u64,
    pub(crate) fixed_in: Option<String>,
    /// The version in master.
    pub(crate) version: String,
}

/// Every attribute the tracker names, not one per package name: a triager
/// closes each issue.
fn to_close(s: &Snapshot, index: &Index, h: &Health) -> Vec<ToClose> {
    let mut out: Vec<ToClose> = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for attr in h.advisories.keys() {
        let Some(p) = index.pkgs.get(attr) else {
            continue;
        };
        for (a, v) in judged(h, s, attr) {
            let (Verdict::Fixed { fixed_in }, Some(issue)) = (v, a.issue) else {
                continue;
            };
            if seen.insert((attr, &a.code)) {
                out.push(ToClose {
                    attr: attr.clone(),
                    code: a.code.clone(),
                    title: a.title.clone(),
                    issue,
                    fixed_in: fixed_in.clone(),
                    version: p.version.clone(),
                });
            }
        }
    }
    out.sort_by(|a, b| a.attr.cmp(&b.attr).then(a.code.cmp(&b.code)));
    out
}

pub(crate) fn package_stats(s: &Snapshot, index: &Index, h: &Health) -> PackageStats {
    let mut out = PackageStats {
        rev: index.rev.clone(),
        ..Default::default()
    };
    for attr in index.by_pname.values() {
        let Some(t) = Traits::of(s, index, h, attr) else {
            continue;
        };
        out.packages += 1;
        out.behind_upstream += usize::from(t.outdated);
        out.fixed_in_master_only += usize::from(t.backport);
        if let Some(band) = t.band {
            out.with_advisories += 1;
            let b = &mut out.advisories_by_band;
            *match band {
                Some(severity::Band::Critical) => &mut b.critical,
                Some(severity::Band::High) => &mut b.high,
                Some(severity::Band::Medium) => &mut b.medium,
                Some(severity::Band::Low) => &mut b.low,
                None => &mut b.unscored,
            } += 1;
        }
        out.unmaintained += usize::from(t.unmaintained);
        out.broken += usize::from(t.broken);
        out.insecure += usize::from(t.insecure);
        out.with_packaging_gaps += usize::from(t.gaps);
        out.traits.insert(attr.clone(), t);
    }
    let bumps = crate::bumps::open(s, index, h);
    out.open_bumps = bumps.len();
    out.bumps_median_age_days = crate::bumps::median_age_days(&bumps, Utc::now());
    out.tracker_issues_to_close = to_close(s, index, h);
    out.maintainers = crate::load::spread(index);
    out
}

pub(crate) struct Flags {
    pub(crate) upstream: Option<String>,
    /// Open advisories that can affect master, OSV matches included.
    pub(crate) advisories: usize,
    unmaintained: bool,
    pub(crate) open_prs: usize,
    /// The treewide pull requests among `open_prs`.
    pub(crate) open_treewide: usize,
    pub(crate) open_issues: usize,
    /// Packages only.
    pub(crate) score: Option<Score>,
    /// A jobset's last Hydra build failed. Only the views of your packages
    /// set it.
    pub(crate) build_failed: bool,
    /// Upstream has a newer release, and the last attempt of the update bot
    /// failed. Only the views of your packages set it.
    pub(crate) bot_failed: bool,
    /// The update script of the package failed on the last attempt of the
    /// bot. Only the views of your packages set it.
    pub(crate) script_failed: bool,
}

impl Flags {
    pub(crate) fn of(s: &Snapshot, index: &Index, h: &Health, subject: &Subject) -> Flags {
        let (prs, issues) = attached_newest_first(s, index, subject);
        let (upstream, advisories, unmaintained, score) = match subject {
            Subject::Pkg(attr) => {
                let p = index.pkgs.get(attr);
                (
                    upstream(s, index, h, attr).map(String::from),
                    affecting(h, s, attr).len() + h.osv_extra(attr).len(),
                    p.is_some_and(|p| p.maintainers.is_empty() && p.teams.is_empty()),
                    score_of(s, index, h, attr),
                )
            }
            Subject::Module(f) => (
                None,
                0,
                index
                    .modules
                    .get(f)
                    .is_some_and(|m| m.maintainers.is_empty() && m.teams.is_empty()),
                None,
            ),
            Subject::Area(_) => (None, 0, false, None),
        };
        Flags {
            upstream,
            advisories,
            unmaintained,
            open_prs: prs.iter().filter(|p| p.is_open()).count(),
            open_treewide: prs
                .iter()
                .filter(|p| p.is_open() && p.treewide.is_some())
                .count(),
            open_issues: issues.iter().filter(|i| i.is_open()).count(),
            score,
            build_failed: false,
            bot_failed: false,
            script_failed: false,
        }
    }

    pub(crate) fn risk(&self) -> u32 {
        self.score.as_ref().map_or(0, |s| s.risk)
    }

    /// Worst first: the risk, then what it is made of, then activity.
    pub(crate) fn rank(&self) -> impl Ord {
        (
            std::cmp::Reverse(self.risk()),
            std::cmp::Reverse(self.advisories),
            self.upstream.is_none(),
            std::cmp::Reverse(self.open_prs + self.open_issues),
        )
    }

    pub(crate) fn badges(&self) -> Vec<Html> {
        let mut out = Vec::new();
        if let Some(s) = &self.score {
            out.push(score_label(s));
        }
        if self.advisories > 0 {
            out.push(badge(
                Tone::Danger,
                html!(
                    "{} {} advisor{}",
                    icon(octicon!("shield")),
                    self.advisories,
                    if self.advisories == 1 { "y" } else { "ies" }
                ),
            ));
        }
        if self.build_failed {
            out.push(badge(
                Tone::Danger,
                html!("{} build fails", icon(octicon!("x-circle-fill"))),
            ));
        }
        if let Some(u) = &self.upstream {
            out.push(badge(Tone::Attention, upstream_badge(u)));
        }
        if self.script_failed {
            out.push(badge(
                Tone::Danger,
                html!("{} update script failed", icon(octicon!("hubot"))),
            ));
        } else if self.bot_failed {
            out.push(badge(
                Tone::Attention,
                html!("{} update bot failed", icon(octicon!("hubot"))),
            ));
        }
        out
    }

    /// Counts that are zero are left out.
    pub(crate) fn meta(&self) -> String {
        let mut out = Vec::new();
        match self.open_prs {
            0 => {}
            1 => out.push("1 open PR".to_string()),
            n => out.push(format!("{n} open PRs")),
        }
        match self.open_issues {
            0 => {}
            1 => out.push("1 issue".to_string()),
            n => out.push(format!("{n} issues")),
        }
        if self.unmaintained {
            out.push("no maintainer".to_string());
        }
        out.join(" · ")
    }

    pub(crate) fn json(&self) -> Value {
        json!({
            "risk": self.score.as_ref().map(|s| s.risk),
            "risk_band": self.score.as_ref().map(|s| s.band()),
            "risk_reasons": self.score.as_ref().map(|s| &s.reasons),
            "upstream": self.upstream,
            "open_advisories": self.advisories,
            "unmaintained": self.unmaintained,
            "open_prs": self.open_prs,
            "open_issues": self.open_issues,
        })
    }
}

/// A package, a module or a directory in a list of the API.
#[derive(Serialize)]
pub(crate) struct SubjectRow {
    pub(crate) key: String,
    pub(crate) name: String,
    pub(crate) flags: Value,
}

impl SubjectRow {
    pub(crate) fn new(sub: &Subject, f: &Flags) -> Self {
        SubjectRow {
            key: sub.key(),
            name: sub.label(),
            flags: f.json(),
        }
    }
}

pub(crate) fn pr_row(p: &Pr) -> Html {
    use crate::ui::Kind;
    let kind = Kind::of_pr(&p.state);
    let ci = match p.ci.as_deref() {
        Some("SUCCESS") if p.is_open() => " · checks pass",
        Some("FAILURE" | "ERROR") if p.is_open() => " · checks fail",
        _ => "",
    };
    let when = match (p.merged_at, p.closed_at) {
        (Some(t), _) => format!("merged {} ago", ago(t)),
        (None, Some(t)) => format!("closed {} ago", ago(t)),
        _ => format!("opened {} ago", ago(p.created_at)),
    };
    let mut badges = if p.is_draft {
        vec![badge(Tone::Neutral, "draft")]
    } else {
        Vec::new()
    };
    badges.extend(p.treewide.as_ref().map(crate::web::treewide_badge));
    item_row(
        Some(kind),
        crate::prpage::title_link(p.number, Html::text(&p.title), "Link--primary text-bold"),
        "",
        html!(
            "#{n} by <a href=\"/u/{a}\">{a}</a> · {when}{ci}",
            n = p.number,
            a = p.author
        ),
        &badges,
        Html::new(),
    )
}

fn issue_row(i: &Issue) -> Html {
    use crate::ui::Kind;
    let when = match i.closed_at {
        Some(t) if !i.is_open() => format!("closed {} ago", ago(t)),
        _ => format!("opened {} ago", ago(i.created_at)),
    };
    let labels: Vec<Html> = i
        .labels
        .iter()
        .filter(|l| !l.starts_with("0.kind:") && !l.starts_with("9."))
        .map(|l| badge(Tone::Neutral, Html::text(l)))
        .collect();
    item_row(
        Some(if i.is_open() {
            Kind::ISSUE_OPEN
        } else {
            Kind::ISSUE_CLOSED
        }),
        Html::text(&i.title),
        &i.url,
        html!(
            "#{} by {} · {when} · {} comments",
            i.number,
            crate::web::person_link(&i.author),
            i.comments
        ),
        &labels,
        "",
    )
}

/// Open items in a box, closed ones folded under it.
fn section<T>(
    title: &str,
    items: &[&T],
    open: impl Fn(&T) -> bool,
    row: impl Fn(&T) -> Html,
) -> Html {
    let (o, c): (Vec<&&T>, Vec<&&T>) = items.iter().partition(|x| open(x));
    let mut body: Html = o.iter().take(LIST).map(|x| row(x)).collect();
    if o.is_empty() {
        body = empty("None open.");
    }
    if o.len() > LIST {
        body.push(&html!(
            "<div class=\"Box-footer f6 color-fg-muted\">{} more in the JSON API</div>",
            o.len() - LIST
        ));
    }
    let mut out = crate::ui::section(Html::text(title), Some(o.len()), None, body);
    if !c.is_empty() {
        out.push(&html!(
            "<details class=\"Box mb-4\"><summary class=\"Box-header\">Closed or merged in the last {} days <span class=\"Counter\">{}</span></summary>",
            crate::ledger::WINDOW_DAYS,
            c.len()
        ));
        for x in c.iter().take(LIST) {
            out.push(&row(x));
        }
        out.push(&Html::from("</details>"));
    }
    out
}

/// `after_title` follows the link, such as a version.
pub(crate) fn subject_row(
    sub: &Subject,
    f: &Flags,
    after_title: impl Into<Html>,
    status: impl Into<Html>,
) -> Html {
    let after_title = after_title.into();
    item_row(
        None,
        html!(
            "<a class=\"Link--primary text-bold\" href=\"{}\">{} {}</a>{after_title}",
            sub.href(),
            sub.icon(),
            sub.label()
        ),
        "",
        Html::text(&f.meta()),
        &f.badges(),
        status,
    )
}

fn people_links(logins: &[String]) -> Html {
    if logins.is_empty() {
        return "<span class=\"color-fg-muted\">none</span>".into();
    }
    crate::web::people(logins)
}

fn teams_html(index: &Index, teams: &[String]) -> Html {
    crate::html::join(
        teams.iter().map(|t| {
            html!(
                "{t} ({})",
                people_links(index.teams.get(t).map(Vec::as_slice).unwrap_or(&[]))
            )
        }),
        "; ",
    )
}

fn source_link(rev: &str, file: &str) -> Html {
    let r = if rev.is_empty() { "master" } else { rev };
    html!(
        "<a class=\"branch-name\" href=\"https://github.com/NixOS/nixpkgs/blob/{r}/{f}\">{f}</a>",
        f = file
    )
}

fn subscribe_button(watching: Option<bool>, subject: &Subject) -> Html {
    match watching {
        None => "<a class=\"btn btn-sm\" href=\"/auth/login\">Sign in to watch</a>".into(),
        Some(false) => html!(
            "<form method=\"post\" action=\"/me/watch\" class=\"d-inline\"><input type=\"hidden\" name=\"key\" value=\"{}\">\
             <button class=\"btn btn-sm btn-primary\" type=\"submit\">{} Watch</button></form>",
            subject.key(),
            icon(octicon!("bell"))
        ),
        Some(true) => html!(
            "<form method=\"post\" action=\"/me/watch/remove\" class=\"d-inline\"><input type=\"hidden\" name=\"key\" value=\"{}\">\
             <button class=\"btn btn-sm\" type=\"submit\">Stop watching</button></form>",
            subject.key()
        ),
    }
}

fn watching(app: &crate::web::App, viewer: Option<&str>, subject: &Subject) -> Option<bool> {
    let v = viewer?;
    Some(
        app.store
            .watched(v)
            .unwrap_or_default()
            .contains(&subject.key()),
    )
}

fn not_found(app: &crate::web::App, viewer: Option<&str>, what: &str) -> Response {
    let body = html!(
        "<div class=\"blankslate\"><p>{what} is not in the nixpkgs index{}.</p><p><a href=\"/packages\">Search packages, modules and directories</a></p></div>",
        if app.index.read().unwrap().rev.is_empty() {
            " yet: the first index is still being built"
        } else {
            ""
        }
    );
    (
        StatusCode::NOT_FOUND,
        Page::new(Section::Packages, "Not found")
            .body(body)
            .render(app, viewer),
    )
        .into_response()
}

/// Packages and modules under a path, the ones that need attention first.
/// One row per package name and file: an alias shares both with its target,
/// while `python3Packages.protobuf` shares only the name with `protobuf`.
fn contents(index: &Index, s: &Snapshot, h: &Health, path: &str) -> Vec<(Subject, Flags)> {
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    let mut pkgs: Vec<&String> = Vec::new();
    for canonical in [true, false] {
        for (attr, p) in &index.pkgs {
            let Some(f) = p.file.as_deref().filter(|f| under(f, path)) else {
                continue;
            };
            if (index.by_pname.get(&p.pname) == Some(attr)) == canonical
                && seen.insert((&p.pname, f))
            {
                pkgs.push(attr);
            }
        }
    }
    let mut v: Vec<(Subject, Flags)> = pkgs
        .into_iter()
        .map(|attr| Subject::Pkg(attr.clone()))
        .chain(
            index
                .modules
                .keys()
                .filter(|f| under(f, path))
                .map(|f| Subject::Module(f.clone())),
        )
        .map(|sub| {
            let f = Flags::of(s, index, h, &sub);
            (sub, f)
        })
        .collect();
    v.sort_by_key(|(sub, f)| (f.rank(), sub.label()));
    v
}

pub(crate) fn subject_rows(rows: &[(Subject, Flags)]) -> Html {
    let mut out = Html::new();
    for (sub, f) in rows.iter().take(LIST) {
        out.push(&subject_row(sub, f, "", ""));
    }
    if rows.len() > LIST {
        out.push(&html!(
            "<div class=\"Box-footer f6 color-fg-muted\">{} more in the JSON API</div>",
            rows.len() - LIST
        ));
    }
    out
}

#[derive(Deserialize)]
struct Search {
    q: Option<String>,
    filter: Option<String>,
    after: Option<u64>,
    /// One set of the machines filter.
    set: Option<String>,
    /// One output label of that set.
    output: Option<String>,
}

/// Signed out, the catalog of nixpkgs. Signed in, the one list of what is
/// yours, with a choice of its parts on top; `filter=all` is the catalog.
/// A search of all of nixpkgs goes to `/search`, so old links keep working.
async fn browse(
    State(app): State<Shared>,
    headers: HeaderMap,
    Query(search): Query<Search>,
) -> Response {
    use crate::mine::{Filter, Interests};
    let viewer = app.viewer(&headers);
    let q = search.q.unwrap_or_default().trim().to_string();
    let filter = Filter::parse(search.filter.as_deref(), !q.is_empty());
    if !q.is_empty() && (viewer.is_none() || filter == Filter::All) {
        let to = format!("/search?q={}", crate::github::urlencode(&q));
        return Redirect::to(&to).into_response();
    }
    let catalog = Page::new(Section::Packages, "Packages, modules and directories")
        .icon(octicon!("package"))
        .sub(CATALOG_SUB);
    let Some(login) = viewer else {
        return catalog.body(catalog_body(&app, false)).render(&app, None);
    };
    let tabs = |all: bool| {
        vec![
            Tab::new("/packages", "Your packages", !all),
            Tab::new("/packages?filter=all", "All of nixpkgs", all),
        ]
    };
    if filter == Filter::All {
        return catalog
            .subnav(tabs(true))
            .body(catalog_body(&app, true))
            .render(&app, Some(&login));
    }
    let interests = Interests::of(&app, &login);
    let title = match filter {
        Filter::Mine => "Your packages".to_string(),
        f => format!("Your packages: {}", f.label()),
    };
    let page = Page::new(Section::Packages, title)
        .heading("Packages")
        .icon(octicon!("package"))
        .subnav(tabs(false));
    let v = crate::mine::view(
        &app,
        &login,
        &interests,
        filter,
        &q,
        search.after,
        crate::mine::Pick {
            set: search.set.as_deref(),
            output: search.output.as_deref(),
        },
    );
    page.sub(v.sub)
        .actions(v.actions)
        .body(v.body)
        .render(&app, Some(&login))
}

const CATALOG_SUB: &str = "Each one has a page with its health, issues and pull requests. Watch the ones that are important to you.";

/// The catalog: the directories. The search box of the header finds the
/// rest.
fn catalog_body(app: &crate::web::App, signed_in: bool) -> Html {
    let s = app.snap();
    let index = app.index.read().unwrap();
    let mut out = html!(
        "<p class=\"color-fg-muted\">Use the search box at the top, or press <kbd>/</kbd>, to find a package, a module or a person.</p>{}",
        crate::search::page_form("", "gap-2 mb-3")
    );
    if signed_in {
        out.push(&Html::from(
            "<p><a href=\"/review?tab=bumps&amp;filter=mine\">Version bumps</a></p>",
        ));
    } else {
        out.push(&Html::from(
            "<p><a href=\"/review?tab=bumps\">Version bumps</a></p>",
        ));
    }
    {
        let mut areas: Vec<String> = TOP_AREAS.iter().map(|a| a.to_string()).collect();
        areas.extend(
            index
                .owners
                .iter()
                .map(|(p, _)| p.clone())
                .filter(|p| !is_file(p)),
        );
        areas.sort();
        areas.dedup();
        let list: Html = areas
            .iter()
            .map(|a| {
                let n = s.open_by_dir.get(a).copied().unwrap_or(0);
                let meta = match n {
                    0 => String::new(),
                    1 => "1 open pull request".to_string(),
                    n => format!("{n} open pull requests"),
                };
                item_row(
                    None,
                    html!("{} {a}/", icon(octicon!("file-directory"))),
                    &format!("/a/{a}"),
                    Html::text(&meta),
                    &[],
                    "",
                )
            })
            .collect();
        out.push(&crate::ui::section("Directories", None, None, list));
    }
    out
}

/// What a name resolves to first, then packages, modules and busy
/// directories whose name contains it.
pub(crate) fn search(s: &Snapshot, index: &Index, q: &str) -> Vec<Subject> {
    let ql = q.to_lowercase();
    let mut hits: Vec<Subject> = Vec::new();
    if let Some(sub) = known(s, index, q) {
        hits.push(sub);
    }
    let mut pkgs: Vec<&String> = index
        .by_pname
        .iter()
        .filter(|(pname, _)| pname.to_lowercase().contains(&ql))
        .map(|(_, attr)| attr)
        .collect();
    pkgs.extend(
        index
            .pkgs
            .keys()
            .filter(|a| a.contains('.') && a.to_lowercase().contains(&ql)),
    );
    pkgs.sort_by_key(|a| (a.len(), a.as_str()));
    pkgs.dedup();
    hits.extend(pkgs.into_iter().take(50).map(|a| Subject::Pkg(a.clone())));
    let mut mods: Vec<&String> = index
        .modules
        .keys()
        .filter(|f| f.to_lowercase().contains(&ql))
        .collect();
    mods.sort_by_key(|f| (module_name(f).len(), f.as_str()));
    hits.extend(
        mods.into_iter()
            .take(30)
            .map(|f| Subject::Module(f.clone())),
    );
    let mut dirs: Vec<&String> = s
        .open_by_dir
        .keys()
        .filter(|d| d.to_lowercase().contains(&ql))
        .collect();
    dirs.sort_by_key(|d| (d.len(), d.as_str()));
    hits.extend(dirs.into_iter().take(20).map(|d| Subject::Area(d.clone())));
    let mut seen = HashSet::new();
    hits.retain(|h| seen.insert(h.clone()));
    hits
}

pub(crate) struct Maintained {
    pub(crate) packages: Vec<(Subject, Option<String>)>,
    pub(crate) modules: Vec<(Subject, Option<String>)>,
}

/// What a login maintains, directly or through a team (named in the second
/// field). One row per package name: the other attributes of the same
/// package are aliases or other package sets.
pub(crate) fn maintained(index: &Index, login: &str) -> Maintained {
    let l = login.to_lowercase();
    let teams: Vec<&String> = index
        .teams
        .iter()
        .filter(|(_, m)| m.contains(&l))
        .map(|(t, _)| t)
        .collect();
    let via = |maintainers: &[String], ts: &[String]| -> Option<Option<String>> {
        if maintainers.iter().any(|m| m.to_lowercase() == l) {
            return Some(None);
        }
        ts.iter()
            .find(|t| teams.contains(t))
            .map(|t| Some(t.clone()))
    };
    let mut packages: BTreeMap<String, (Subject, Option<String>)> = BTreeMap::new();
    for (attr, p) in &index.pkgs {
        if let Some(how) = via(&p.maintainers, &p.teams) {
            let canonical = index.by_pname.get(&p.pname).unwrap_or(attr);
            let key = if index.pkgs.get(canonical).is_some_and(|c| c.file == p.file) {
                canonical.clone()
            } else {
                attr.clone()
            };
            packages
                .entry(key.clone())
                .or_insert((Subject::Pkg(key), how));
        }
    }
    let modules = index
        .modules
        .iter()
        .filter_map(|(f, m)| {
            via(&m.maintainers, &m.teams).map(|how| (Subject::Module(f.clone()), how))
        })
        .collect();
    Maintained {
        packages: packages.into_values().collect(),
        modules,
    }
}

/// A small flag when a channel lags master, with both versions on hover.
pub(crate) fn lag_label(ch: &Channels, attr: &str, master: &str) -> Html {
    lag_of(&ch.behind(attr, master), attr, master)
}

/// [`lag_label`] for the channels that lag master.
pub(crate) fn lag_of(behind: &[&Channel], attr: &str, master: &str) -> Html {
    if behind.is_empty() {
        return Html::new();
    }
    html!(
        " <span class=\"Label\" title=\"{}\">behind in {}</span>",
        hover(behind, attr, master),
        channel_names(behind)
    )
}

#[derive(Deserialize)]
struct WatchForm {
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

async fn add_watch(
    State(app): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<WatchForm>,
) -> Response {
    let Some(login) = app.viewer(&headers) else {
        return Redirect::to("/auth/login").into_response();
    };
    let subject = match (&f.key, &f.name) {
        (Some(k), _) => Subject::parse(k),
        (None, Some(n)) => Subject::resolve(&app.index.read().unwrap(), n),
        _ => None,
    };
    let Some(subject) = subject else {
        return (
            StatusCode::BAD_REQUEST,
            "not a package, a module or a nixpkgs path",
        )
            .into_response();
    };
    if let Err(e) = app.store.watch(&login, &subject.key()) {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    crate::notify::recount_one(&app, &login);
    let back = if f.name.is_some() {
        "/packages?filter=watch".to_string()
    } else {
        subject.href()
    };
    Redirect::to(&back).into_response()
}

async fn remove_watch(
    State(app): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<WatchForm>,
) -> Response {
    let Some(login) = app.viewer(&headers) else {
        return Redirect::to("/auth/login").into_response();
    };
    let Some(key) = f.key else {
        return (StatusCode::BAD_REQUEST, "no key").into_response();
    };
    if let Err(e) = app.store.unwatch(&login, &key) {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    crate::notify::recount_one(&app, &login);
    let back = match Subject::parse(&key) {
        Some(s)
            if headers
                .get(header::REFERER)
                .and_then(|r| r.to_str().ok())
                .is_some_and(|r| !r.contains("/packages")) =>
        {
            s.href()
        }
        _ => "/packages?filter=watch".into(),
    };
    Redirect::to(&back).into_response()
}

async fn watch_maintained(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let Some(login) = app.viewer(&headers) else {
        return Redirect::to("/auth/login").into_response();
    };
    let m = maintained(&app.index.read().unwrap(), &login);
    for (sub, _) in m.packages.iter().chain(&m.modules) {
        if let Err(e) = app.store.watch(&login, &sub.key()) {
            return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
        }
    }
    crate::notify::recount_one(&app, &login);
    Redirect::to("/packages?filter=maintain").into_response()
}

async fn new_feed(State(app): State<Shared>, headers: HeaderMap) -> Response {
    let Some(login) = app.viewer(&headers) else {
        return Redirect::to("/auth/login").into_response();
    };
    if let Err(e) = app.store.set_feed_token(&login, &random_id()) {
        return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response();
    }
    Redirect::to("/me/settings#feed").into_response()
}

pub(crate) fn subscriptions(app: &crate::web::App, login: &str) -> Vec<Subject> {
    app.store
        .watched(login)
        .unwrap_or_default()
        .iter()
        .filter_map(|k| Subject::parse(k))
        .collect()
}

/// The `#feed` section of `/me/settings`.
pub(crate) fn feed_box(app: &crate::web::App, login: &str) -> Html {
    match app.store.feed_token(login).ok().flatten() {
        Some(t) => html!(
            "<p>Add this link to a feed reader. It is private: anyone with it reads what you watch, and the advisories and releases of your package set.</p>\
             <input class=\"form-control width-full mb-2\" readonly value=\"{}/feed/{t}\" aria-label=\"feed link\">\
             <form method=\"post\" action=\"/me/feed\"><button class=\"btn btn-sm\" type=\"submit\">Replace the link</button></form>",
            app.public_url.trim_end_matches('/')
        ),
        None => "<form method=\"post\" action=\"/me/feed\"><button class=\"btn btn-sm\" type=\"submit\">Make a feed link</button></form>"
            .into(),
    }
}

pub(crate) struct Event {
    pub(crate) at: DateTime<Utc>,
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) subject: String,
}

/// What a login's feed and inbox show: the events of their subscriptions,
/// then those of their package set and of their own pull requests, newest
/// first.
pub(crate) fn person_events(app: &crate::web::App, login: &str) -> Vec<Event> {
    let subs = subscriptions(app, login);
    let s = app.snap();
    let h = app.health.read().unwrap().clone();
    let set = crate::sets::set_attrs(app, login);
    let base = app.public_url.trim_end_matches('/');
    let index = app.index.read().unwrap();
    let since = Utc::now() - Duration::days(FEED_DAYS);
    let mut list = events(&s, &index, &h, &subs, since);
    let mut seen: HashSet<String> = list.iter().map(|e| e.id.clone()).collect();
    for mut e in set_events(&s, &index, &h, &set, since) {
        if seen.insert(e.id.clone()) {
            if e.url.is_empty() {
                e.url = format!("{base}/p/{}", e.subject);
            }
            list.push(e);
        }
    }
    let builds = crate::builds::interests(&index, login, &subs);
    list.extend(crate::builds::events(app, &builds, since));
    let plans = crate::followup::Plans::of(app, login, s.committers.is(login));
    list.extend(crate::followup::events(
        &s.pr_data,
        login,
        &plans,
        Utc::now(),
        since,
    ));
    list.sort_by_key(|e| std::cmp::Reverse(e.at));
    list.truncate(200);
    list
}

fn events(
    s: &Snapshot,
    index: &Index,
    h: &Health,
    subs: &[Subject],
    since: DateTime<Utc>,
) -> Vec<Event> {
    let mut out: Vec<Event> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for sub in subs {
        let label = sub.label();
        let (prs, issues) = attached(s, index, sub);
        for p in prs {
            let mut push = |at: DateTime<Utc>, verb: &str| {
                if at >= since && seen.insert(format!("pr-{}-{verb}", p.number)) {
                    out.push(Event {
                        at,
                        id: format!("pr-{}-{verb}", p.number),
                        title: format!("{verb}: #{} {}", p.number, p.title),
                        url: p.url.clone(),
                        subject: label.clone(),
                    });
                }
            };
            push(p.created_at, "pull request opened");
            if let Some(t) = p.merged_at {
                push(t, "merged");
            } else if let Some(t) = p.closed_at.filter(|_| !p.is_open()) {
                push(t, "pull request closed");
            }
        }
        for i in issues {
            let mut push = |at: DateTime<Utc>, verb: &str| {
                if at >= since && seen.insert(format!("issue-{}-{verb}", i.number)) {
                    out.push(Event {
                        at,
                        id: format!("issue-{}-{verb}", i.number),
                        title: format!("{verb}: #{} {}", i.number, i.title),
                        url: i.url.clone(),
                        subject: label.clone(),
                    });
                }
            };
            push(i.created_at, "issue opened");
            if let Some(t) = i.closed_at.filter(|_| !i.is_open()) {
                push(t, "issue closed");
            }
        }
        if let Subject::Pkg(attr) = sub {
            for (a, _) in judged(h, s, attr).into_iter().filter(|(_, v)| !v.fixed()) {
                let at = a
                    .issue
                    .and_then(|n| s.issue_at.get(&n))
                    .map(|&i| s.issues[i].created_at);
                if let Some(at) = at.filter(|t| *t >= since) {
                    if seen.insert(format!("advisory-{}-{attr}", a.code)) {
                        out.push(Event {
                            at,
                            id: format!("advisory-{}-{attr}", a.code),
                            title: format!("advisory {}: {}", a.code, a.title),
                            url: a.url(),
                            subject: label.clone(),
                        });
                    }
                }
            }
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.at));
    out.truncate(200);
    out
}

/// Events for the packages of a private set: advisories and upstream
/// releases only. A closure holds thousands of packages, and every pull
/// request against them would drown the feed.
fn set_events(
    s: &Snapshot,
    index: &Index,
    h: &Health,
    attrs: &[String],
    since: DateTime<Utc>,
) -> Vec<Event> {
    let mut out = Vec::new();
    for attr in attrs {
        for (a, _) in judged(h, s, attr).into_iter().filter(|(_, v)| !v.fixed()) {
            let at = a
                .issue
                .and_then(|n| s.issue_at.get(&n))
                .map(|&i| s.issues[i].created_at);
            if let Some(at) = at.filter(|t| *t >= since) {
                out.push(Event {
                    at,
                    id: format!("advisory-{}-{attr}", a.code),
                    title: format!("advisory {}: {}", a.code, a.title),
                    url: a.url(),
                    subject: attr.clone(),
                });
            }
        }
        if let Some(v) = upstream(s, index, h, attr) {
            if let Some(at) = h.upstream_since(attr, v).filter(|t| *t >= since) {
                out.push(Event {
                    at,
                    id: format!("upstream-{attr}-{v}"),
                    title: format!("upstream released {v}"),
                    url: String::new(),
                    subject: attr.clone(),
                });
            }
        }
    }
    out.sort_by_key(|e| std::cmp::Reverse(e.at));
    out.truncate(SET_EVENTS);
    out
}

/// XML 1.0 has no escape for most control characters; one in a title would
/// make the whole feed unreadable.
fn xml(s: &str) -> String {
    let s: String = s
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
        .collect();
    Html::text(&s).into_string().replace('\'', "&apos;")
}

async fn feed(State(app): State<Shared>, Path(token): Path<String>) -> Response {
    let token = token.trim_end_matches(".atom");
    let Some(login) = app.store.feed_login(token).ok().flatten() else {
        return (StatusCode::NOT_FOUND, "no such feed").into_response();
    };
    let base = app.public_url.trim_end_matches('/');
    let list = person_events(&app, &login);
    let updated = list.first().map_or_else(Utc::now, |e| e.at);
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<feed xmlns=\"http://www.w3.org/2005/Atom\">\
         <title>Maintainer Mode: what {l} watches</title><id>{b}/feed/{l}</id><updated>{}</updated>\
         <link rel=\"alternate\" href=\"{b}/inbox\"/>",
        updated.to_rfc3339(),
        l = xml(&login),
        b = xml(base)
    );
    for e in list {
        let _ = write!(
            out,
            "<entry><id>{b}/e/{}</id><title>{}: {}</title><updated>{}</updated><link href=\"{}\"/><author><name>{}</name></author></entry>",
            xml(&e.id),
            xml(&e.subject),
            xml(&e.title),
            e.at.to_rfc3339(),
            xml(&e.url),
            xml(&e.subject),
            b = xml(base)
        );
    }
    out.push_str("</feed>");
    (
        [
            (header::CONTENT_TYPE, "application/atom+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "private, max-age=300"),
        ],
        out,
    )
        .into_response()
}

fn pr_json(p: &Pr) -> Value {
    json!({
        "number": p.number, "title": p.title, "url": p.url, "author": p.author,
        "state": p.state, "draft": p.is_draft, "ci": p.ci,
        "created_at": p.created_at, "merged_at": p.merged_at, "closed_at": p.closed_at,
        "treewide": p.treewide,
    })
}

fn issue_json(i: &Issue) -> Value {
    json!({
        "number": i.number, "title": i.title, "url": i.url, "author": i.author,
        "state": i.state, "labels": i.labels, "comments": i.comments,
        "created_at": i.created_at, "closed_at": i.closed_at,
    })
}

fn pr_briefs<S: serde::Serializer>(prs: &[&Pr], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(prs.iter().map(|p| pr_json(p)))
}

fn issue_briefs<S: serde::Serializer>(issues: &[&Issue], s: S) -> Result<S::Ok, S::Error> {
    s.collect_seq(issues.iter().map(|i| issue_json(i)))
}

/// What every subject page and its API answer share: the subject, its
/// flags, and the pull requests and issues attached to it.
#[derive(Serialize)]
pub(crate) struct SubjectView<'a> {
    #[serde(flatten)]
    pub(crate) row: SubjectRow,
    #[serde(serialize_with = "pr_briefs")]
    pub(crate) prs: Vec<&'a Pr>,
    #[serde(serialize_with = "issue_briefs")]
    pub(crate) issues: Vec<&'a Issue>,
}

impl<'a> SubjectView<'a> {
    pub(crate) fn of(s: &'a Snapshot, index: &Index, h: &Health, subject: &Subject) -> Self {
        let (prs, issues) = attached(s, index, subject);
        SubjectView {
            row: SubjectRow::new(subject, &Flags::of(s, index, h, subject)),
            prs,
            issues,
        }
    }

    /// The pull requests and issues sections of the page.
    pub(crate) fn sections(&self) -> Html {
        let mut out = section("Pull requests", &self.prs, |p| p.is_open(), pr_row);
        out.push(&section("Issues", &self.issues, |i| i.is_open(), issue_row));
        out
    }
}

pub(crate) fn subject_list(app: &crate::web::App, subjects: &[Subject]) -> Vec<Value> {
    let s = app.snap();
    let h = app.health.read().unwrap().clone();
    let index = app.index.read().unwrap();
    subjects
        .iter()
        .map(|sub| json!(SubjectRow::new(sub, &Flags::of(&s, &index, &h, sub))))
        .collect()
}

/// Sends a name to the API of what it resolves to, so a client needs to know
/// only the name.
async fn api_find(State(app): State<Shared>, Path(name): Path<String>) -> Response {
    match Subject::resolve(&app.index.read().unwrap(), &name) {
        Some(sub) => Redirect::temporary(&format!("/api/v1{}", api_path(&sub))).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "not a package, a module or a nixpkgs path"})),
        )
            .into_response(),
    }
}

fn api_path(sub: &Subject) -> String {
    match sub {
        Subject::Pkg(a) => format!("/packages/{a}"),
        Subject::Module(f) => format!("/modules/{f}"),
        Subject::Area(p) => format!("/areas/{p}"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::package::{advisories_html, channels_html, closed_advisories, package_box};
    use super::*;
    use crate::area::{Module, Package};

    #[test]
    fn owners_files_are_not_directories() {
        assert!(is_file("doc/redirects.json"));
        assert!(is_file("default.nix"));
        assert!(!is_file("pkgs/development/python-modules"));
        assert!(!is_file(".github"));
        assert!(valid_login("zimbatm"));
        assert!(!valid_login("a/b"));
    }

    fn index() -> Index {
        let mut i = Index::default();
        for (attr, pname, m, t) in [
            ("hello", "hello", vec!["Alice"], vec![]),
            ("python3Packages.foo", "foo", vec![], vec!["py"]),
        ] {
            i.pkgs.insert(
                attr.into(),
                Package {
                    pname: pname.into(),
                    version: "1".into(),
                    file: Some(format!("pkgs/{pname}/default.nix")),
                    maintainers: m.into_iter().map(String::from).collect(),
                    teams: t.into_iter().map(String::from).collect(),
                    facts: None,
                    meta: None,
                },
            );
            i.by_pname.insert(pname.into(), attr.into());
        }
        i.modules.insert(
            "nixos/modules/services/misc/gitea.nix".into(),
            Module {
                maintainers: vec!["alice".into()],
                teams: vec![],
            },
        );
        i.teams.insert("py".into(), vec!["alice".into()]);
        i
    }

    #[test]
    fn a_release_off_the_series_a_package_tracks_is_no_news() {
        let mut i = Index::default();
        for (attr, v) in [("wesnoth", "1.18.8"), ("wesnoth-devel", "1.19.28")] {
            i.pkgs.insert(
                attr.into(),
                Package {
                    pname: attr.into(),
                    version: v.into(),
                    file: Some("pkgs/by-name/we/wesnoth/package.nix".into()),
                    ..Default::default()
                },
            );
        }
        let mut h = Health::default();
        h.set_upstream(
            [
                ("wesnoth".to_string(), "1.19.29".to_string()),
                ("wesnoth-devel".to_string(), "1.19.29".to_string()),
            ]
            .into(),
            Utc::now(),
        );
        let mut s = Snapshot::default();
        assert_eq!(upstream(&s, &i, &h, "wesnoth"), Some("1.19.29"));
        s.series = crate::upstream::series_map(&i);
        assert_eq!(s.series.get("wesnoth").map(String::as_str), Some("1.18"));
        assert_eq!(upstream(&s, &i, &h, "wesnoth"), None);
        assert_eq!(upstream(&s, &i, &h, "wesnoth-devel"), Some("1.19.29"));
        h.set_upstream(
            [("wesnoth".to_string(), "1.18.9".to_string())].into(),
            Utc::now(),
        );
        assert_eq!(upstream(&s, &i, &h, "wesnoth"), Some("1.18.9"));
    }

    #[test]
    fn input_resolves_to_a_package_a_module_or_an_area() {
        let i = index();
        assert_eq!(
            Subject::resolve(&i, "hello"),
            Some(Subject::Pkg("hello".into()))
        );
        assert_eq!(
            Subject::resolve(&i, "foo"),
            Some(Subject::Pkg("python3Packages.foo".into()))
        );
        assert_eq!(
            Subject::resolve(&i, "nixos/gitea"),
            Some(Subject::Module(
                "nixos/modules/services/misc/gitea.nix".into()
            ))
        );
        assert_eq!(
            Subject::resolve(&i, "pkgs/development/"),
            Some(Subject::Area("pkgs/development".into()))
        );
        assert_eq!(Subject::resolve(&i, "../etc"), None);
        assert_eq!(
            Subject::parse("pkg:hello"),
            Some(Subject::Pkg("hello".into()))
        );
        assert_eq!(Subject::parse("evil:x"), None);
    }

    #[test]
    fn a_login_maintains_directly_and_through_a_team() {
        let m = maintained(&index(), "ALICE");
        assert_eq!(
            m.packages,
            vec![
                (Subject::Pkg("hello".into()), None),
                (
                    Subject::Pkg("python3Packages.foo".into()),
                    Some("py".into())
                )
            ]
        );
        assert_eq!(m.modules.len(), 1);
    }

    fn issue(number: u64, state: &str) -> Issue {
        Issue {
            number,
            title: format!("issue {number}"),
            url: format!("https://github.com/NixOS/nixpkgs/issues/{number}"),
            author: "alice".into(),
            state: state.into(),
            created_at: crate::ledger::tests::t(0),
            updated_at: crate::ledger::tests::t(0),
            closed_at: None,
            labels: vec![],
            comments: 0,
            mentions: vec![],
        }
    }
    pub(crate) fn dated_issue(number: u64, created_at: DateTime<Utc>) -> Issue {
        Issue {
            number,
            title: String::new(),
            url: String::new(),
            author: String::new(),
            state: "OPEN".into(),
            created_at,
            updated_at: created_at,
            closed_at: None,
            labels: vec![],
            comments: 0,
            mentions: vec![],
        }
    }

    #[test]
    fn an_advisory_whose_issue_the_sync_never_saw_is_closed_once_the_sync_is_complete() {
        let mut h = Health::default();
        h.advisories.insert(
            "hello".into(),
            [(None, "A"), (Some(1), "B"), (Some(2), "C"), (Some(3), "D")]
                .into_iter()
                .map(|(issue, code)| Advisory {
                    code: code.into(),
                    cves: vec![],
                    title: code.into(),
                    issue,
                    ranges: vec![],
                })
                .collect(),
        );
        let mut s = Snapshot {
            issues: vec![issue(1, "OPEN"), issue(2, "CLOSED")],
            ..Default::default()
        };
        s.issue_at = [(1, 0), (2, 1)].into();
        let codes = |s: &Snapshot| -> Vec<String> {
            open_advisories(&h, s, "hello")
                .iter()
                .map(|a| a.code.clone())
                .collect()
        };
        assert_eq!(codes(&s), ["A", "B", "D"]);
        s.issues_complete = true;
        assert_eq!(codes(&s), ["A", "B"]);
    }

    #[test]
    fn an_area_lists_a_package_that_shares_its_name_with_one_elsewhere() {
        let mut i = Index::default();
        for (attr, file) in [
            (
                "protobuf",
                "pkgs/development/libraries/protobuf/default.nix",
            ),
            (
                "protobuf_3",
                "pkgs/development/libraries/protobuf/default.nix",
            ),
            (
                "python3Packages.protobuf",
                "pkgs/development/python-modules/protobuf/default.nix",
            ),
        ] {
            i.pkgs.insert(
                attr.into(),
                Package {
                    pname: "protobuf".into(),
                    file: Some(file.into()),
                    ..Default::default()
                },
            );
        }
        i.by_pname.insert("protobuf".into(), "protobuf".into());
        let s = Snapshot::default();
        let h = Health::default();
        let names = |path: &str| -> Vec<String> {
            contents(&i, &s, &h, path)
                .iter()
                .map(|(sub, _)| sub.label())
                .collect()
        };
        assert_eq!(
            names("pkgs/development/python-modules"),
            ["python3Packages.protobuf"]
        );
        assert_eq!(names("pkgs/development/libraries"), ["protobuf"]);
    }

    #[test]
    fn an_area_lists_the_riskiest_package_first() {
        let mut i = Index::default();
        for (attr, maintainers) in [("aaa", vec!["alice".to_string()]), ("zzz", vec![])] {
            i.pkgs.insert(
                attr.into(),
                Package {
                    pname: attr.into(),
                    version: "1.0".into(),
                    file: Some(format!("pkgs/by-name/{attr}/package.nix")),
                    maintainers,
                    ..Default::default()
                },
            );
            i.by_pname.insert(attr.into(), attr.into());
        }
        let s = Snapshot::default();
        let mut h = Health::default();
        h.upstream.insert("aaa".into(), "1.0-rc1".into());
        let rows = contents(&i, &s, &h, "pkgs/by-name");
        let order: Vec<(String, u32)> = rows
            .iter()
            .map(|(sub, f)| (sub.label(), f.risk()))
            .collect();
        // no maintainer outranks a prerelease repology reports, which counts for nothing
        assert_eq!(order, [("zzz".to_string(), 6), ("aaa".to_string(), 0)]);
        assert!(crate::html::join(rows[0].1.badges(), " ").contains("risk 6"));
    }

    #[test]
    fn a_fix_in_master_shows_until_the_stable_channel_has_it() {
        let a = |code: &str, issue| Advisory {
            code: code.into(),
            cves: vec![],
            title: code.into(),
            issue: Some(issue),
            ranges: vec![],
        };
        let mut h = Health::default();
        h.advisories
            .insert("cups".into(), vec![a("OPEN-1", 1), a("FIXED-2", 2)]);
        let mut s = Snapshot {
            issues: vec![issue(1, "OPEN"), issue(2, "CLOSED")],
            ..Default::default()
        };
        s.issue_at = [(1, 0), (2, 1)].into();
        let stable = Channel {
            key: "stable".into(),
            name: "nixos-26.05".into(),
            rev: "r".into(),
            read_at: None,
            versions: [("cups".to_string(), "2.4.19".to_string())].into(),
            out_paths: Default::default(),
            hydra_sets: Default::default(),
        };
        let ch = Channels { list: vec![stable] };
        let html = |master: &str| {
            advisories_html(
                &h,
                &judged(&h, &s, "cups"),
                &[],
                &closed_advisories(&h, &s, "cups"),
                &ch.backport("cups", master),
                "cups",
                master,
            )
        };
        let ahead = html("2.4.20");
        assert_eq!(ahead.matches("needs backport to nixos-26.05").count(), 1);
        let open = ahead.split("OPEN-1").nth(1).unwrap();
        assert!(
            !open
                .split("</div></div>")
                .next()
                .unwrap()
                .contains("backport")
        );
        assert!(ahead.contains("FIXED-2"));
        let level = html("2.4.19");
        assert!(!level.contains("needs backport"));
        assert!(!level.contains("FIXED-2"));
        assert!(channels_html(&ch, "cups", "2.4.20").contains("master is ahead of nixos-26.05"));
        assert!(lag_label(&ch, "cups", "2.4.19").is_empty());
    }

    /// unbound 1.26.1 in master and in both channels, with the tracker issue
    /// of "< 1.26.1" still open.
    pub(crate) fn unbound(stable: &str) -> (Index, Health, Snapshot, Channels) {
        let mut i = Index {
            rev: "r".into(),
            ..Default::default()
        };
        i.pkgs.insert(
            "unbound".into(),
            Package {
                pname: "unbound".into(),
                version: "1.26.1".into(),
                maintainers: vec!["alice".into()],
                ..Default::default()
            },
        );
        i.by_pname.insert("unbound".into(), "unbound".into());
        let mut h = Health::default();
        h.cves.insert(
            "CVE-2026-26001".into(),
            crate::severity::Cve {
                band: Some(severity::Band::Critical),
                cvss: Some(9.8),
                ..Default::default()
            },
        );
        h.advisories.insert(
            "unbound".into(),
            vec![Advisory {
                code: "NIXPKGS-2026-2615".into(),
                cves: vec!["CVE-2026-26001".into()],
                title: "unbound: security issues < 1.26.1".into(),
                issue: Some(564154),
                ranges: vec![crate::affected::Ranges {
                    cve: Some("CVE-2026-26001".into()),
                    constraints: vec![(
                        "affected".into(),
                        "==13fcb641ed33d1472e4ffdec2846180b15405053".into(),
                    )],
                }],
            }],
        );
        let mut s = Snapshot {
            issues: vec![issue(564154, "OPEN")],
            ..Default::default()
        };
        s.issue_at = [(564154, 0)].into();
        let channel = |key: &str, name: &str, v: &str| Channel {
            key: key.into(),
            name: name.into(),
            rev: format!("rev-{name}"),
            read_at: None,
            versions: [("unbound".to_string(), v.to_string())].into(),
            out_paths: Default::default(),
            hydra_sets: Default::default(),
        };
        let ch = Channels {
            list: vec![
                channel("nixos-unstable", "nixos-unstable", "1.26.1"),
                channel("stable", "nixos-26.05", stable),
            ],
        };
        h.assess(&i, &ch);
        (i, h, s, ch)
    }

    /// Master has the critical fix, but a low severity CVE still affects it.
    pub(crate) fn mixed_advisory(stable: &str) -> (Index, Health, Snapshot, Channels) {
        let (i, mut h, s, ch) = unbound(stable);
        let critical = h.cves.get_mut("CVE-2026-26001").unwrap();
        critical.epss = Some(0.9);
        critical.exploitation = Some("active".into());
        h.cves.insert(
            "CVE-2026-26002".into(),
            severity::Cve {
                band: Some(severity::Band::Low),
                ..Default::default()
            },
        );
        let a = &mut h.advisories.get_mut("unbound").unwrap()[0];
        a.title = "unbound: two flaws".into();
        a.ranges[0].constraints = vec![("affected".into(), "<1.26.1".into())];
        a.cves.push("CVE-2026-26002".into());
        a.ranges.push(crate::affected::Ranges {
            cve: Some("CVE-2026-26002".into()),
            constraints: vec![("affected".into(), "<1.27".into())],
        });
        h.assess(&i, &ch);
        (i, h, s, ch)
    }

    #[test]
    fn a_fixed_cve_cannot_raise_the_risk_of_another_cve_in_the_same_issue() {
        for stable in ["1.26.1", "1.25.0"] {
            let (i, h, s, ch) = mixed_advisory(stable);
            let t = Traits::of(&s, &i, &h, "unbound").unwrap();
            assert_eq!(t.advisories, 1);
            assert_eq!(t.risk, 3);
            assert_eq!(t.band, Some(Some(severity::Band::Low)));
            let html = advisories_html(
                &h,
                &judged(&h, &s, "unbound"),
                &[],
                &[],
                &ch.backport("unbound", "1.26.1"),
                "unbound",
                "1.26.1",
            );
            assert!(html.contains("CVE-2026-26001 (fixed"));
            assert!(html.contains("CVE-2026-26002"));
            assert!(!html.contains("critical") && !html.contains("EPSS"));
            assert!(!html.contains("exploited") && !html.contains("can be closed"));
        }
    }

    #[test]
    fn a_cve_uses_every_range_with_its_id_and_no_others() {
        use crate::affected::Verdict;
        let (i, mut h, _, ch) = mixed_advisory("1.26.1");
        let a = &mut h.advisories.get_mut("unbound").unwrap()[0];
        a.cves.truncate(1);
        a.ranges[1].cve = None;
        h.assess(&i, &ch);
        let assessment = h.assessment("unbound", "NIXPKGS-2026-2615");
        assert_eq!(assessment.verdict, Verdict::Affects);
        assert!(assessment.for_cve("CVE-2026-26001").fixed());

        let a = &mut h.advisories.get_mut("unbound").unwrap()[0];
        a.ranges[1].cve = Some(a.cves[0].clone());
        h.assess(&i, &ch);
        let assessment = h.assessment("unbound", "NIXPKGS-2026-2615");
        assert_eq!(assessment.for_cve("CVE-2026-26001"), &Verdict::Affects);
    }

    #[test]
    fn unknown_and_channel_only_cves_keep_their_own_severity() {
        let (i, mut h, s, ch) = mixed_advisory("1.25.0");
        let risk = |h: &Health| Flags::of(&s, &i, h, &Subject::Pkg("unbound".into())).risk();
        h.advisories.get_mut("unbound").unwrap()[0].ranges[0]
            .constraints
            .clear();
        h.assess(&i, &ch);
        assert_eq!(risk(&h), 70); // critical, exploited and high EPSS
        let a = &mut h.advisories.get_mut("unbound").unwrap()[0];
        a.ranges[0].constraints = vec![("affected".into(), "<1.24".into())];
        a.ranges[1].constraints = vec![("affected".into(), "<1.26".into())];
        h.assess(&i, &ch);
        assert_eq!(risk(&h), 2); // only the low CVE remains on stable
    }

    #[test]
    fn an_advisory_fixed_everywhere_scores_nothing_and_asks_to_close_the_issue() {
        let (i, h, s, ch) = unbound("1.26.1");
        assert_eq!(
            h.verdict("unbound", "NIXPKGS-2026-2615"),
            &Verdict::Fixed {
                fixed_in: Some("1.26.1".into())
            }
        );
        let f = Flags::of(&s, &i, &h, &Subject::Pkg("unbound".into()));
        assert_eq!(f.risk(), 0);
        assert_eq!(f.advisories, 0);
        assert!(!crate::mine::attention(&f));
        let html = advisories_html(
            &h,
            &judged(&h, &s, "unbound"),
            &[],
            &closed_advisories(&h, &s, "unbound"),
            &ch.backport("unbound", "1.26.1"),
            "unbound",
            "1.26.1",
        );
        assert!(html.contains(
            "fixed in 1.26.1</span> · <a href=\"https://github.com/NixOS/nixpkgs/issues/564154\">the tracker issue #564154 can be closed</a>"
        ));
        assert!(!html.contains("color-fg-danger\" href=\"https://tracker"));
        let p = package_stats(&s, &i, &h);
        assert_eq!(p.with_advisories, 0);
        assert_eq!(p.fixed_in_master_only, 0);
        assert_eq!(p.tracker_issues_to_close.len(), 1);
        assert_eq!(p.tracker_issues_to_close[0].issue, 564154);
        assert_eq!(
            p.tracker_issues_to_close[0].fixed_in.as_deref(),
            Some("1.26.1")
        );
    }

    #[test]
    fn an_advisory_fixed_only_in_master_asks_for_a_backport() {
        let (i, h, s, ch) = unbound("1.25.0");
        let f = Flags::of(&s, &i, &h, &Subject::Pkg("unbound".into()));
        assert_eq!(f.risk(), 20);
        assert_eq!(f.advisories, 0);
        let reasons = &f.score.as_ref().unwrap().reasons;
        assert_eq!(
            reasons[0].text,
            "1 advisory fixed in master, still in nixos-26.05"
        );
        let html = advisories_html(
            &h,
            &judged(&h, &s, "unbound"),
            &[],
            &[],
            &ch.backport("unbound", "1.26.1"),
            "unbound",
            "1.26.1",
        );
        assert!(html.contains("needs backport: nixos-26.05 has 1.25.0"));
        let p = package_stats(&s, &i, &h);
        assert_eq!(p.with_advisories, 0);
        assert_eq!(p.fixed_in_master_only, 1);
        assert!(p.tracker_issues_to_close.is_empty());
    }

    #[test]
    fn an_advisory_with_no_readable_range_stays_open() {
        let (i, mut h, s, ch) = unbound("1.26.1");
        let a = &mut h.advisories.get_mut("unbound").unwrap()[0];
        a.title = "unbound: a flaw".into();
        h.assess(&i, &ch);
        let f = Flags::of(&s, &i, &h, &Subject::Pkg("unbound".into()));
        assert_eq!(f.risk(), 40);
        assert_eq!(f.advisories, 1);
        assert_eq!(
            f.score.as_ref().unwrap().reasons[0].text,
            "1 open advisory, range unknown"
        );
        assert_eq!(package_stats(&s, &i, &h).with_advisories, 1);
    }

    #[test]
    fn package_statistics_count_one_package_per_name() {
        let mut i = Index {
            rev: "r".into(),
            ..Default::default()
        };
        for (attr, pname, broken) in [("a", "a", true), ("a_2", "a", false), ("b", "b", false)] {
            i.pkgs.insert(
                attr.into(),
                Package {
                    pname: pname.into(),
                    version: "1.0".into(),
                    maintainers: if attr == "b" {
                        vec!["alice".into()]
                    } else {
                        vec![]
                    },
                    facts: Some(crate::attrs::Facts {
                        broken,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            );
        }
        i.by_pname.insert("a".into(), "a".into());
        i.by_pname.insert("b".into(), "b".into());
        let mut h = Health::default();
        h.upstream.insert("b".into(), "2.0".into());
        h.advisories.insert(
            "a".into(),
            vec![Advisory {
                code: "X".into(),
                cves: vec![],
                title: String::new(),
                issue: None,
                ranges: vec![],
            }],
        );
        let mut bump = crate::ledger::tests::pr(1, "r-ryantm", 0);
        bump.title = "b: 1.0 -> 2.0".into();
        let s = Snapshot {
            pr_data: vec![bump],
            ..Default::default()
        };
        let p = package_stats(&s, &i, &h);
        assert_eq!(p.packages, 2);
        assert_eq!(p.behind_upstream, 1);
        assert_eq!(p.with_advisories, 1);
        assert_eq!(p.advisories_by_band.unscored, 1);
        assert_eq!(p.unmaintained, 1);
        assert_eq!(p.broken, 1);
        assert_eq!(p.with_packaging_gaps, 2);
        assert_eq!(p.open_bumps, 1);
    }

    #[test]
    fn the_package_box_escapes_meta_and_links_only_web_urls() {
        let p = Package {
            pname: "hello".into(),
            meta: Some(Meta {
                long_description: Some("<b>bold</b>\nline two".into()),
                homepage: vec!["javascript:alert(1)".into(), "https://example.org".into()],
                known_vulnerabilities: vec!["CVE-1 <x>".into()],
                position: Some("pkgs/hello/default.nix:7".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let html = package_box(&Index::default(), "abc", &p);
        assert!(html.contains("&lt;b&gt;bold&lt;/b&gt;"));
        assert!(!html.contains("href=\"javascript:"));
        assert!(html.contains("<a href=\"https://example.org\">"));
        assert!(html.contains("CVE-1 &lt;x&gt;"));
        assert!(html.contains("blob/abc/pkgs/hello/default.nix#L7"));
        let old = package_box(&Index::default(), "abc", &Package::default());
        assert!(old.contains("not read yet"));
    }

    #[test]
    fn feed_text_is_valid_xml() {
        assert_eq!(
            xml("a\u{1}b\u{7f} <'&\">\n"),
            "ab &lt;&apos;&amp;&quot;&gt;\n"
        );
    }

    #[test]
    fn a_reopened_issue_or_pull_request_is_not_reported_closed() {
        let mut i = issue(1, "OPEN");
        i.closed_at = Some(crate::ledger::tests::t(1));
        i.mentions = vec!["pkgs/foo/default.nix".into()];
        let mut p = crate::ledger::tests::pr(2, "bob", 0);
        p.closed_at = Some(crate::ledger::tests::t(1));
        p.files = vec!["pkgs/foo/default.nix".into()];
        let mut s = Snapshot {
            issues: vec![i],
            pr_data: vec![p],
            ..Default::default()
        };
        s.issue_at = [(1, 0)].into();
        s.pr_at = [(2, 0)].into();
        let e = events(
            &s,
            &Index::default(),
            &Health::default(),
            &[Subject::Area("pkgs/foo".into())],
            crate::ledger::tests::t(-1),
        );
        let ids: Vec<&str> = e.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["pr-2-pull request opened", "issue-1-issue opened"]);
    }

    #[test]
    fn a_treewide_pull_request_comes_last_on_a_package_page_with_its_mark() {
        let pr = |n: u64| crate::ledger::tests::pr(n, "bob", 0);
        let mut wide = pr(3);
        wide.treewide = crate::links::Treewide::of(340, 0);
        let mut s = Snapshot {
            pr_data: vec![pr(1), pr(2), wide],
            ..Default::default()
        };
        s.pr_at = [(1, 0), (2, 1), (3, 2)].into();
        s.links.prs.insert("pkg:hello".into(), vec![3, 2, 1]);
        s.links.prs.insert("pkg:curl".into(), vec![3]);
        let hello = Subject::Pkg("hello".into());
        let (prs, _) = attached(&s, &Index::default(), &hello);
        let numbers: Vec<u64> = prs.iter().map(|p| p.number).collect();
        assert_eq!(numbers, [2, 1, 3]);
        assert!(pr_row(prs[2]).as_str().contains("treewide · 340 packages"));
        assert!(!pr_row(prs[0]).as_str().contains("treewide"));
        assert_eq!(pr_json(prs[2])["treewide"]["packages"], 340);
        assert!(pr_json(prs[0])["treewide"].is_null());
        let flags = |sub: &Subject| Flags::of(&s, &Index::default(), &Health::default(), sub);
        let f = flags(&hello);
        assert_eq!((f.open_prs, f.open_treewide), (3, 1));
        assert!(crate::mine::attention(&f));
        let f = flags(&Subject::Pkg("curl".into()));
        assert_eq!(f.meta(), "1 open PR");
        assert!(
            !crate::mine::attention(&f),
            "a treewide pull request alone needs no attention"
        );
    }

    #[test]
    fn a_pull_request_too_large_to_link_is_on_no_directory() {
        let mut small = crate::ledger::tests::pr(1, "a", 0);
        small.files = vec!["pkgs/a/b.nix".into()];
        let mut big = crate::ledger::tests::pr(2, "b", 0);
        big.files = vec!["pkgs/a/b.nix".into()];
        big.changed_files = 20_118;
        let d = open_by_dir(&[small.clone(), big.clone()]);
        assert_eq!(d["pkgs/a"], 1);
        let mut s = Snapshot {
            pr_data: vec![small, big],
            ..Default::default()
        };
        s.pr_at = [(1, 0), (2, 1)].into();
        let (prs, _) = attached(&s, &Index::default(), &Subject::Area("pkgs/a".into()));
        assert_eq!(prs.iter().map(|p| p.number).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn open_pull_requests_count_for_every_directory_above_a_file() {
        let mut p = crate::ledger::tests::pr(1, "a", 0);
        p.files = vec!["pkgs/a/b.nix".into(), "pkgs/a/c.nix".into()];
        let d = open_by_dir(&[p]);
        assert_eq!(d["pkgs"], 1);
        assert_eq!(d["pkgs/a"], 1);
    }

    #[test]
    fn a_set_gets_only_new_advisories_and_new_releases() {
        let now = Utc::now();
        let since = now - Duration::days(FEED_DAYS);
        let mut i = Index::default();
        for a in ["fresh", "stale"] {
            i.pkgs.insert(
                a.into(),
                Package {
                    pname: a.into(),
                    ..Default::default()
                },
            );
        }
        let mut s = Snapshot::default();
        for (n, at) in [(1, now - Duration::days(1)), (2, now - Duration::days(60))] {
            s.issue_at.insert(n, s.issues.len());
            s.issues.push(dated_issue(n, at));
        }
        let mut h = Health::default();
        for (attr, n) in [("fresh", 1), ("stale", 2)] {
            h.advisories.insert(
                attr.into(),
                vec![Advisory {
                    code: format!("A-{n}"),
                    cves: vec![],
                    title: String::new(),
                    issue: Some(n),
                    ranges: vec![],
                }],
            );
        }
        h.set_upstream(
            [("stale".to_string(), "9".to_string())].into(),
            now - Duration::days(40),
        );
        h.set_upstream(
            [("stale", "9"), ("fresh", "2")]
                .map(|(a, v)| (a.to_string(), v.to_string()))
                .into(),
            now - Duration::days(2),
        );
        h.set_upstream(h.upstream.clone(), now);
        let attrs = vec!["fresh".to_string(), "stale".to_string()];
        let mut ids: Vec<String> = set_events(&s, &i, &h, &attrs, since)
            .into_iter()
            .map(|e| e.id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec!["advisory-A-1-fresh", "upstream-fresh-2"]);
    }

    #[test]
    fn a_large_set_does_not_flood_the_feed() {
        let now = Utc::now();
        let mut i = Index::default();
        let mut h = Health::default();
        h.set_upstream(
            [("seed".to_string(), "1".to_string())].into(),
            now - Duration::days(3),
        );
        let attrs: Vec<String> = (0..80).map(|n| format!("p{n}")).collect();
        for a in &attrs {
            i.pkgs.insert(
                a.clone(),
                Package {
                    pname: a.clone(),
                    ..Default::default()
                },
            );
        }
        h.set_upstream(attrs.iter().map(|a| (a.clone(), "2".into())).collect(), now);
        let s = Snapshot::default();
        let out = set_events(&s, &i, &h, &attrs, now - Duration::days(FEED_DAYS));
        assert_eq!(out.len(), SET_EVENTS);
    }

    #[test]
    fn build_body_tells_each_answer_apart() {
        let job = "nixpkgs/trunk/a<b>.x86_64-linux";
        let link = "<a href=\"https://hydra.nixos.org/job/nixpkgs/trunk/a&lt;b&gt;.x86_64-linux\">nixpkgs/trunk/a&lt;b&gt;.x86_64-linux</a>";
        for (last, text) in [
            (Last::NotAsked, "not asked yet"),
            (Last::Missing, "no finished build of"),
            (Last::NoAnswer, "Hydra did not answer"),
        ] {
            let row = build_body(job, &last);
            assert!(row.contains(text), "{row}");
            assert!(row.contains(link), "{row}");
            assert!(!row.contains("a<b>"), "{row}");
            assert!(!hydra_value("/part", row, &last).contains("data-part"));
        }
        let later = hydra_value(
            "/part/p/a?jobset=nixpkgs%2Ftrunk",
            build_body(job, &Last::Later),
            &Last::Later,
        );
        assert!(
            later.contains("data-part=\"/part/p/a?jobset=nixpkgs%2Ftrunk\""),
            "{later}"
        );
        assert!(later.contains(link), "{later}");
    }

    fn bot_entry() -> crate::updatebot::Entry {
        crate::updatebot::Entry {
            last: Some(crate::updatebot::Attempt {
                started: Utc::now() - Duration::days(12),
                finished: Some(Utc::now() - Duration::days(12) + Duration::minutes(1)),
                exit_code: Some(1),
            }),
            queued: Some(crate::updatebot::Queued {
                position: 1234,
                fetcher: "repology".into(),
                old: "14.0.0".into(),
                new: "15.0.0".into(),
                url: Some("https://repology.org/project/flameshot/versions".into()),
            }),
        }
    }

    fn bot_data(attr: &str) -> crate::updatebot::Data {
        crate::updatebot::Data {
            read_at: Some(Utc::now()),
            queue_len: 24589,
            attempts: 7 * 2000,
            logged: 1,
            entries: [(attr.to_string(), bot_entry())].into(),
            ..Default::default()
        }
    }

    #[test]
    fn the_update_bot_row_tells_the_attempt_the_queue_and_the_reason() {
        use crate::updatebot::{Outcome, Tail};
        let view = |entry: Option<crate::updatebot::Entry>, tail: Option<Tail>, read: bool| {
            super::package::BotView {
                attr: "a<b>".into(),
                entry,
                read_at: read.then(Utc::now),
                queue_len: 24589,
                next_at: Some(Utc::now() + Duration::hours(15)),
                tail,
            }
        };
        let row = super::package::bot_body(&view(None, None, false));
        assert!(row.contains("no data yet"), "{row}");
        let row = super::package::bot_body(&view(None, None, true));
        assert!(row.contains("no attempt logged"), "{row}");
        assert!(row.contains("not in the queue"), "{row}");
        let row = super::package::bot_body(&view(Some(bot_entry()), Some(Tail::Later), true));
        assert!(row.contains("class=\"color-fg-danger\""), "{row}");
        assert!(row.contains(">failed</a> 12d ago"), "{row}");
        assert!(row.contains("queued <span"), "{row}");
        assert!(
            row.contains(">1,234 of 24,589</span>, next attempt in about 15 hours"),
            "{row}"
        );
        assert!(row.contains("14.0.0 → 15.0.0 from repology"), "{row}");
        assert!(
            row.contains("https://nixpkgs-update-logs.nixos.org/a&lt;b&gt;/"),
            "{row}"
        );
        assert!(!row.contains("a<b>"), "{row}");
        let reason = Tail::Read(Outcome {
            line: "The diff <was> empty.".into(),
            ..Default::default()
        });
        let row = super::package::bot_body(&view(Some(bot_entry()), Some(reason), true));
        assert!(
            row.contains(
                "12d ago: <span class=\"color-fg-muted\">The diff &lt;was&gt; empty.</span>"
            ),
            "{row}"
        );
        let opened = Tail::Read(Outcome {
            pr: Some(582811),
            ..Default::default()
        });
        let row = super::package::bot_body(&view(Some(bot_entry()), Some(opened), true));
        assert!(
            row.contains(": opened <a href=\"/pr/582811\">#582811</a>"),
            "{row}"
        );
        let row = super::package::bot_body(&view(Some(bot_entry()), Some(Tail::Asking), true));
        assert!(row.contains("has not answered yet"), "{row}");
        // a failure with nothing to do is green, not red
        let nothing = Tail::Read(Outcome {
            line: "The diff was empty after rewrites.".into(),
            nothing_to_do: true,
            ..Default::default()
        });
        let row = super::package::bot_body(&view(Some(bot_entry()), Some(nothing), true));
        assert!(
            row.contains("class=\"color-fg-success\" title=\"nixpkgs-update exit code 1; open its log\">no update found</a> 12d ago: "),
            "{row}"
        );
        assert!(!row.contains("color-fg-danger"), "{row}");
        let existing = Tail::Read(Outcome {
            existing: Some(582351),
            ..Default::default()
        });
        let row = super::package::bot_body(&view(Some(bot_entry()), Some(existing), true));
        assert!(
            row.contains(">stepped back</a> 12d ago: <a href=\"/pr/582351\">#582351</a> may already carry this update"),
            "{row}"
        );
    }

    #[tokio::test]
    async fn the_version_row_links_to_repology_and_says_what_it_thinks() {
        let app = crate::sets::tests::app(&["ee", "python3Packages.requests"]);
        {
            let mut index = app.index.write().unwrap();
            index.pkgs.get_mut("ee").unwrap().version = "1.5.2-unstable-2024-06-20".into();
            index
                .hydra_sets
                .insert("python3Packages".into(), "python314Packages".into());
        }
        let mut h = crate::health::Health {
            repology_at: Some(chrono::Utc::now()),
            statuses_at: Some(chrono::Utc::now()),
            ..Default::default()
        };
        h.statuses.insert("ee".into(), "ignored".into());
        *app.health.write().unwrap() = std::sync::Arc::new(h);
        let site = crate::e2e::serve(app.clone()).await;
        let page = site.get("/p/ee", None).await;
        assert_eq!(page.status, StatusCode::OK);
        assert!(
            page.body.contains(
                "a snapshot: repology ignores unstable versions, so it has nothing to compare"
            ),
            "{}",
            page.body
        );
        assert!(
            page.body.contains(
                "href=\"https://repology.org/tools/project-by?repo=nix_unstable&amp;name_type=srcname&amp;name=ee&amp;target_page=project_versions\">repology ↗</a>"
            ),
            "{}",
            page.body
        );
        assert!(
            page.body
                .contains("href=\"https://nixkeeper.com/?pkg=ee\">nixkeeper ↗</a>"),
            "{}",
            page.body
        );
        let api = site.get("/api/v1/packages/ee", None).await;
        let v: Value = serde_json::from_str(&api.body).unwrap();
        assert_eq!(v["repology"]["status"], "ignored");
        assert_eq!(v["nixkeeper_url"], "https://nixkeeper.com/?pkg=ee");
        assert_eq!(v["repology"]["srcname"], "ee");
        let api = site
            .get("/api/v1/packages/python3Packages.requests", None)
            .await;
        let v: Value = serde_json::from_str(&api.body).unwrap();
        assert_eq!(v["repology"]["srcname"], "python314Packages.requests");
        assert_eq!(
            v["nixkeeper_url"],
            "https://nixkeeper.com/?pkg=python314Packages.requests"
        );
        assert_eq!(v["repology"]["status"], Value::Null);
        assert_eq!(v["repology"]["note"], "not on repology");
    }

    #[tokio::test]
    async fn the_package_page_and_the_api_carry_the_update_bot() {
        let app = crate::sets::tests::app(&["flameshot"]);
        *app.updatebot.data.write().unwrap() = std::sync::Arc::new(bot_data("flameshot"));
        let site = crate::e2e::serve(app.clone()).await;
        let page = site.get("/p/flameshot", None).await;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.body.contains("Update bot"), "{}", page.body);
        assert!(
            page.body.contains("data-part=\"/part/bot/flameshot\""),
            "{}",
            page.body
        );
        assert!(page.body.contains("1,234 of 24,589"), "{}", page.body);
        // the reason is in the cache, so no test reaches the log server
        app.updatebot.preset(
            "flameshot",
            bot_entry().last.as_ref().unwrap(),
            crate::updatebot::Tail::Read(crate::updatebot::Outcome {
                line: "The diff was empty after rewrites.".into(),
                ..Default::default()
            }),
        );
        let part = site.get("/part/bot/flameshot", None).await;
        assert_eq!(part.status, StatusCode::OK);
        assert!(part.body.contains(">failed</a>"), "{}", part.body);
        assert!(part.body.contains("The diff was empty"), "{}", part.body);
        assert!(!part.body.contains("data-part"), "{}", part.body);
        assert_eq!(
            site.get("/part/bot/nothing", None).await.status,
            StatusCode::NOT_FOUND
        );
        let api = site.get("/api/v1/packages/flameshot", None).await;
        let v: Value = serde_json::from_str(&api.body).unwrap();
        let u = &v["update_bot"];
        assert_eq!(u["queue"]["position"], 1234);
        assert_eq!(u["queue"]["length"], 24589);
        assert_eq!(u["queue"]["new"], "15.0.0");
        assert!(u["queue"]["next_attempt_at"].is_string(), "{u}");
        assert_eq!(u["last_attempt"]["state"], "failed");
        assert_eq!(u["last_attempt"]["exit_code"], 1);
        assert!(
            u["last_attempt"]["log_url"]
                .as_str()
                .unwrap()
                .starts_with("https://nixpkgs-update-logs.nixos.org/flameshot/")
        );
        assert_eq!(
            u["logs_url"],
            "https://nixpkgs-update-logs.nixos.org/flameshot/"
        );
        assert_eq!(
            u["last_attempt"]["reason"]["line"],
            "The diff was empty after rewrites."
        );
        assert_eq!(u["last_attempt"]["reason_state"], "read");
        assert_eq!(u["last_attempt"]["reason"]["update_script_failed"], false);
        // a failed update script has its own word
        app.updatebot.preset(
            "flameshot",
            bot_entry().last.as_ref().unwrap(),
            crate::updatebot::Tail::Read(crate::updatebot::Outcome {
                line: "The update script for flameshot-13.0.0 failed with exit code 1".into(),
                update_script_failed: true,
                ..Default::default()
            }),
        );
        let part = site.get("/part/bot/flameshot", None).await;
        assert!(
            part.body.contains(">update script failed</a>"),
            "{}",
            part.body
        );
        let api = site.get("/api/v1/packages/flameshot", None).await;
        let v: Value = serde_json::from_str(&api.body).unwrap();
        assert_eq!(
            v["update_bot"]["last_attempt"]["reason"]["update_script_failed"],
            true
        );
    }

    #[test]
    fn the_build_history_shows_the_oldest_first_and_counts_the_builds_that_tell() {
        let past = |id, code| crate::builds::Past {
            id,
            status: crate::health::status_word(code),
            state: crate::builds::State::of(code).map(crate::builds::State::key),
            at: None,
            name: None,
        };
        let b = crate::health::Build {
            id: 4,
            ok: false,
            status: "failed",
            at: None,
            history: vec![past(4, 1), past(3, 4), past(2, 0), past(1, 0)],
        };
        let row = build_body(
            "nixos/release-26.05/nixpkgs.a.x86_64-linux",
            &Last::Build(b.clone()),
        );
        assert!(row.contains("2 of 3 passed"), "{row}");
        let cells: Vec<&str> = row
            .match_indices("build-cell build-")
            .map(|(i, _)| &row[i + 17..i + 20])
            .collect();
        assert_eq!(cells, ["ok\"", "ok\"", "ski", "bad"]);
        let one = crate::health::Build {
            history: vec![past(4, 1)],
            ..b
        };
        assert!(!build_body("j", &Last::Build(one)).contains("build-strip"));
    }
}
