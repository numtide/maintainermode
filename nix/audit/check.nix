# The audit of a closure as a derivation. The build fails when an advisory
# fails the policy. The output holds `report.txt`, `report.json` and
# `summary`, and no store path.
{
  runCommand,
  closureInfo,
  writeText,
  maintainer-mode,
}:
{
  # the store paths whose closure is audited
  roots,
  # a saved copy of /api/v1/advisories
  advisories,
  # the answer of ./candidates.nix
  candidates,
  # `fail` and `allow`, as docs/audit.md gives them
  policy,
}:
runCommand "maintainer-mode-audit"
  {
    nativeBuildInputs = [ maintainer-mode ];
    inherit advisories;
    closure = closureInfo { rootPaths = roots; };
    candidates = writeText "maintainer-mode-audit-candidates.json" (builtins.toJSON candidates);
    policy = writeText "maintainer-mode-audit-policy.json" (builtins.toJSON policy);
  }
  ''
    maintainer-mode audit \
      --closure "$closure/store-paths" \
      --candidates "$candidates" \
      --advisories-file "$advisories" \
      --policy "$policy" \
      --out "$out"
  ''
