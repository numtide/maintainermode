# Audits the closure of a NixOS system against the open advisories while
# the system builds. See docs/audit.md.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.maintainer-mode.audit;

  # The name of the audit among the arguments of the system builder, and
  # of the link to the report in the system.
  builderArg = "maintainerModeAudit";
  reportLink = "maintainer-mode-audit";

  candidates = import ./candidates.nix {
    inherit lib pkgs;
    inherit (cfg) advisories;
  };

  # The audit is an input of the system, and it reads the closure of the
  # system. So it reads a copy of the system that has no audit, as
  # `system.forbiddenDependenciesRegexes` does in nixpkgs. The copy differs
  # from the system by the link to the report only.
  #
  # `system.checks` cannot hold the audit: the system builder turns its
  # checks into one string while the options merge, before the copy exists,
  # and the evaluation never ends.
  systemWithoutAudit = config.system.build.toplevel.overrideAttrs (_: {
    ${builderArg} = null;
  });

  audit = pkgs.callPackage ./check.nix { maintainer-mode = cfg.package; } {
    roots = [ systemWithoutAudit ];
    inherit (cfg) advisories;
    inherit candidates;
    policy = {
      fail = cfg.failOn;
      inherit (cfg) allow;
    };
  };
in
{
  options.maintainer-mode.audit = {
    enable = lib.mkEnableOption "the audit of this system against the open advisories of nixpkgs, at build time";

    package = lib.mkOption {
      type = lib.types.package;
      description = "The maintainer-mode package. Only the build of the system runs it.";
    };

    advisories = lib.mkOption {
      type = lib.types.path;
      example = lib.literalExpression "./advisories.json";
      description = ''
        A saved copy of `/api/v1/advisories`. The evaluation reads it, so it
        is a file of your configuration or a flake input, and the audit
        changes only when you take a newer copy.
      '';
    };

    failOn = {
      exploited = lib.mkOption {
        type = lib.types.bool;
        default = false;
        description = "Fail the build on an advisory that CISA saw exploited in the wild.";
      };

      epss = lib.mkOption {
        type = lib.types.nullOr (lib.types.numbers.between 0 1);
        default = null;
        example = 0.5;
        description = ''
          Fail the build on an advisory whose EPSS chance of exploitation
          in the next 30 days is at or over this value.
        '';
      };

      severity = lib.mkOption {
        type = lib.types.nullOr (
          lib.types.enum [
            "low"
            "medium"
            "high"
            "critical"
          ]
        );
        default = null;
        example = "critical";
        description = "Fail the build on an advisory whose worst CVE is in this band or a worse one.";
      };
    };

    allow = lib.mkOption {
      default = [ ];
      description = "The advisories that you accept. An accepted advisory never fails the build.";
      example = lib.literalExpression ''
        [
          {
            id = "NIXPKGS-2026-0082";
            reason = "telnetd is not enabled";
            until = "2027-01-15";
          }
        ]
      '';
      type = lib.types.listOf (
        lib.types.submodule {
          options = {
            id = lib.mkOption {
              type = lib.types.str;
              description = "A tracker code such as `NIXPKGS-2026-0082`, or a CVE id.";
            };

            reason = lib.mkOption {
              type = lib.types.str;
              description = "Why you accept the advisory. The report shows it.";
            };

            until = lib.mkOption {
              type = lib.types.nullOr (lib.types.strMatching "[0-9]{4}-[0-9]{2}-[0-9]{2}");
              default = null;
              description = ''
                The last day the entry counts, as `YYYY-MM-DD`. The day of
                the advisories is today, not the clock of the build.
              '';
            };
          };
        }
      );
    };
  };

  config = lib.mkIf cfg.enable {
    # the report alone: `nix build .#nixosConfigurations.<host>.config.system.build.maintainer-mode-audit`
    system.build.maintainer-mode-audit = audit;

    system.systemBuilderArgs.${builderArg} = audit;

    # The copy of the system that the audit reads has no audit, so no link.
    system.systemBuilderCommands = ''
      if [[ -n "''${${builderArg}:-}" ]]; then
        ln -s "''$${builderArg}" "$out/${reportLink}"
      fi
    '';

    # A warning that nobody sees is no warning: each activation prints the
    # summary line of the report.
    system.activationScripts.maintainer-mode-audit.text = ''
      if [[ -e "$systemConfig/${reportLink}/summary" ]]; then
        cat "$systemConfig/${reportLink}/summary"
        echo "  the report: /run/current-system/${reportLink}/report.txt"
      fi
    '';
  };
}
