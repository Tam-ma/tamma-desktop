---
schema: 1
kind: pr
pr: 1341
title: Cover decision and host rule precedence with tests
date: 2026-12-27
session: 655554d5-e248-4f45-b3a8-728cea24a06c
agent: antigravity
---

## What happened
Added tests-only rule-precedence coverage in `tamma-decide` (`evaluate_actions` across every level/dial pair and a three-action grid, plus `netscan::decide` when both approved and blocked lists match) and `tamma-workflows` (`net_hosts::tests::blocked_host_is_refused_after_prior_approval`). No production code changed.
