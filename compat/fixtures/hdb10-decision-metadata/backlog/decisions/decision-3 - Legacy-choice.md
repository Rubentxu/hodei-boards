---
id: decision-3
title: Legacy choice
date: '2026-01-01'
status: accepted
owner: platform-team
review:
  cadence: yearly
---

## Context

We need a primary database.

### Constraints

- Managed service only

## Decision

Use Postgres.

## Consequences

One more service to run.

## Revisit trigger

Write volume above what one primary can take.
