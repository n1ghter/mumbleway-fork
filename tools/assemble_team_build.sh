#!/bin/bash
# Rebuilds team-build from scratch: upstream main, then every line of
# team-build.branches. Run inside a fork clone with origin = fork.
#   assemble_team_build.sh <list> <upstream_main_ref> [merged_branches_file]
# Leaves the result checked out as branch team-build-new; prints one line per
# step and stops at the first conflict, naming it. Exit 1 on conflict.
set -uo pipefail
list=$1; base=$2; merged=${3:-/dev/null}
git -c advice.detachedHead=false checkout -q -B team-build-new "$base" || exit 2
while read -r a b; do
  case "$a" in ''|'#'*) continue ;; esac
  if [ "$a" = pick ]; then
    if git cherry-pick -x --allow-empty "$b" >/dev/null 2>&1; then echo "ok    pick $b"
    else echo "CONFLICT pick $b: $(git diff --name-only --diff-filter=U | tr '\n' ' ')"; git cherry-pick --abort; exit 1; fi
    continue
  fi
  if grep -qxF "$a" "$merged"; then echo "skip  $a (merged upstream)"; continue; fi
  if ! git rev-parse -q --verify "origin/$a" >/dev/null; then echo "GONE  $a (no such branch)"; continue; fi
  if git merge-base --is-ancestor "origin/$a" HEAD; then echo "skip  $a (already contained)"; continue; fi
  if git merge -q --no-ff --no-edit -m "Merge branch '$a' into team-build" "origin/$a" >/dev/null 2>&1; then echo "ok    $a"
  else echo "CONFLICT $a: $(git diff --name-only --diff-filter=U | tr '\n' ' ')"; git merge --abort; exit 1; fi
done < "$list"
echo "assembled: $(git rev-parse --short HEAD)"
