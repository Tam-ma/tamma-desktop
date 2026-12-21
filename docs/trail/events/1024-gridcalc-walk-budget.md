---
schema: 1
kind: pr
pr: 1024
title: Give the gridcalc classification tests a generous walk budget
date: 2026-12-20
session: 461fc2d9-f28c-425e-b7b9-f47ac655f47e
agent: claude-code
---

## What happened
The gridcalc v0.1.54 classification tests failed now and then on a loaded Linux shard (#1008):
the classifier's walks and git reads share one deadline, ran out of it, and a line came out as
another action. The tests' shared context now gives every walk the test budget (600 s), the
setter other matcher tests already use.

## What we learned
A test that checks what a classification is must not depend on how fast the machine is. Any
test whose context walks the disk or reads git gives itself the test walk budget; only a test
about the deadline itself keeps the shipped one.

A red proof for a timing flake can't wait for the flake: setting the same helper's budget to zero
shows the tests take their time from that helper.
