#!/usr/bin/env bash
# Prepares the ephemeral Git repository every recorded PAR-07 case runs in.
#
# The Git directory lives outside the compared working tree (a separate git
# dir), so the instrument's regular-file capture never depends on Git's own
# objects, refs or index: those effects are observed by the Git channel.
set -eu

git init -q -b main --separate-git-dir=../gitdir .
git config user.name "HDB12 RA"
git config user.email "ra@example.invalid"
git config commit.gpgsign false

# Harness markers never belong to the observed repository.
printf 'FAIL_COMMIT\nMAKE_WORKTREE\ncallback.log\nhook.log\n' > ../gitdir/info/exclude

# The pre-commit hook refuses the commit only when a case asks for it.
cat > ../gitdir/hooks/pre-commit <<'HOOK'
#!/bin/sh
if [ -f FAIL_COMMIT ]; then
  echo "pre-commit hook refuses the commit" >&2
  exit 1
fi
echo "pre-commit hook ran" >> hook.log
exit 0
HOOK
chmod +x ../gitdir/hooks/pre-commit

git add -A
git commit -q --no-verify -m "chore: baseline"

# A worktree outside the compared tree: only its Git metadata is observed.
if [ -f MAKE_WORKTREE ]; then
  git worktree add -q -b wt ../wt
fi
