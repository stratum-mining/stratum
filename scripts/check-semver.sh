#!/bin/sh

# USAGE:
#   ./scripts/check-semver.sh [target-branch]
#
# Check the same crates locally and in CI. The target is the base branch of
# the pull request, or the branch that was pushed to.

set -eu

cd "$(git rev-parse --show-toplevel)"

case "${1:-main}" in
  main)
    # A release candidate already reserves its versions. Sort it before the
    # final release of the same version, and after the previous release.
    tag=$(git -c versionsort.suffix=-rc tag --list 'v[0-9]*' --sort=-v:refname | head -n1)
    if [ -z "$tag" ]; then
      echo "No release tags found. Run 'git fetch --tags' first." >&2
      exit 1
    fi
    set -- --baseline-rev "$tag"
    ;;
  release/v*)
    # Use cargo-semver-checks' default baseline, the latest version on crates.io.
    set --
    ;;
  *)
    echo "Expected main or release/v*, got $1" >&2
    exit 2
    ;;
esac

for dir in \
  sv2/buffer-sv2 \
  sv2/binary-sv2 \
  sv2/framing-sv2 \
  sv2/noise-sv2 \
  sv2/codec-sv2 \
  sv2/subprotocols/common-messages \
  sv2/subprotocols/job-declaration \
  sv2/subprotocols/mining \
  sv2/subprotocols/template-distribution \
  sv2/channels-sv2 \
  sv2/parsers-sv2 \
  sv2/handlers-sv2 \
  sv2/extensions-sv2 \
  sv1 \
  stratum-core/stratum-translation \
  stratum-core
do
  echo "Checking $dir"
  (cd "$dir" && cargo semver-checks "$@")
done
