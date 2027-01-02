//! The JSON API, and the one table of what the site, the API and the CLI
//! can do. [`ENDPOINTS`] gives each endpoint with its parameters and its
//! CLI command: `GET /api/v1` and the routes of the JSON answers are made
//! from it, and [`answer`] builds the JSON. [`PAGES`] maps each view of the
//! site to its endpoints. The tests at the bottom fail when a page, a tab or
//! an endpoint is not in them.

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;

use crate::web::{App, Shared};

pub(crate) const LIMIT: usize = 50;
pub(crate) const MAX_LIMIT: usize = 200;
pub(crate) const QUEUES: [&str; 7] = [
    "foryou",
    "unowned",
    "firsttime",
    "discourse",
    "bumps",
    "all",
    "ready",
];
pub(crate) const SECTIONS: [&str; 6] = [
    "ready",
    "yours",
    "maintainer_approved",
    "security",
    "backports",
    "waiting",
];
pub(crate) const MOODS: [&str; 5] = ["all", "mine", "machines", "review", "maintain"];
pub(crate) const FILTERS: [&str; 4] = ["mine", "machines", "maintain", "watch"];
const KINDS: [&str; 6] = ["mine", "pr", "issue", "advisory", "release", "build"];
const ZHF_TABS: [&str; 4] = ["yours", "unowned", "all", "pick"];

#[derive(Clone, Copy)]
pub(crate) enum Type {
    Text,
    Int,
    OneOf(&'static [&'static str]),
}

/// A query parameter, or a path parameter when the path names it.
pub(crate) struct Param {
    pub name: &'static str,
    pub kind: Type,
    pub required: bool,
    pub about: &'static str,
}

const fn opt(name: &'static str, kind: Type, about: &'static str) -> Param {
    Param {
        name,
        kind,
        required: false,
        about,
    }
}

const fn need(name: &'static str, kind: Type, about: &'static str) -> Param {
    Param {
        name,
        kind,
        required: true,
        about,
    }
}

const LIMIT_P: Param = opt(
    "limit",
    Type::Int,
    "rows per page: 50 by default, 200 at most",
);
const CURSOR_P: Param = opt("cursor", Type::Text, "the next_cursor of the page before");

/// What gives a capability, or why nothing does.
pub(crate) enum Cover<T> {
    By(T),
    Without(&'static str),
}
use Cover::{By, Without};

pub(crate) struct Endpoint {
    /// An axum path: `:name` and `*name` are parameters.
    pub path: &'static str,
    pub about: &'static str,
    pub params: &'static [Param],
    /// It answers only for the caller: their session, or their API token.
    pub private: bool,
    /// This module makes its route, and [`answer`] its JSON.
    pub answered: bool,
    /// The CLI command; `get` prints the JSON of any GET endpoint.
    pub cli: Cover<&'static str>,
}

pub(crate) const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        path: "/api/v1/prs",
        about: "Open pull requests in one queue, paged. foryou: what login maintains, owns, changed or tagged; for your own login, also the packages of your machines and what you watch, in the order of the page. unowned: no maintainer. firsttime: first contributions with no review yet, the oldest first. discourse: pull requests posted in the Discourse thread PRs ready for review, the newest ask first, any author; each row has why. bumps: version bumps; with login, only what login maintains. all: every pull request that needs review. ready: ready to merge; section picks a list of the committer view. Every queue but ready takes sort, checks, reviews, conflicts, base and q, as the filter bar of the page. For your own login, foryou, unowned, firsttime and all leave out what you hid, and foryou rows have why. Each row has treewide: null, or the packages and modules that a treewide pull request touches; foryou puts those rows last. Each row has too_large: null, or the changed files of a pull request too large to link to packages and people; its files are empty.",
        params: &[
            opt("queue", Type::OneOf(&QUEUES), "the queue: all by default"),
            opt(
                "section",
                Type::OneOf(&SECTIONS),
                "with queue=ready: ready by default; yours needs your own login and a committer",
            ),
            opt(
                "login",
                Type::Text,
                "whose queue, for foryou and bumps; for foryou, the caller by default",
            ),
            opt(
                "sort",
                Type::OneOf(&crate::review::SORTS),
                "not with ready: the order of the queue by default",
            ),
            opt(
                "checks",
                Type::OneOf(&crate::review::CHECKS),
                "not with ready: keep the pull requests whose checks pass, fail or are pending",
            ),
            opt(
                "reviews",
                Type::OneOf(&crate::review::REVIEWS),
                "not with ready: none keeps those with no review by another person yet",
            ),
            opt(
                "conflicts",
                Type::OneOf(&crate::review::CONFLICTS),
                "not with ready: hide drops those with a conflict",
            ),
            opt(
                "base",
                Type::Text,
                "not with ready: keep one base branch, like master or staging",
            ),
            opt(
                "label",
                Type::Text,
                "not with ready: keep the pull requests with a label that contains this text, in any case, like python; commas for several, all needed",
            ),
            opt(
                "q",
                Type::Text,
                "not with ready: keep the titles with a word that starts with this text; takes the other filters as qualifiers too, as checks:fail reviews:none base:staging label:python sort:oldest, and problems names the words it does not know",
            ),
            LIMIT_P,
            CURSOR_P,
        ],
        private: false,
        answered: true,
        cli: By("prs"),
    },
    Endpoint {
        path: "/api/v1/prs/:number",
        about: "One pull request: its state, its reviews, its place in the queues, the packages and modules it touches, whether it is treewide or too large to link, its files, its discussion, the merge decision, and the branches and channels that hold its merge commit. A pull request older than the synced data comes from the archive; `from` says which.",
        params: &[need("number", Type::Int, "the number of the pull request")],
        private: false,
        answered: true,
        cli: By("pr"),
    },
    Endpoint {
        path: "/api/v1/people/:login",
        about: "The public profile of a GitHub login: facts (committer, teams, first pull request), its open and recent pull requests, the areas it changes, its public flake sets, its review record, and the packages and NixOS modules whose meta.maintainers or meta.teams name it, with their flags. It never ranks people.",
        params: &[need("login", Type::Text, "a GitHub login")],
        private: false,
        answered: true,
        cli: By("record"),
    },
    Endpoint {
        path: "/api/v1/needs",
        about: "Your Needs you list, the most urgent first: advisories on your machines, reviews and reminders on your own pull requests, pull requests to review, packages to update. It also gives the follow-up plan of each of your open pull requests, and the events of your own pull requests in the last 30 days.",
        params: &[opt(
            "mood",
            Type::OneOf(&MOODS),
            "keep the items of one mood: all by default",
        )],
        private: true,
        answered: true,
        cli: By("needs"),
    },
    Endpoint {
        path: "/api/v1/mine",
        about: "Your packages, as the filters of /packages show them: mine (all of them), machines (the packages of your sets), maintain, or watch. The packages of your machines come first, then what you maintain, then what you watch. In each group, what needs attention comes first. Each row has its health flags and why it is in the list.",
        params: &[
            opt("filter", Type::OneOf(&FILTERS), "mine by default"),
            opt(
                "set",
                Type::Text,
                "with filter=machines: the name of one of your sets",
            ),
            opt(
                "output",
                Type::Text,
                "with set: an output label of that set, like web-1; keep the packages of that output",
            ),
            opt(
                "q",
                Type::Text,
                "keep the rows whose name holds this text; takes the qualifiers of /api/v1/search, such as is:outdated -has:pr",
            ),
            LIMIT_P,
            CURSOR_P,
        ],
        private: true,
        answered: true,
        cli: By("mine"),
    },
    Endpoint {
        path: "/api/v1/sets",
        about: "Your named package sets: machine reports and flakes, private and public, with their packages, their source, their expiry and the state of their last scan. A set that you sent with --with-outputs also has its output labels, such as host names, and the outputs that hold each package.",
        params: &[
            opt(
                "set",
                Type::Text,
                "the name of one of your sets, like infra",
            ),
            opt(
                "output",
                Type::Text,
                "with set: an output label of that set, like web-1; keep the packages of that output",
            ),
        ],
        private: true,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/inbox",
        about: "Your inbox: the events of what you watch, of the packages of your sets and of your own pull requests, with the unread count. Reading it marks nothing read.",
        params: &[
            opt("kind", Type::OneOf(&KINDS), "keep the events of one kind"),
            opt(
                "sub",
                Type::Text,
                "keep the events of one subject, like pkg:hello",
            ),
            opt(
                "show",
                Type::OneOf(&crate::notify::SHOWS),
                "all by default; unread leaves out the read events",
            ),
            opt(
                "sort",
                Type::OneOf(&crate::notify::SORTS),
                "newest first by default",
            ),
            LIMIT_P,
            CURSOR_P,
        ],
        private: true,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/progress",
        about: "Your own progress: your reviews this week and this month, your weekly goal, the authors your reviews helped, and your badges. It compares you with nobody.",
        params: &[],
        private: true,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/committers",
        about: "The rows of /committers: everyone with a status about commit access (active committer, committer with no merge in 6 months, not a committer, former committer), with the facts of their whole history: pull requests reviewed, approvals that a committer merged, own pull requests merged, pull requests merged for others, first pull request, what they maintain. Only for the members of the team that grants commit access; 403 for everyone else. No score: the order is the one fact that sort names.",
        params: &[
            opt(
                "status",
                Type::OneOf(&crate::access::STATUSES),
                "keep one status: all by default",
            ),
            opt(
                "sort",
                Type::OneOf(&crate::access::SORTS),
                "the fact that orders the rows: reviews (the last 12 months) by default",
            ),
            opt(
                "min",
                Type::Int,
                "for the people who are not committers: keep those who reviewed at least this many pull requests in the last 12 months, 10 by default",
            ),
            opt("q", Type::Text, "part of a login"),
            LIMIT_P,
            CURSOR_P,
        ],
        private: true,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/search",
        about: "What the search box of the site finds: packages, NixOS modules and areas of the tree with their health flags, maintainers, pull requests whose title has the words, and advisories with that id. `page` is the page the site opens at once, if any. A qualifier in q, as on GitHub and nixkeeper (is:outdated, -has:pr, in:python3Packages, by:login, team:name, sort:az, order:reverse), lists the packages of all of nixpkgs that it keeps, the highest risk first; see /search for the words. results is one page of them, with total and next_cursor; problems names the words the site does not know.",
        params: &[
            need(
                "q",
                Type::Text,
                "an attribute, a package name, nixos/NAME, a module file, a path, @login, #NUMBER, words of a pull request title, a CVE, GHSA or NIXPKGS id, or qualifiers such as is:outdated",
            ),
            opt(
                "limit",
                Type::Int,
                "rows of results per page, 50 by default and 200 at most, and at most this many of each other kind; the search box asks for 5",
            ),
            CURSOR_P,
        ],
        private: false,
        answered: true,
        cli: By("search"),
    },
    Endpoint {
        path: "/api/v1/first",
        about: "Packages for a first contribution: small packages under pkgs/by-name with no maintainer, and a pull request to review or an issue to fix from the last 60 days. The newest task comes first.",
        params: &[LIMIT_P, CURSOR_P],
        private: false,
        answered: true,
        cli: By("first"),
    },
    Endpoint {
        path: "/api/v1/need-help",
        about: "Packages that need help: an open advisory in master, the highest risk first.",
        params: &[LIMIT_P, CURSOR_P],
        private: false,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/advisories",
        about: "Every open advisory in one answer, not paged: each attribute with an open advisory, its master version, and each advisory with its affected ranges, its severity and its verdict. A tool reads it once and judges a system on its own machine.",
        params: &[],
        private: false,
        answered: true,
        cli: By("audit"),
    },
    Endpoint {
        path: "/api/v1/zhf",
        about: "Zero Hydra Failures: the campaign, its Hydra jobsets, the failing builds now and at the start, the burndown, and the failing jobs of one tab, paged. yours: the packages the caller maintains or watches. unowned: packages with no maintainer that fail themselves. all: every failing job. pick: one direct failure at random, a package with no maintainer when there is one, on one system with system.",
        params: &[
            opt("tab", Type::OneOf(&ZHF_TABS), "the tab: all by default"),
            opt(
                "q",
                Type::Text,
                "keep the jobs whose name or maintainer has this",
            ),
            opt(
                "system",
                Type::Text,
                "with tab=pick: a system like x86_64-linux; the pick fails itself there",
            ),
            LIMIT_P,
            CURSOR_P,
        ],
        private: false,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/packages/index",
        about: "The public package list of the current index: pname and version of each attribute, gzip.",
        params: &[],
        private: false,
        answered: false,
        cli: By("export"),
    },
    Endpoint {
        path: "/api/v1/packages/:name",
        about: "One nixpkgs package: version, newest upstream release, last Hydra build, open advisories, maintainers, and its issues and pull requests.",
        params: &[need(
            "name",
            Type::Text,
            "an attribute or a package name, like hello or python3Packages.requests",
        )],
        private: false,
        answered: true,
        cli: By("show"),
    },
    Endpoint {
        path: "/api/v1/modules/*file",
        about: "One NixOS module: its NixOS test on Hydra, maintainers, and its issues and pull requests.",
        params: &[need(
            "file",
            Type::Text,
            "the module file, like nixos/modules/services/web-servers/nginx/default.nix, or nixos/NAME",
        )],
        private: false,
        answered: true,
        cli: By("show"),
    },
    Endpoint {
        path: "/api/v1/areas/*path",
        about: "A path of the nixpkgs tree: the packages and modules under it with their flags, and its issues and pull requests.",
        params: &[need(
            "path",
            Type::Text,
            "a nixpkgs path, like pkgs/development/python-modules",
        )],
        private: false,
        answered: true,
        cli: By("show"),
    },
    Endpoint {
        path: "/api/v1/find/*name",
        about: "Redirects a name to its package, module or area.",
        params: &[need("name", Type::Text, "a package, nixos/NAME or a path")],
        private: false,
        answered: false,
        cli: By("show"),
    },
    Endpoint {
        path: "/api/v1/metrics",
        about: "The state of nixpkgs, month by month: pull request flow, review times and package health. Aggregates only: no figure names a person.",
        params: &[],
        private: false,
        answered: true,
        cli: By("metrics"),
    },
    Endpoint {
        path: "/api/v1/status",
        about: "The counts and the rules of the queues.",
        params: &[],
        private: false,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/sync",
        about: "What the server has read from GitHub and the other sources, and how fresh it is.",
        params: &[],
        private: false,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "/api/v1/events",
        about: "The event log, as Server-Sent Events.",
        params: &[
            opt("type", Type::Text, "keep one event type"),
            opt("number", Type::Int, "keep one issue or pull request"),
            opt("actor", Type::Text, "keep one login"),
            opt("after", Type::Int, "start after this event id"),
        ],
        private: false,
        answered: false,
        cli: Without("a stream: read it with curl -N"),
    },
    Endpoint {
        path: "/api/v1/archive/:owner/:repo/:number",
        about: "One stored issue or pull request of a public repository that the server archives.",
        params: &[
            need(
                "owner",
                Type::Text,
                "the owner of the repository, like NixOS",
            ),
            need("repo", Type::Text, "the repository, like nixpkgs"),
            need(
                "number",
                Type::Int,
                "the number of the issue or pull request",
            ),
        ],
        private: false,
        answered: true,
        cli: By("get"),
    },
    Endpoint {
        path: "POST /api/v1/reports",
        about: "Uploads a strict package report, with an upload token.",
        params: &[],
        private: false,
        answered: false,
        cli: By("submit"),
    },
    Endpoint {
        path: "POST /api/v1/login",
        about: "Starts a `maintainer-mode login`: a device code and a user code.",
        params: &[],
        private: false,
        answered: false,
        cli: By("login"),
    },
    Endpoint {
        path: "POST /api/v1/login/poll",
        about: "The upload token, once the person confirms the code on /login/cli.",
        params: &[],
        private: false,
        answered: false,
        cli: By("login"),
    },
];

/// Each view of the site: a route, with a tab, a filter or a section. A
/// target is an endpoint path with sample parameters; `<x>` is a value.
pub(crate) const PAGES: &[(&str, Cover<&[&str]>)] = &[
    (
        "/",
        By(&[
            "/api/v1/needs",
            "/api/v1/inbox",
            "/api/v1/mine?filter=mine",
            "/api/v1/people/:login",
            "/api/v1/first",
            "/api/v1/need-help",
            "/api/v1/prs?queue=unowned",
            "/api/v1/prs?queue=ready",
        ]),
    ),
    ("/?mood=all", By(&["/api/v1/needs?mood=all"])),
    ("/?mood=mine", By(&["/api/v1/needs?mood=mine"])),
    ("/?mood=machines", By(&["/api/v1/needs?mood=machines"])),
    ("/?mood=review", By(&["/api/v1/needs?mood=review"])),
    ("/?mood=maintain", By(&["/api/v1/needs?mood=maintain"])),
    ("/#first", By(&["/api/v1/first"])),
    ("/review", By(&["/api/v1/prs"])),
    ("/review?tab=foryou", By(&["/api/v1/prs?queue=foryou"])),
    ("/review?tab=unowned", By(&["/api/v1/prs?queue=unowned"])),
    (
        "/review?tab=firsttime",
        By(&["/api/v1/prs?queue=firsttime"]),
    ),
    (
        "/review?tab=discourse",
        By(&["/api/v1/prs?queue=discourse"]),
    ),
    ("/review?tab=bumps", By(&["/api/v1/prs?queue=bumps"])),
    (
        "/review?tab=bumps&filter=mine",
        By(&["/api/v1/prs?queue=bumps&login=<login>"]),
    ),
    (
        "/review?tab=bumps&sort=newest&checks=fail",
        By(&["/api/v1/prs?queue=bumps&sort=newest&checks=fail"]),
    ),
    ("/review?tab=all", By(&["/api/v1/prs?queue=all"])),
    (
        "/review?tab=all&sort=newest&checks=fail",
        By(&["/api/v1/prs?queue=all&sort=newest&checks=fail"]),
    ),
    (
        "/review?tab=foryou&hidden=1",
        Without("the API leaves out what you hid and gives its count as hidden"),
    ),
    ("/review?tab=ready", By(&["/api/v1/prs?queue=ready"])),
    (
        "/review?tab=ready&section=ready",
        By(&["/api/v1/prs?queue=ready&section=ready"]),
    ),
    (
        "/review?tab=ready&section=yours",
        By(&["/api/v1/prs?queue=ready&section=yours"]),
    ),
    (
        "/review?tab=ready&section=maintainer_approved",
        By(&["/api/v1/prs?queue=ready&section=maintainer_approved"]),
    ),
    (
        "/review?tab=ready&section=security",
        By(&["/api/v1/prs?queue=ready&section=security"]),
    ),
    (
        "/review?tab=ready&section=backports",
        By(&["/api/v1/prs?queue=ready&section=backports"]),
    ),
    (
        "/review?tab=ready&section=waiting",
        By(&["/api/v1/prs?queue=ready&section=waiting"]),
    ),
    ("/state", By(&["/api/v1/metrics"])),
    ("/state?range=2y", By(&["/api/v1/metrics"])),
    ("/state?range=all", By(&["/api/v1/metrics"])),
    ("/state?tab=rules", By(&["/api/v1/status"])),
    (
        "/state?tab=docs",
        Without("the docs are the Markdown files in docs/ of the repository"),
    ),
    ("/state?tab=status", By(&["/api/v1/sync"])),
    ("/zhf", By(&["/api/v1/zhf"])),
    ("/zhf?tab=yours", By(&["/api/v1/zhf?tab=yours"])),
    ("/zhf?tab=unowned", By(&["/api/v1/zhf?tab=unowned"])),
    ("/zhf?tab=all", By(&["/api/v1/zhf?tab=all"])),
    ("/zhf?tab=pick", By(&["/api/v1/zhf?tab=pick"])),
    (
        "/zhf?tab=pick&system=",
        By(&["/api/v1/zhf?tab=pick&system=<system>"]),
    ),
    ("/packages", By(&["/api/v1/search", "/api/v1/mine"])),
    ("/packages?q=", By(&["/api/v1/search?q=<name>"])),
    ("/search", By(&["/api/v1/search"])),
    ("/search?q=", By(&["/api/v1/search?q=<words>"])),
    ("/packages?filter=mine", By(&["/api/v1/mine?filter=mine"])),
    (
        "/packages?filter=machines",
        By(&["/api/v1/mine?filter=machines", "/api/v1/sets"]),
    ),
    (
        "/packages?filter=machines&set=",
        By(&[
            "/api/v1/mine?filter=machines&set=<name>",
            "/api/v1/sets?set=<name>",
        ]),
    ),
    (
        "/packages?filter=machines&set=&output=",
        By(&[
            "/api/v1/mine?filter=machines&set=<name>&output=<label>",
            "/api/v1/sets?set=<name>&output=<label>",
        ]),
    ),
    (
        "/packages?filter=maintain",
        By(&["/api/v1/mine?filter=maintain"]),
    ),
    ("/packages?filter=watch", By(&["/api/v1/mine?filter=watch"])),
    ("/packages?filter=all", By(&["/api/v1/search"])),
    ("/p/:attr", By(&["/api/v1/packages/:name"])),
    ("/m/*file", By(&["/api/v1/modules/*file"])),
    ("/part/p/:attr", By(&["/api/v1/packages/:name"])),
    ("/part/bot/:attr", By(&["/api/v1/packages/:name"])),
    ("/part/m/*file", By(&["/api/v1/modules/*file"])),
    ("/a/*path", By(&["/api/v1/areas/*path"])),
    ("/u/:login", By(&["/api/v1/people/:login"])),
    ("/u/:login?tab=reviews", By(&["/api/v1/people/:login"])),
    ("/u/:login?tab=maintains", By(&["/api/v1/people/:login"])),
    ("/u/:login?tab=flakes", By(&["/api/v1/people/:login"])),
    ("/pr/:number", By(&["/api/v1/prs/:number", "/api/v1/needs"])),
    (
        "/inbox",
        By(&["/api/v1/inbox", "/api/v1/inbox?show=unread&sort=oldest"]),
    ),
    ("/inbox?sub=", By(&["/api/v1/inbox?sub=<key>"])),
    ("/inbox?kind=mine", By(&["/api/v1/inbox?kind=mine"])),
    ("/inbox?kind=pr", By(&["/api/v1/inbox?kind=pr"])),
    ("/inbox?kind=issue", By(&["/api/v1/inbox?kind=issue"])),
    ("/inbox?kind=advisory", By(&["/api/v1/inbox?kind=advisory"])),
    ("/inbox?kind=release", By(&["/api/v1/inbox?kind=release"])),
    ("/inbox?kind=build", By(&["/api/v1/inbox?kind=build"])),
    ("/me/progress", By(&["/api/v1/progress"])),
    ("/committers", By(&["/api/v1/committers"])),
    (
        "/committers?status=all",
        By(&["/api/v1/committers?status=all"]),
    ),
    (
        "/committers?status=active",
        By(&["/api/v1/committers?status=active"]),
    ),
    (
        "/committers?status=inactive",
        By(&["/api/v1/committers?status=inactive"]),
    ),
    (
        "/committers?status=candidate",
        By(&["/api/v1/committers?status=candidate"]),
    ),
    (
        "/committers?status=former",
        By(&["/api/v1/committers?status=former"]),
    ),
    (
        "/committers?sort=reviews",
        By(&["/api/v1/committers?sort=reviews"]),
    ),
    (
        "/committers?sort=reviews_all",
        By(&["/api/v1/committers?sort=reviews_all"]),
    ),
    (
        "/committers?sort=approved",
        By(&["/api/v1/committers?sort=approved"]),
    ),
    (
        "/committers?sort=merged",
        By(&["/api/v1/committers?sort=merged"]),
    ),
    (
        "/committers?sort=merges",
        By(&["/api/v1/committers?sort=merges"]),
    ),
    (
        "/committers?sort=last_merge",
        By(&["/api/v1/committers?sort=last_merge"]),
    ),
    (
        "/committers?sort=first",
        By(&["/api/v1/committers?sort=first"]),
    ),
    (
        "/committers?sort=maintains",
        By(&["/api/v1/committers?sort=maintains"]),
    ),
    ("/committers?min=1", By(&["/api/v1/committers?min=1"])),
    ("/committers?min=10", By(&["/api/v1/committers?min=10"])),
    ("/committers?min=25", By(&["/api/v1/committers?min=25"])),
    ("/committers?min=50", By(&["/api/v1/committers?min=50"])),
    (
        "/me/settings",
        By(&["/api/v1/sets", "/api/v1/progress", "/api/v1/needs"]),
    ),
    (
        "/me/settings#notifications",
        Without("the kinds that the unread count includes: a setting that only the page changes"),
    ),
    ("/me/settings#followup", By(&["/api/v1/needs"])),
    (
        "/me/settings#feed",
        Without("the secret address of your Atom feed; /api/v1/inbox gives its events"),
    ),
    ("/me/settings#upload", By(&["/api/v1/sets"])),
    (
        "/me/settings#api",
        Without("the API token: the server shows it once and keeps only its hash"),
    ),
    (
        "/me/settings#tags",
        Without("a setting; /api/v1/prs?queue=foryou with your own login uses it"),
    ),
    ("/me/settings#goal", By(&["/api/v1/progress"])),
    ("/me/settings#start", Without("the steps of Get started")),
    (
        "/me/settings#github",
        Without("fixed text: what the server does with the GitHub token of a session"),
    ),
    (
        "/login/cli",
        Without("confirms the code of `maintainer-mode login`; it makes an upload token"),
    ),
];

/// The index shows `<name>` for a path parameter.
fn display(path: &str) -> String {
    path.split('/')
        .map(
            |s| match s.strip_prefix(':').or_else(|| s.strip_prefix('*')) {
                Some(n) => format!("<{n}>"),
                None => s.to_string(),
            },
        )
        .collect::<Vec<_>>()
        .join("/")
}

fn param_json(p: &Param) -> Value {
    let mut v = json!({ "name": p.name, "required": p.required, "description": p.about });
    match p.kind {
        Type::Text => v["type"] = json!("string"),
        Type::Int => v["type"] = json!("integer"),
        Type::OneOf(values) => {
            v["type"] = json!("string");
            v["values"] = json!(values);
        }
    }
    v
}

async fn index() -> Json<Value> {
    let endpoints: Vec<Value> = ENDPOINTS
        .iter()
        .map(|e| {
            json!({
                "path": display(e.path),
                "description": e.about,
                "parameters": e.params.iter().map(param_json).collect::<Vec<_>>(),
                "private": e.private,
                "cli": match e.cli { By(c) => Some(format!("maintainer-mode {c}")), Without(_) => None },
            })
        })
        .collect();
    let pages: Vec<Value> = PAGES
        .iter()
        .map(|(page, cover)| match cover {
            By(list) => {
                json!({ "page": page, "api": list.iter().map(|t| display(t)).collect::<Vec<_>>() })
            }
            Without(why) => json!({ "page": page, "api": [], "why": why }),
        })
        .collect();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "paging": format!(
            "lists return at most limit items (default {LIMIT}, at most {MAX_LIMIT}); pass next_cursor as cursor for the next page"
        ),
        "private": "a private endpoint answers only for you: send your session cookie, or Authorization: Bearer <your API token>",
        "cors": "a page of another site can read every GET endpoint that is not private",
        "endpoints": endpoints,
        "pages": pages,
    }))
}

/// Paths that answer only for the caller, for `Cache-Control`.
pub(crate) fn is_private(path: &str) -> bool {
    ENDPOINTS.iter().any(|e| e.private && e.path == path)
}

/// What a page of another site can read: the public `GET` endpoints.
fn open(method: &Method, path: &str) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        && (path == "/api/v1" || path.starts_with("/api/v1/"))
        && !is_private(path)
        && !path.starts_with("/api/v1/login")
        && path != "/api/v1/reports"
}

/// CORS for the public endpoints: any origin reads them, and a preflight
/// gets its answer here, because the router has no `OPTIONS` route. No
/// answer allows credentials, so a browser gives no other site an answer
/// that a cookie made, and `Authorization` is not an allowed header.
pub(crate) async fn cors(req: Request, next: Next) -> Response {
    if !open(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    let any = HeaderValue::from_static("*");
    if req.method() == Method::OPTIONS
        && req
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
    {
        return (
            StatusCode::NO_CONTENT,
            [
                (header::ACCESS_CONTROL_ALLOW_ORIGIN, any),
                (
                    header::ACCESS_CONTROL_ALLOW_METHODS,
                    HeaderValue::from_static("GET, HEAD"),
                ),
                (
                    header::ACCESS_CONTROL_ALLOW_HEADERS,
                    HeaderValue::from_static("If-None-Match"),
                ),
                (
                    header::ACCESS_CONTROL_MAX_AGE,
                    HeaderValue::from_static("86400"),
                ),
            ],
        )
            .into_response();
    }
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, any);
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("ETag"),
    );
    res
}

/// The parameters of every endpoint, by name: the query and the path of a
/// request.
#[derive(Debug, Default, Deserialize, Serialize)]
pub(crate) struct Args {
    pub queue: Option<String>,
    pub sort: Option<String>,
    pub checks: Option<String>,
    pub reviews: Option<String>,
    pub conflicts: Option<String>,
    pub base: Option<String>,
    pub label: Option<String>,
    pub section: Option<String>,
    pub login: Option<String>,
    pub mood: Option<String>,
    pub filter: Option<String>,
    pub set: Option<String>,
    pub output: Option<String>,
    pub q: Option<String>,
    pub kind: Option<String>,
    pub sub: Option<String>,
    pub show: Option<String>,
    pub name: Option<String>,
    pub file: Option<String>,
    pub path: Option<String>,
    pub owner: Option<String>,
    pub repo: Option<String>,
    pub number: Option<u64>,
    pub status: Option<String>,
    pub min: Option<usize>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub tab: Option<String>,
    pub system: Option<String>,
}

impl Args {
    fn text(o: &Option<String>) -> Option<&str> {
        o.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }
}

/// The required parameters and the values of each `OneOf`, from the table.
fn check(e: &Endpoint, a: &Args) -> Result<(), String> {
    let v = serde_json::to_value(a).map_err(|e| e.to_string())?;
    for p in e.params {
        let given = &v[p.name];
        let given = match given {
            Value::String(s) if s.trim().is_empty() => &Value::Null,
            g => g,
        };
        if given.is_null() {
            if p.required {
                return Err(format!("{} is missing", p.name));
            }
            continue;
        }
        if let (Type::OneOf(values), Some(s)) = (p.kind, given.as_str()) {
            if !values.contains(&s) {
                return Err(format!(
                    "no {} {s}; use one of {}",
                    p.name,
                    values.join(", ")
                ));
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) enum Fail {
    Bad(String),
    Missing(String),
    /// A pull request that is not in the synced data: its GitHub URL helps.
    Unsynced(u64),
    SignIn,
    /// Signed in, but not one of the people the endpoint is for.
    Forbidden(String),
    Failed(String),
}

impl Fail {
    pub(crate) fn text(self) -> String {
        match self {
            Fail::Bad(m) | Fail::Missing(m) | Fail::Forbidden(m) | Fail::Failed(m) => m,
            Fail::Unsynced(n) => crate::prpage::not_in_data(n),
            Fail::SignIn => "sign in first, or send your API token".into(),
        }
    }

    fn json(self) -> Value {
        match self {
            Fail::Unsynced(n) => {
                json!({ "error": Fail::Unsynced(n).text(), "url": crate::prpage::github_url(n) })
            }
            f => json!({ "error": f.text() }),
        }
    }

    fn code(&self) -> StatusCode {
        match self {
            Fail::Bad(_) => StatusCode::BAD_REQUEST,
            Fail::Missing(_) | Fail::Unsynced(_) => StatusCode::NOT_FOUND,
            Fail::SignIn => StatusCode::UNAUTHORIZED,
            Fail::Forbidden(_) => StatusCode::FORBIDDEN,
            Fail::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

pub(crate) struct Answer {
    pub value: Value,
    /// The caller's private data shaped it.
    pub private: bool,
}

/// The one builder of the JSON of each endpoint that this module answers.
/// `caller` is the session or the API token.
pub(crate) async fn answer(
    app: &App,
    e: &Endpoint,
    a: &Args,
    caller: Option<&str>,
) -> Result<Answer, Fail> {
    check(e, a).map_err(Fail::Bad)?;
    let me = match (e.private, caller) {
        (true, None) => return Err(Fail::SignIn),
        (_, c) => c.unwrap_or_default(),
    };
    let text = |o: &Option<String>| Args::text(o).unwrap_or_default().to_string();
    let paged = |items: &[Value]| page(items, a.limit, a.cursor.as_deref()).map_err(Fail::Bad);
    let mut private = e.private;
    let value = match e.path {
        "/api/v1/prs" => {
            let p = prs_value(app, a, caller).map_err(Fail::Bad)?;
            private = p.private;
            p.value
        }
        "/api/v1/prs/:number" => {
            let n = a.number.unwrap_or_default();
            crate::prpage::pr_value(app, n)
                .await
                .ok_or(Fail::Unsynced(n))?
        }
        "/api/v1/people/:login" => person_value(app, &text(&a.login)),
        "/api/v1/needs" => {
            let mood = crate::needs::Mood::parse(a.mood.as_deref()).unwrap_or_default();
            crate::needs::value(app, me, mood)
        }
        "/api/v1/mine" => {
            let f =
                crate::mine::Filter::parse(Some(Args::text(&a.filter).unwrap_or("mine")), false);
            crate::mine::value(
                app,
                me,
                f,
                &text(&a.q),
                crate::mine::Pick {
                    set: Args::text(&a.set),
                    output: Args::text(&a.output),
                },
                a.limit,
                a.cursor.as_deref(),
            )
            .map_err(Fail::Bad)?
        }
        "/api/v1/sets" => {
            crate::sets::sets_value(app, me, Args::text(&a.set), Args::text(&a.output))
                .map_err(Fail::Missing)?
        }
        "/api/v1/inbox" => crate::notify::inbox_value(
            app,
            me,
            Args::text(&a.kind),
            Args::text(&a.sub),
            crate::notify::View::of(Args::text(&a.show), Args::text(&a.sort)),
            a.limit,
            a.cursor.as_deref(),
        )
        .map_err(Fail::Bad)?,
        "/api/v1/progress" => {
            json!({ "login": me, "progress": crate::progress::of(app, me) })
        }
        "/api/v1/committers" => {
            if !app.snap().committers.delegates(me) {
                return Err(Fail::Forbidden(crate::access::forbidden_text(app)));
            }
            let o = crate::access::Opts {
                status: a.status.clone(),
                sort: a.sort.clone(),
                min: a.min,
                q: a.q.clone(),
                after: None,
            };
            crate::access::value(app, &o, a.limit, a.cursor.as_deref(), chrono::Utc::now())
                .map_err(Fail::Bad)?
        }
        "/api/v1/search" => crate::search::value(app, &text(&a.q), a.limit, a.cursor.as_deref())
            .map_err(Fail::Bad)?,
        "/api/v1/first" => paged(&crate::first::rows(app))?,
        "/api/v1/need-help" => paged(&need_help(app))?,
        "/api/v1/advisories" => crate::advisories::value(app),
        "/api/v1/zhf" => {
            let tab = Args::text(&a.tab).unwrap_or("all");
            if tab == "yours" && caller.is_none() {
                return Err(Fail::SignIn);
            }
            private = tab == "yours";
            crate::zhf::value(
                app,
                tab,
                caller,
                &text(&a.q),
                a.limit,
                a.cursor.as_deref(),
                Args::text(&a.system),
            )
            .map_err(Fail::Bad)?
        }
        "/api/v1/packages/:name" => {
            let n = text(&a.name);
            crate::catalog::package::value(app, &n)
                .await
                .ok_or_else(|| Fail::Missing(format!("{n} is not in the nixpkgs index")))?
        }
        "/api/v1/modules/*file" => {
            let f = text(&a.file);
            crate::catalog::module::value(app, &f)
                .await
                .ok_or_else(|| Fail::Missing(format!("{f} is not a NixOS module in the index")))?
        }
        "/api/v1/areas/*path" => {
            let p = text(&a.path);
            crate::catalog::area::value(app, &p)
                .ok_or_else(|| Fail::Bad(format!("{p} is not a nixpkgs path")))?
        }
        "/api/v1/metrics" => crate::web::metrics_value(app),
        "/api/v1/status" => crate::web::status_value(app),
        "/api/v1/sync" => crate::status::state(app),
        "/api/v1/archive/:owner/:repo/:number" => {
            let json = crate::archive::item_json(
                app,
                &text(&a.owner),
                &text(&a.repo),
                a.number.unwrap_or_default(),
            )
            .map_err(|(code, m)| match code {
                StatusCode::NOT_FOUND => Fail::Missing(m.into()),
                _ => Fail::Failed(m.into()),
            })?;
            serde_json::from_str(&json).map_err(|e| Fail::Failed(e.to_string()))?
        }
        p => return Err(Fail::Failed(format!("no builder for {p}"))),
    };
    Ok(Answer { value, private })
}

/// The endpoints that this module makes the routes of. The
/// others have their own handler next to the page they serve.
pub(crate) fn served() -> impl Iterator<Item = &'static Endpoint> {
    ENDPOINTS.iter().filter(|e| e.answered)
}

pub fn routes() -> Router<Shared> {
    let mut r = Router::new()
        .route("/api/v1", get(index))
        .route("/api/v1/", get(index));
    for e in served() {
        r = r.route(
            e.path,
            get(
                move |State(app): State<Shared>,
                      headers: HeaderMap,
                      path: Option<Path<HashMap<String, String>>>,
                      Query(query): Query<Value>| async move {
                    reply(
                        &app,
                        &headers,
                        e,
                        path.map(|p| p.0).unwrap_or_default(),
                        query,
                    )
                    .await
                },
            ),
        );
    }
    r
}

pub(crate) async fn reply(
    app: &App,
    headers: &HeaderMap,
    e: &Endpoint,
    path: HashMap<String, String>,
    mut query: Value,
) -> Response {
    let fail = |f: Fail| {
        let code = f.code();
        (code, Json(f.json())).into_response()
    };
    for (k, v) in path {
        let int = e
            .params
            .iter()
            .any(|p| p.name == k && matches!(p.kind, Type::Int));
        query[&k] = match v.parse::<u64>() {
            Ok(n) if int => json!(n),
            Err(_) if int => return fail(Fail::Bad(format!("{k} is not a number"))),
            _ => json!(v),
        };
    }
    for p in e.params.iter().filter(|p| matches!(p.kind, Type::Int)) {
        if let Some(s) = query[p.name].as_str().map(str::to_string) {
            match s.trim().parse::<u64>() {
                Ok(n) => query[p.name] = json!(n),
                Err(_) => return fail(Fail::Bad(format!("{} is not a number", p.name))),
            }
        }
    }
    let a: Args = match serde_json::from_value(query) {
        Ok(a) => a,
        Err(err) => return fail(Fail::Bad(err.to_string())),
    };
    let caller = app.caller(headers);
    match answer(app, e, &a, caller.as_deref()).await {
        Ok(Answer { value, private }) => {
            let cache = if private {
                "private, no-store"
            } else {
                "no-cache"
            };
            ([(header::CACHE_CONTROL, cache)], Json(value)).into_response()
        }
        Err(f) => fail(f),
    }
}

/// `cursor` is the offset of the first item. It is opaque to clients.
pub(crate) fn page<T: Serialize>(
    items: &[T],
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<Value, String> {
    let (range, next) = window(items.len(), limit, cursor)?;
    Ok(json!({
        "total": items.len(),
        "items": items.get(range).unwrap_or(&[]),
        "next_cursor": next,
    }))
}

/// The rows of one page of a list of `len` rows, and the cursor of the
/// next page, for a caller that builds the rows of the page only.
pub(crate) fn window(
    len: usize,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<(std::ops::Range<usize>, Option<String>), String> {
    let start = match cursor.map(str::trim).filter(|c| !c.is_empty()) {
        None => 0,
        Some(c) => c.parse::<usize>().map_err(|_| format!("bad cursor {c}"))?,
    };
    let limit = limit.unwrap_or(LIMIT).clamp(1, MAX_LIMIT);
    let start = start.min(len);
    let end = start.saturating_add(limit).min(len);
    Ok((start..end, (end < len).then(|| end.to_string())))
}

struct Prs {
    pub value: Value,
    /// The caller's subscriptions shaped the answer.
    pub private: bool,
}

fn need_help(app: &App) -> Vec<Value> {
    let s = app.snap();
    let h = app.health.read().unwrap().clone();
    let index = app.index.read().unwrap();
    crate::first::need_help(&s, &index, &h)
        .iter()
        .map(|(sub, f)| json!(crate::catalog::SubjectRow::new(sub, f)))
        .collect()
}

/// `caller` is the session or the API token. Subscriptions, tags and
/// machines are private, so they count only when `login` is the caller.
fn prs_value(app: &App, q: &Args, caller: Option<&str>) -> Result<Prs, String> {
    let queue = Args::text(&q.queue).unwrap_or("all");
    if !QUEUES.contains(&queue) {
        return Err(format!(
            "no queue {queue}; use one of {}",
            QUEUES.join(", ")
        ));
    }
    let yours = queue == "ready" && Args::text(&q.section) == Some("yours");
    let login = Args::text(&q.login).or(caller.filter(|_| queue == "foryou" || yours));
    let own = login.is_some() && login == caller;
    let s = app.snap();
    let mut opts = crate::review::Opts {
        sort: q.sort.clone(),
        checks: q.checks.clone(),
        reviews: q.reviews.clone(),
        conflicts: q.conflicts.clone(),
        base: q.base.clone(),
        label: q.label.clone(),
        q: q.q.clone(),
    };
    let problems = opts.read_words();
    let mut out;
    let mut private = false;
    match queue {
        "ready" => {
            let section = Args::text(&q.section).unwrap_or("ready");
            let b = &s.board;
            out = match section {
                "ready" => page(&s.queues.merge, q.limit, q.cursor.as_deref()),
                "yours" => {
                    let Some(l) = login.filter(|_| own) else {
                        return Err("section=yours needs your own login".into());
                    };
                    if !s.committers.is(l) {
                        return Err(format!("{l} is not a committer"));
                    }
                    private = true;
                    let rows: Vec<Value> = crate::committer::yours_list(app, &s, l)
                        .into_iter()
                        .map(|(e, why)| {
                            let mut v = json!(e);
                            v["why"] = json!(why);
                            v
                        })
                        .collect();
                    page(&rows, q.limit, q.cursor.as_deref())
                }
                "maintainer_approved" => page(&b.maintainer_approved, q.limit, q.cursor.as_deref()),
                "security" => page(&b.security, q.limit, q.cursor.as_deref()),
                "backports" => page(&b.backports, q.limit, q.cursor.as_deref()),
                "waiting" => page(&b.waiting, q.limit, q.cursor.as_deref()),
                _ => {
                    return Err(format!(
                        "no section {section}; use one of {}",
                        SECTIONS.join(", ")
                    ));
                }
            }?;
            out["section"] = json!(section);
        }
        "bumps" => {
            let h = app.health.read().unwrap().clone();
            let index = app.index.read().unwrap();
            let mut rows = crate::bumps::open(&s, &index, &h);
            if let Some(l) = login {
                rows = crate::bumps::mine(app, &index, l, own, rows);
                private = own;
            }
            let rows = opts.apply(rows);
            let items: Vec<Value> = rows.iter().map(crate::bumps::row_json).collect();
            out = page(&items, q.limit, q.cursor.as_deref())?;
            out["median_age_days"] =
                json!(crate::bumps::median_age_days(&rows, chrono::Utc::now()));
            out["login"] = json!(login);
        }
        _ => {
            if queue == "foryou" && login.is_none() {
                return Err("queue=foryou needs login, a session or an API token".into());
            }
            if queue == "discourse" && !app.discourse.on() {
                return Err(format!(
                    "this server does not read the Discourse thread: {} is empty",
                    crate::discourse::VAR
                ));
            }
            private = own;
            let src = crate::review::source(app, &s, login, own, queue);
            let hidden = match login {
                Some(l) if own => app.store.hidden_prs(l).unwrap_or_default(),
                _ => Default::default(),
            };
            let list = crate::review::ReviewList::new(&src, &hidden, false, &opts);
            out = page(&list.rows, q.limit, q.cursor.as_deref())?;
            out["login"] = json!(login);
            if own {
                out["hidden"] = json!(list.hidden);
            }
        }
    }
    out["queue"] = json!(queue);
    if !problems.is_empty() {
        out["problems"] = json!(problems);
    }
    Ok(Prs {
        value: out,
        private,
    })
}

/// Public data only: the same answer for every caller.
pub(crate) fn person_value(app: &App, login: &str) -> Value {
    let s = app.snap();
    let person = s
        .ledger
        .people
        .get(login)
        .cloned()
        .unwrap_or(crate::ledger::Person {
            login: login.to_string(),
            ..Default::default()
        });
    let credits: Vec<_> = s.ledger.credits_of(login).cloned().collect();
    let dossier = crate::dossier::build(&s.pr_data, login);
    let area = s.areas.get(login).map(crate::area::Area::public);
    drop(s);
    let mut maintains = crate::catalog::maintains::value(app, login);
    if let Some(m) = maintains.as_object_mut() {
        m.remove("login");
    }
    let profile = crate::profile::profile_value(app, login);
    json!({
        "login": login,
        "facts": profile["facts"],
        "open_prs": profile["open_prs"],
        "recent_prs": profile["recent_prs"],
        "areas": profile["areas"],
        "flakes": profile["flakes"],
        "person": person,
        "dossier": dossier,
        "credits": credits,
        "area": area,
        "maintains": maintains,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[tokio::test]
    async fn another_site_reads_the_public_endpoints_only() {
        let site = crate::e2e::serve(crate::sets::tests::app(&["hello"])).await;
        let send = |method: reqwest::Method, path: &str, preflight: bool| {
            let mut rb = site
                .client
                .request(method, format!("{}{path}", site.base))
                .header("origin", "https://example.com");
            if preflight {
                rb = rb.header("access-control-request-method", "GET");
            }
            async move { rb.send().await.unwrap() }
        };
        let get = |r: &reqwest::Response, name: &str| {
            r.headers()
                .get(name)
                .map(|v| v.to_str().unwrap().to_string())
        };
        const ORIGIN: &str = "access-control-allow-origin";

        for path in ["/api/v1", "/api/v1/status", "/api/v1/packages/index"] {
            let r = send(reqwest::Method::GET, path, false).await;
            assert_eq!(get(&r, ORIGIN).as_deref(), Some("*"), "{path}");
            assert_eq!(
                get(&r, "access-control-expose-headers").as_deref(),
                Some("ETag")
            );
            assert_eq!(get(&r, "access-control-allow-credentials"), None);
        }

        let r = send(reqwest::Method::OPTIONS, "/api/v1/status", true).await;
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        assert_eq!(get(&r, ORIGIN).as_deref(), Some("*"));
        assert_eq!(
            get(&r, "access-control-allow-methods").as_deref(),
            Some("GET, HEAD")
        );
        assert_eq!(
            get(&r, "access-control-allow-headers").as_deref(),
            Some("If-None-Match")
        );
        assert_eq!(get(&r, "access-control-allow-credentials"), None);

        // private data, the endpoints that write, and the pages stay closed
        for path in [
            "/api/v1/needs",
            "/api/v1/sets",
            "/api/v1/reports",
            "/review",
        ] {
            let r = send(reqwest::Method::GET, path, false).await;
            assert_eq!(get(&r, ORIGIN), None, "{path}");
            let r = send(reqwest::Method::OPTIONS, path, true).await;
            assert_ne!(r.status(), StatusCode::NO_CONTENT, "{path}");
            assert_eq!(get(&r, ORIGIN), None, "{path}");
        }
        for path in ["/api/v1/reports", "/api/v1/login"] {
            let r = send(reqwest::Method::POST, path, false).await;
            assert_eq!(get(&r, ORIGIN), None, "{path}");
        }
    }

    #[test]
    fn a_page_carries_the_cursor_of_the_next() {
        let items: Vec<u32> = (0..120).collect();
        let p = page(&items, None, None).unwrap();
        assert_eq!(p["total"], 120);
        assert_eq!(p["items"].as_array().unwrap().len(), LIMIT);
        assert_eq!(p["next_cursor"], "50");
        let p = page(&items, Some(100), Some("50")).unwrap();
        assert_eq!(p["items"][0], 50);
        assert_eq!(p["items"].as_array().unwrap().len(), 70);
        assert!(p["next_cursor"].is_null());
        let p = page(&items, Some(10), Some("500")).unwrap();
        assert_eq!(p["items"].as_array().unwrap().len(), 0);
        assert!(page(&items, None, Some("x")).is_err());
        assert_eq!(
            page(&(0..300).collect::<Vec<u32>>(), Some(9999), None).unwrap()["items"]
                .as_array()
                .unwrap()
                .len(),
            MAX_LIMIT
        );
    }

    #[test]
    fn foryou_needs_a_login_and_an_unknown_queue_fails() {
        let app = crate::sets::tests::app(&[]);
        let q = Args {
            queue: Some("foryou".into()),
            ..Default::default()
        };
        assert!(prs_value(&app, &q, None).is_err());
        let p = prs_value(&app, &q, Some("alice")).unwrap();
        assert!(p.private);
        assert_eq!(p.value["items"], json!([]));
        let q = Args {
            queue: Some("foryou".into()),
            login: Some("bob".into()),
            ..Default::default()
        };
        assert!(!prs_value(&app, &q, Some("alice")).unwrap().private);
        let q = Args {
            queue: Some("bumps".into()),
            ..Default::default()
        };
        let p = prs_value(&app, &q, Some("alice")).unwrap();
        assert!(!p.private);
        assert!(p.value["login"].is_null());
        let q = Args {
            queue: Some("bumps".into()),
            login: Some("alice".into()),
            ..Default::default()
        };
        assert!(prs_value(&app, &q, Some("alice")).unwrap().private);
        let q = Args {
            queue: Some("firsttime".into()),
            ..Default::default()
        };
        let p = prs_value(&app, &q, None).unwrap();
        assert_eq!((p.private, &p.value["queue"]), (false, &json!("firsttime")));
        let q = Args {
            queue: Some("nope".into()),
            ..Default::default()
        };
        assert!(prs_value(&app, &q, None).is_err());
        let q = Args {
            queue: Some("ready".into()),
            section: Some("security".into()),
            ..Default::default()
        };
        assert_eq!(
            prs_value(&app, &q, None).unwrap().value["section"],
            "security"
        );
        let q = Args {
            queue: Some("ready".into()),
            section: Some("yours".into()),
            ..Default::default()
        };
        assert!(prs_value(&app, &q, None).is_err());
        assert_eq!(
            prs_value(&app, &q, Some("alice")).err().as_deref(),
            Some("alice is not a committer")
        );
        let q = Args {
            queue: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(prs_value(&app, &q, None).unwrap().value["queue"], "all");
    }

    #[test]
    fn the_public_record_has_no_tags() {
        let app = crate::sets::tests::app(&[]);
        app.store
            .set_tags("alice", &["pkgs/secret".into()])
            .unwrap();
        app.recompute().unwrap();
        let v = person_value(&app, "alice");
        assert!(v["area"].is_object());
        assert!(!v.to_string().contains("pkgs/secret"));
    }

    fn get_routes() -> Vec<String> {
        crate::web::ux_pages::get_routes()
    }

    /// The path of a page or a target, without its query and fragment.
    fn route_of(view: &str) -> &str {
        view.split(['?', '#']).next().unwrap()
    }

    /// Every view of the site that the table must cover: each GET page
    /// route, and each value of each tab, filter and section.
    fn views() -> Vec<String> {
        let mut v: Vec<String> = crate::review::TABS
            .iter()
            .map(|(id, _)| format!("/review?tab={id}"))
            .collect();
        v.extend(
            crate::committer::tests::sections()
                .iter()
                .map(|s| format!("/review?tab=ready&section={s}")),
        );
        v.extend(crate::nixpkgs::views().iter().map(|s| s.to_string()));
        v.extend(
            crate::zhf::TABS
                .iter()
                .map(|(id, _)| format!("/zhf?tab={id}")),
        );
        v.push("/zhf?tab=pick&system=".into());
        v.extend(crate::profile::views());
        v.extend(crate::access::tests::views());
        v.extend(
            crate::mine::Filter::ALL
                .iter()
                .map(|f| format!("/packages?filter={}", f.key())),
        );
        v.extend(
            crate::needs::Mood::ALL
                .iter()
                .map(|m| format!("/?mood={}", m.key())),
        );
        v.extend(
            crate::notify::Kind::ALL
                .iter()
                .map(|k| format!("/inbox?kind={}", k.key())),
        );
        v.extend(crate::me::sections().map(|id| format!("/me/settings#{id}")));
        let skips = crate::web::ux_pages::entries().skips;
        v.extend(
            get_routes()
                .into_iter()
                .filter(|r| !r.starts_with("/api/") && !skips.contains(r)),
        );
        v
    }

    #[test]
    fn the_inbox_kinds_of_the_api_are_those_of_the_site() {
        let site: Vec<&str> = crate::notify::Kind::ALL.iter().map(|k| k.key()).collect();
        assert_eq!(KINDS.to_vec(), site);
        let zhf: Vec<&str> = crate::zhf::TABS.iter().map(|(id, _)| *id).collect();
        assert_eq!(ZHF_TABS.to_vec(), zhf);
    }

    #[test]
    fn every_view_of_the_site_is_in_the_table() {
        let views = views();
        assert!(views.len() > 40, "found only {views:?}");
        for view in &views {
            assert!(
                PAGES.iter().any(|(p, _)| p == view),
                "{view} is not in api::PAGES: name the endpoints that give its data, or say why there is none"
            );
        }
        let routes = get_routes();
        for (i, (page, _)) in PAGES.iter().enumerate() {
            assert!(
                routes.iter().any(|r| r == route_of(page)),
                "{page} in api::PAGES is not a GET route"
            );
            assert!(
                !PAGES[..i].iter().any(|(p, _)| p == page),
                "{page} is twice in api::PAGES"
            );
        }
    }

    #[test]
    fn every_page_target_is_an_endpoint_with_valid_parameters() {
        for (page, cover) in PAGES {
            let By(targets) = cover else { continue };
            assert!(!targets.is_empty(), "{page} has no target");
            for t in *targets {
                let e = ENDPOINTS
                    .iter()
                    .find(|e| e.path == route_of(t))
                    .unwrap_or_else(|| panic!("{t} of {page} is not in api::ENDPOINTS"));
                let query = t.split_once('?').map_or("", |(_, q)| q);
                for kv in query.split('&').filter(|s| !s.is_empty()) {
                    let (k, v) = kv.split_once('=').unwrap();
                    let p = e
                        .params
                        .iter()
                        .find(|p| p.name == k)
                        .unwrap_or_else(|| panic!("{t}: {} takes no {k}", e.path));
                    if let Type::OneOf(values) = p.kind {
                        assert!(values.contains(&v), "{t}: {k}={v} is not one of {values:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn every_api_route_is_in_the_table_and_back() {
        let routes: Vec<String> = get_routes()
            .into_iter()
            .filter(|r| r.starts_with("/api/v1/") && r != "/api/v1/")
            .collect();
        for r in &routes {
            assert!(
                ENDPOINTS.iter().any(|e| e.path == r),
                "GET {r} is not in api::ENDPOINTS"
            );
        }
        for e in ENDPOINTS.iter().filter(|e| !e.path.starts_with("POST ")) {
            assert!(
                routes.iter().any(|r| r == e.path),
                "{} in api::ENDPOINTS is not a GET route",
                e.path
            );
        }
    }

    #[test]
    fn every_parameter_is_an_argument_and_every_path_part_a_parameter() {
        let fields = serde_json::to_value(Args::default()).unwrap();
        for e in ENDPOINTS {
            for p in e
                .params
                .iter()
                .filter(|_| served().any(|s| s.path == e.path))
            {
                assert!(
                    fields.get(p.name).is_some(),
                    "{}: api::Args has no field {}",
                    e.path,
                    p.name
                );
            }
            for part in e.path.split('/') {
                if let Some(n) = part.strip_prefix(':').or_else(|| part.strip_prefix('*')) {
                    assert!(
                        e.params.iter().any(|p| p.name == n && p.required),
                        "{}: the path parameter {n} is not a required parameter",
                        e.path
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn every_answered_endpoint_has_a_builder_and_a_cli_command() {
        use clap::CommandFactory;
        let app = crate::sets::tests::app(&[]);
        let cli = crate::Cli::command();
        for e in ENDPOINTS {
            if let By(c) = e.cli {
                assert!(
                    cli.find_subcommand(c).is_some(),
                    "{}: maintainer-mode has no command {c}",
                    e.path
                );
            }
            if !e.answered {
                continue;
            }
            let mut a = serde_json::to_value(Args::default()).unwrap();
            for p in e.params.iter().filter(|p| p.required) {
                a[p.name] = match p.kind {
                    Type::Int => json!(1),
                    _ => json!("zz-none"),
                };
            }
            let a: Args = serde_json::from_value(a).unwrap();
            if e.private {
                assert!(matches!(answer(&app, e, &a, None).await, Err(Fail::SignIn)));
            }
            match answer(&app, e, &a, Some("alice")).await {
                Err(Fail::Failed(m)) if m.starts_with("no builder") => {
                    panic!("{}: api::answer has no builder", e.path)
                }
                Err(Fail::Bad(m)) => panic!("{}: {m}", e.path),
                _ => {}
            }
        }
    }

    #[test]
    fn an_endpoint_checks_its_arguments_from_the_table() {
        let e = endpoint("/api/v1/prs");
        let bad = Args {
            queue: Some("nope".into()),
            ..Default::default()
        };
        assert!(check(e, &bad).unwrap_err().contains("use one of"));
        assert!(check(endpoint("/api/v1/people/:login"), &Args::default()).is_err());
        assert!(is_private("/api/v1/sets") && !is_private("/api/v1/prs"));
    }

    pub(crate) fn endpoint(path: &str) -> &'static Endpoint {
        ENDPOINTS.iter().find(|e| e.path == path).unwrap()
    }
}
