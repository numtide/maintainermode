# Audit a system on your own machine

`maintainer-mode audit` lists the open advisories of the packages that a
system holds. It runs on your machine and sends nothing. It is the other way
to get what [your package set](personal.md#my-package-set) gives: there you
send a report of your machine to the server, and here the server sends its
advisories to you.

## What it reads

```sh
maintainer-mode audit \
  --closure store-paths.txt \
  --candidates candidates.json \
  --policy policy.json
```

- **The advisories.** One request to
  [`GET /api/v1/advisories`](api.md#get-apiv1advisories) gives every open
  advisory. `--advisories-file` reads a saved copy instead, and then the
  command makes no request at all.
- **The closure** (`--closure`): a file with one store path per line.
  `nix-store -qR /run/current-system` writes one.
- **The candidates** (`--candidates`): what your own package set says about
  each attribute of the advisories. It is a JSON list, and each entry has
  `attr`, `name` (the derivation name, such as `inetutils-2.7`), `version`
  and `outputs`. Your evaluation makes it, so your overlays and your nixpkgs
  revision count.
- **The policy** (`--policy`): optional. See [The policy](#the-policy).

## The join

A store path is `/nix/store/<hash>-<name>`. A candidate is in the closure
when a store path has its `name`, or its `name` and one of its `outputs`,
such as `inetutils-2.7-man`. The command compares whole names. It never
cuts a name into a package and a version: both come from your evaluation.

Two builds of one package have the same name. So a variant of a package that
is in the closure counts too, such as the `busybox` of the initrd.

## The verdict

For each candidate in the closure, the command compares the affected ranges
of each advisory with the version of the candidate, as the site does for
master (see [Affected versions](health.md#affected-versions)):

- **affected**: an affected range holds the version. It is a finding.
- **range unknown**: the ranges do not tell. It is a finding too, as on the
  site, but it never fails the policy.
- **not affected**: no finding.

When master is not affected, the finding says so, with the release that fixed
the advisory when the ranges name it: a newer nixpkgs clears the finding.

## The policy

Without a policy, each finding is a warning and the command exits 0.

```json
{
  "fail": { "exploited": true, "epss": 0.5, "severity": "critical" },
  "allow": [
    {
      "id": "NIXPKGS-2026-0082",
      "reason": "telnetd is not enabled",
      "until": "2027-01-15"
    }
  ]
}
```

- `fail`: the rules that fail an affected advisory. Each rule counts alone.
  `exploited`: CISA saw it exploited in the wild. `epss`: its EPSS chance is
  at or over this value, from 0 to 1. `severity`: its worst CVE is in this
  band or a worse one (`low`, `medium`, `high` or `critical`).
- `allow`: the advisories that you accept. `id` is a tracker code or a CVE
  id. `reason` is required. `until` is the last day the entry counts;
  without it, the entry never expires.

When an advisory fails the policy, the command exits 4.

**The day.** The command has no clock. Today is the day the server read the
security tracker, which the advisories give as `tracker_at`. So the same
advisories, closure and policy always give the same answer, and an allow
entry ends only when you take newer advisories.

## The report

The command prints one block for each package, the failures last, and one
summary line. `--json` prints the findings as JSON. `--out <directory>` also
writes `report.txt`, `report.json` and `summary`. No file names a store
path.

## On NixOS: audit a system while it builds

The flake has a NixOS module, `nixosModules.audit`. It runs the command
while the system builds, on the closure of that system. The default only
warns.

```nix
{
  imports = [ inputs.maintainermode.nixosModules.audit ];

  maintainer-mode.audit = {
    enable = true;
    advisories = ./advisories.json;
    failOn.exploited = true;
    failOn.epss = 0.5;
    allow = [
      {
        id = "NIXPKGS-2026-0082";
        reason = "telnetd is not enabled";
        until = "2027-01-15";
      }
    ];
  };
}
```

- **The advisories.** `advisories` is a saved copy of `/api/v1/advisories`,
  next to your configuration:

  ```sh
  curl -o advisories.json https://maintainermode.org/api/v1/advisories
  ```

  The build makes no request. The result of a build changes only when your
  configuration changes: a system that built yesterday builds today. Take a
  newer copy when you update nixpkgs.

- **The candidates.** The module reads the name, the version and the outputs
  of each attribute of the advisories in `pkgs`, the package set of the
  system, with its overlays. It instantiates no derivation. For 2,246
  attributes, this adds no time that shows to the evaluation of a system.
- **The closure.** The audit reads the closure of the whole system: the
  kernel, the initrd, `/etc` and the system path.
- **A failure.** `failOn.exploited`, `failOn.epss` and `failOn.severity` are
  the rules of [the policy](#the-policy), and `allow` is its list. When an
  advisory fails the policy, the build of the system fails, and the end of
  the build log shows the advisory and the rule.
- **A warning.** The report is in the system, at
  `/run/current-system/maintainer-mode-audit`. Each activation prints its
  summary line, so `nixos-rebuild switch` shows it:

  ```
  maintainer-mode audit: 4 packages with an open advisory: 0 advisories fail the policy, 31 warn, 1 allowed
    the report: /run/current-system/maintainer-mode-audit/report.txt
  ```

- **The report alone.** `system.build.maintainer-mode-audit` is the audit
  without the system around it:

  ```sh
  nix build .#nixosConfigurations.<host>.config.system.build.maintainer-mode-audit
  ```

The advisories follow master. Your nixpkgs can be older, and an attribute of
the advisories can be an alias there. Nix then prints its own warning about
the alias when the module reads the name.

## Limits

- A stable channel often takes a patch for an advisory and keeps the
  version. The command then still reports the advisory, because it reads
  versions only. Put the advisory in `allow`.
- The advisories name nixpkgs attributes. A package that your tree builds
  under no attribute of nixpkgs is not judged.
