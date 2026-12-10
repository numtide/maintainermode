{
  description = "maintainer-mode - review a nixpkgs pull request, get yours on the list";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    treefmt-nix.url = "github:numtide/treefmt-nix";
    iets = {
      url = "github:numtide/iets";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      treefmt-nix,
      iets,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAll = nixpkgs.lib.genAttrs systems;
      treefmtFor = system: treefmt-nix.lib.evalModule nixpkgs.legacyPackages.${system} ./treefmt.nix;
      # `maintainer-mode audit` evaluates nothing, so its package leaves the
      # evaluator out
      auditPackage = system: self.packages.${system}.maintainer-mode.override { evaluator = null; };
    in
    {
      packages = forAll (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          maintainer-mode = pkgs.callPackage ./package.nix {
            evaluator = iets.packages.${system}.classic or null;
            rev = self.rev or self.dirtyRev or null;
          };
        in
        {
          inherit maintainer-mode;
          default = maintainer-mode;
        }
        // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          ux-audit = pkgs.callPackage ./nix/ux-audit.nix { inherit maintainer-mode; };
        }
      );

      apps = forAll (
        system:
        nixpkgs.lib.optionalAttrs nixpkgs.legacyPackages.${system}.stdenv.hostPlatform.isLinux {
          ux-audit = {
            type = "app";
            program = nixpkgs.lib.getExe self.packages.${system}.ux-audit;
            meta.description = "Screenshot and check every page of Maintainer Mode";
          };
        }
      );

      devShells = forAll (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            env = {
              # the full primer.css, so a new class works before the build trims it
              PRIMER_DIR = "${self.packages.${system}.maintainer-mode.primer.override { classes = null; }}";
              # Needed for rust-analyzer in VSCode
              RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
            };
            packages = [
              pkgs.cargo
              pkgs.rustc
              pkgs.clippy
              pkgs.rustfmt
              pkgs.rust-analyzer
              pkgs.pkg-config
              pkgs.rust-jemalloc-sys
              pkgs.jq
              (treefmtFor system).config.build.wrapper
            ]
            ++ nixpkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
              (pkgs.callPackage ./nix/ux-audit.nix { })
            ];
          };
        }
      );

      # the host and the checks run on x86_64-linux; the other systems are
      # for the dev shell
      checks = nixpkgs.lib.genAttrs [ "x86_64-linux" ] (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          build = self.packages.${system}.maintainer-mode;
        }
        // nixpkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          vm = import ./nix/test.nix { inherit self pkgs; };
          audit = import ./nix/audit/test.nix {
            inherit pkgs;
            maintainer-mode = auditPackage system;
          };
          # the audit module evaluates on a NixOS system: the audit is an
          # input of the system and reads the closure of the system
          audit-module =
            let
              node = nixpkgs.lib.nixosSystem {
                modules = [
                  self.nixosModules.audit
                  {
                    nixpkgs.hostPlatform = system;
                    boot.loader.grub.enable = false;
                    fileSystems."/" = {
                      device = "none";
                      fsType = "tmpfs";
                    };
                    system.stateVersion = "26.05";
                    maintainer-mode.audit = {
                      enable = true;
                      advisories = ./nix/audit/test-advisories.json;
                      failOn.exploited = true;
                    };
                  }
                ];
              };
            in
            pkgs.writeText "audit-module-eval" (
              builtins.unsafeDiscardStringContext node.config.system.build.toplevel.drvPath
            );
          instance =
            let
              node = nixpkgs.lib.nixosSystem {
                modules = [
                  self.nixosModules.instance
                  {
                    nixpkgs.hostPlatform = system;
                    boot.loader.grub.enable = false;
                    fileSystems."/" = {
                      device = "none";
                      fsType = "tmpfs";
                    };
                    system.stateVersion = "26.05";
                    security.acme.acceptTerms = true;
                    security.acme.defaults.email = "acme@example.org";
                    maintainermode = {
                      enable = true;
                      githubClientSecretFile = "/run/secrets/client-secret";
                      botTokenFile = "/run/secrets/bot-token";
                      githubAppId = 1;
                      githubAppKeyFile = "/run/secrets/github-app-key";
                    };
                  }
                ];
              };
            in
            pkgs.writeText "instance-eval" (
              builtins.unsafeDiscardStringContext node.config.system.build.toplevel.drvPath
            );
        }
        // {
          fmt = (treefmtFor system).config.build.check self;
          clippy = self.packages.${system}.maintainer-mode.overrideAttrs (old: {
            pname = "maintainer-mode-clippy";
            nativeBuildInputs = old.nativeBuildInputs ++ [ pkgs.clippy ];
            buildPhase = "cargo clippy --all-targets -- -D warnings";
            installPhase = "touch $out";
            doCheck = false;
          });
        }
      );

      nixosModules.default =
        { lib, pkgs, ... }:
        {
          imports = [ ./nix/module.nix ];
          services.maintainer-mode.package =
            lib.mkDefault
              self.packages.${pkgs.stdenv.hostPlatform.system}.maintainer-mode;
        };

      nixosModules.audit =
        { lib, pkgs, ... }:
        {
          imports = [ ./nix/audit/module.nix ];
          maintainer-mode.audit.package = lib.mkDefault (auditPackage pkgs.stdenv.hostPlatform.system);
        };

      nixosModules.instance = {
        imports = [
          self.nixosModules.default
          ./nix/instance.nix
        ];
      };

      formatter = forAll (system: (treefmtFor system).config.build.wrapper);
    };
}
