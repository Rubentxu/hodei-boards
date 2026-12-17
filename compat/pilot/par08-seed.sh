#!/usr/bin/env bash
# Prepares the ephemeral Git repository every recorded PAR-08 case runs in.
#
# The Git directory lives outside the compared working tree (a separate git
# dir), so the instrument's regular-file capture never depends on Git's own
# objects, refs or index: those effects are observed by the Git channel.
set -eu

git init -q -b main --separate-git-dir=../gitdir .
git config user.name "HDB13 RA"
git config user.email "ra@example.invalid"
git config commit.gpgsign false

# Harness markers never belong to the observed repository.
printf 'FAIL_COMMIT\nMAKE_WORKTREE\n' > ../gitdir/info/exclude

# The pre-commit hook is part of the observed hooks channel.
cat > ../gitdir/hooks/pre-commit <<'HOOK'
#!/bin/sh
echo "pre-commit hook ran" >> hook.log
exit 0
HOOK
chmod +x ../gitdir/hooks/pre-commit

git add -A
git commit -q --no-verify -m "chore: baseline"

# A task that only exists in another branch: the cross-branch case reads it.
git checkout -q -b feature
cat > 'backlog/tasks/task-2 - Feature.md' <<'TASK'
---
id: TASK-2
title: Feature Task
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
---

## Description

Feature task.
TASK
git add -A
git commit -q --no-verify -m "chore: feature"
git checkout -q main

# A worktree outside the compared tree: only its Git metadata is observed.
if [ -f MAKE_WORKTREE ]; then
  git worktree add -q -b wt ../wt
fi
