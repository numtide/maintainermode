# The candidates of `maintainer-mode audit`: what a package set says about
# each attribute that the advisories name. The answer is a list, and each
# entry has `attr`, `name`, `version` and `outputs`.
#
# It reads names only. No derivation is instantiated, so the cost is small:
# 2,246 attributes add no time that shows next to the evaluation of a NixOS
# system. The output path of each attribute costs 20 seconds and 2 GB there.
{
  lib,
  # the package set of the system, with its overlays
  pkgs,
  # a saved copy of /api/v1/advisories
  advisories,
}:
let
  feed = builtins.fromJSON (builtins.readFile advisories);

  # the output of a derivation that names none
  defaultOutputs = [ "out" ];

  # A value that throws gives null. An alias that nixpkgs removed throws
  # when it is read, and a package with a refused license throws too.
  safe =
    value:
    let
      answer = builtins.tryEval value;
    in
    if answer.success then answer.value else null;

  candidate =
    attr:
    let
      # `python3Packages.requests` is a path of two names
      found = safe (lib.attrByPath (lib.splitString "." attr) null pkgs);
      # An attribute of the advisories can be absent from this package set,
      # or can be a function there. `tryEval` does not catch a wrong type.
      package = if builtins.isAttrs found then found else { };
    in
    {
      inherit attr;
      name = safe (package.name or null);
      version = safe (package.version or null);
      outputs = safe (package.outputs or defaultOutputs);
    };

  # an attribute that is no package with a version in this set is left out
  complete = c: builtins.isString c.name && builtins.isString c.version && builtins.isList c.outputs;
in
builtins.filter complete (map candidate (builtins.attrNames feed.packages))
