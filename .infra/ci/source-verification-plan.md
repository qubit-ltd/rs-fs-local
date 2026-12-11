# Ordinary source verification plan

The pinned shared workflow uses the standard `verify` route. Its project entry
is `./.infra/bin/ci-check.sh`, which delegates to the T03-managed bootstrap and
the standard `rs-infra-ci check` command. The shared verify route retains the
lock, build, test, and documentation gates. The `package` archive suite remains
reserved for an explicitly authorized release check.

## Local full plan

`./.infra/bin/ci-check.sh` delegates to the standard infrastructure check and
the tasks configured in `ci.toml`: style, Clippy, strict docs, README, release
build, feature matrix, fuzz, coverage, and audit. `coverage-cfg-clippy` remains
configured but stays disabled by the existing `coverage_cfg_clippy = false`
setting. The project hook is retired.

## Verify-only plan

`./.infra/bin/ci-check.sh --only=verify` selects the standard verify route,
which retains lock, build, test, and doc. It does not invoke package
verification or a project hook.

## Hosted workflow command comparison

The pinned reusable workflow calls `./.infra/bin/ci-check.sh --only=verify`; the
standard infrastructure entry routes that command through the shared verify
gates above. The reusable workflow's separate strict rustdoc, README, style, feature-matrix,
fuzz, threshold-enforced coverage, and platform jobs remain enabled. The adapter's Windows job
continues to prepare local path dependencies and run its registry-feature test
matrix.

No ordinary workflow command invokes `rs-infra-verify run --suite package` or
`cargo package`.

The documentation profile harness logs each resolved package identity, source,
version, feature set, and candidate repository SHA. Compare those lines from the
hosted prepared-source layout with a full workspace run during unified
verification.
