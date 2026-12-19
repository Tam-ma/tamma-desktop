---
schema: 1
kind: pr
pr: 901
title: Drive favicon preconditions in visual_verify tests instead of racing Chrome
date: 2026-12-19
session: a8d95ee3-b907-4885-a193-6a1f7cfe2162
agent: claude-code
---

## What happened

Three headless-Chrome tests in `visual_verify.rs` failed intermittently on the
Windows full-workspace job, in four failures across four runs. There were two
races, and the product was not at fault.

First, Chrome sends its automatic `/favicon.ico` probe only while no icon is
declared and only some time after load, but pages added their icon on a fixed
150 ms timer. On a slow runner the timer won and the probe never happened.
Second, the backend treats a page as settled after 80 ms with nothing in
flight, then collects once. The same-turn spin page was network-quiet for about
80 ms, and Chrome's own favicon handling is quiet too, so collection could
happen before the 404 existed. Depending on timing the run passed with no
findings, or `/favicon.ico` was never requested.

## What we learned

Wait for the server to answer the request the scenario depends on, then run it,
and keep a `/__wait_path` request open until the scenario's icon is answered.
One helper, `icon_scenario_script`, now covers 12 timer pages, page 1 of the
two navigation cases and 18 spin pages. No sleeps were added and no assertion
was removed.

A symptom shows which race it is: if `/favicon.ico` is absent from the seen
list, the probe lost; if it was seen but nothing blocked, the settle won. The
fix could not be reproduced locally, even with CPU load, so only Windows CI
runs can confirm it. That gap is why #902 followed.
