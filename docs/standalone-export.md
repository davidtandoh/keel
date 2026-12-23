# Export Keel as a standalone repository

From the Keel directory in the parent checkout, run the exporter with a new
or empty destination outside the source tree. Its parent directory must exist.

```sh
./scripts/export-standalone.sh --output ../keel-export
```

With a clean Keel working tree, the script exports `HEAD:keel`. Use
`--ref <revision>` to select another revision. If Keel has staged, unstaged
or untracked changes, or if you pass `--working-tree`, it copies the current
source, including untracked files that Git does not ignore. The working-tree
export excludes `target/`, `node_modules/` and Git metadata.

The full checkout keeps the links to decision records in the roadmap tables
for its records checker. The exporter clears those cells in the copy and
runs `./scripts/verify-public-ready.sh --standalone`. Every relative Markdown
link must stay inside the exported tree.

Both export modes include the tracked [install skill](../SKILL.md) at the
repository root. The gate rejects a missing, linked or empty `SKILL.md`.
The destination receives the copy after all checks pass. Export does not
publish it. After publication, check that the raw skill URL in the
[quick start](../README.md) serves the exported file.

The gate rejects personal home paths, private tailnet names and IDs, private
IP addresses and private key headers. To also reject your own account, host or
client names, list them in a file outside the Keel tree, one per line. Lines
that start with `#` are comments. Matching ignores case. The published release
lines in `README.md` and `SKILL.md` can name the repository owner.

```sh
KEEL_PRIVATE_DENYLIST="$HOME/private-terms.txt" \
  ./scripts/export-standalone.sh --output ../keel-export
```

Review the exported contents for private data and check that the
[MIT license](../LICENSE) and required third-party notices are present.

## Supply the release inputs

1. Replace `example-org` in the installation examples. Set `KEEL_REPO` or
   pass `--repo` with the actual `owner/repository`. Match the `vX.Y.Z` tag
   to the crate version.
2. Copy the templates in `packaging/workflows/` to `.github/workflows/` in
   the standalone repository. Their paths already use the crate root.
   The CI template checks pull requests and pushes to `main`. The release
   template builds all four targets only for `v*` tags and manual runs.
   Only a tag push publishes a release. Run it manually before tagging.
3. Verify `SHA256SUMS` against each binary archive named
   `keel-vX.Y.Z-<target>.tar.gz`. Check `aarch64-apple-darwin`,
   `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu` and
   `x86_64-unknown-linux-gnu`. The installer needs the binary for each target.
   A source archive cannot supply it.
4. Render `packaging/homebrew/keel.rb.template` with the repository, version
   and all four archive checksums. Check for unexpanded placeholders. Test
   the installer and run `brew test` on the installed formula before release.

## Verify the standalone copy

- [ ] Run `./scripts/verify-public-ready.sh --standalone` from the export root. Require
      a pass and review any skipped checks.
- [ ] Check all relative Markdown links and fragments again. Require zero
      missing destinations and zero paths outside the export.
- [ ] With dependencies cached and a fresh temporary prefix, run the offline
      rehearsal below from the export root. Both fixture sets must produce
      a plan and a score. Stop on any failure.
- [ ] Confirm that uninstall removes the binary. Check the prefix for
      remaining Cargo metadata before discarding the temporary directory.

```sh
set -e
prefix=$(mktemp -d)
cargo install --offline --locked --path . --root "$prefix"
"$prefix/bin/keel" --version
"$prefix/bin/keel" schema > /dev/null
for fixture in examples/decision examples/benchmarks
do
  "$prefix/bin/keel" benchmark plan --suite "$fixture/suite.json" --json
  "$prefix/bin/keel" benchmark score --suite "$fixture/suite.json" \
    --results "$fixture/results.json" --json
done
cargo uninstall --offline --root "$prefix" keel
test ! -e "$prefix/bin/keel"
```
