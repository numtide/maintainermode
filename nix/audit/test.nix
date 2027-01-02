# Tests the audit of a system at build time, with no virtual machine: a
# made-up package set, a made-up closure and a saved copy of the advisories.
#
# The closure holds inetutils 2.7 (an exploited advisory affects it),
# unbound 1.25.0 (master fixed its advisory) and hello (no advisory). The
# test builds the audit under three policies and reads each result.
{
  pkgs,
  maintainer-mode,
}:
let
  inherit (pkgs) lib;
  advisories = ./test-advisories.json;

  exploitedCode = "NIXPKGS-2026-0082";
  fixedInMasterCode = "NIXPKGS-2026-2615";
  # the exit code of `maintainer-mode audit` when the policy fails
  exitPolicyFailed = "4";

  fake =
    pname: version:
    pkgs.stdenvNoCC.mkDerivation {
      inherit pname version;
      dontUnpack = true;
      installPhase = "mkdir $out";
    };

  # A package set with each kind of attribute that the advisories can name:
  # two packages, an alias that was removed and a value that is no package.
  # `absent` of the advisories is not in the set at all.
  packages = {
    inetutils = fake "inetutils" "2.7";
    unbound = fake "unbound" "1.25.0";
    hello = fake "hello" "2.12";
    removed-alias = throw "removed-alias was removed";
    not-a-package = x: x;
  };

  # the stand-in for a system: one store path that refers to the three packages
  system = pkgs.writeText "system" ''
    ${packages.inetutils}
    ${packages.unbound}
    ${packages.hello}
  '';

  candidates = import ./candidates.nix {
    inherit lib advisories;
    pkgs = packages;
  };

  auditWith =
    policy:
    pkgs.callPackage ./check.nix { inherit maintainer-mode; } {
      roots = [ system ];
      inherit advisories candidates policy;
    };

  noRule = {
    exploited = false;
    epss = null;
    severity = null;
  };
  failExploited = noRule // {
    exploited = true;
  };

  # the default policy: nothing fails
  warned = auditWith {
    fail = noRule;
    allow = [ ];
  };

  # the exploited advisory fails the build
  failed = pkgs.testers.testBuildFailure (auditWith {
    fail = failExploited;
    allow = [ ];
  });

  # the same rule, and the owner accepts the advisory
  allowed = auditWith {
    fail = failExploited;
    allow = [
      {
        id = exploitedCode;
        reason = "telnetd is not enabled";
        until = "2027-01-15";
      }
    ];
  };
in
# only the two packages of the set that the advisories name are candidates
assert
  map (c: c.attr) candidates == [
    "inetutils"
    "unbound"
  ];
assert
  (lib.head candidates) == {
    attr = "inetutils";
    name = "inetutils-2.7";
    version = "2.7";
    outputs = [ "out" ];
  };
pkgs.runCommand "maintainer-mode-audit-test" { nativeBuildInputs = [ pkgs.jq ]; } ''
  # With no rule, both advisories warn, and the report says that a newer
  # nixpkgs clears the one that master fixed.
  jq -e '.counts == {packages: 2, fail: 0, warn: 2, allowed: 0, fixed_in_master: 1}' ${warned}/report.json
  jq -e '[.findings[].code] == ["${exploitedCode}", "${fixedInMasterCode}"]' ${warned}/report.json
  grep -q 'master has 1.26.1, fixed in 1.26.1: a newer nixpkgs clears it' ${warned}/report.txt
  grep -q '^maintainer-mode audit: 2 packages with an open advisory' ${warned}/summary

  # The report goes into the system, so it must not hold a store path: a
  # store path in the report would pull the audit into the closure.
  ! grep -r -q /nix/store ${warned}

  # With the rule, the build fails with the exit code of a failed policy,
  # and the end of the log names the advisory and the rule.
  grep -qx '${exitPolicyFailed}' ${failed}/testBuildFailure.exit
  grep -q 'fail  ${exploitedCode}  critical 9.8, exploited in the wild, EPSS 99%' ${failed}/testBuildFailure.log
  grep -q 'fails the policy: exploited in the wild' ${failed}/testBuildFailure.log

  # An allow entry lets the same system build again.
  jq -e '.counts.fail == 0 and .counts.allowed == 1' ${allowed}/report.json
  grep -q 'allowed until 2027-01-15: telnetd is not enabled' ${allowed}/report.txt

  touch $out
''
