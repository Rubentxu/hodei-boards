---
id: DRAFT-1
title: Draft One
status: Draft
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels:
  - alpha
dependencies:
  - TASK-1
# external approval
approval:
  origin:
    app: example-capture
  state: awaiting
  version: 1.10
  checks: [one, 'two']
  note: |
    title: text inside a value
    ---
reviewed: 2026-02-01
code: 007
ratio: 1.10
values: [one, 'two'] # keep flow style
external: &external {ratio: 1.10}
external_copy: *external
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Draft body keeps markers and link TASK-1.
<!-- SECTION:DESCRIPTION:END -->

## Extra Notes

Keep this section.
