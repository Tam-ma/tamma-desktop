# Golden workflow and gateway revocation investigation

Investigated from 82983f3. The golden scenario polls the durable task inbox. Plan acceptance commits the decision and calls `Workflows::drive`. The background driver that opened the gate checks its rerun flag when returning "waiting", then drops its claim in a separate critical section. A competing driver can set the flag between these operations. Dropping the claim erases the flag and wakes the caller, which reads the waiting status. No driver remains to advance the accepted plan.

Historical macOS workspace failures stopped at `expect_closed` with “server sent op 5 instead of closing”. The test subscribed before opening two more sessions and issuing an orc.prompt. The LAN event loop can send a page of these setup events on its 350 ms tick. Receiving bytes after the revoke RPC returns does not establish when the gateway generated them.

## Reproduction on macOS

Built the integration test binaries from the base revision and ran three copies concurrently. Each golden binary ran all three scenarios with `--test-threads=3`. The gateway binary ran only `revocation_closes_live_sessions_and_stops_pushes --exact`. In 30 uninstrumented runs the golden suite passed 30 times and the gateway failed 5 times, each on an unexpected op 5.

To isolate the workflow interleaving, temporarily inserted a 200 ms delay at the start of the old drive guard's destructor. Under contention the publishing scenario accepted the plan at 6.37 s, began waiting for the first review at 6.56 s and timed out at 59 s. A read-only query during a stall showed stage index 2 (plan), status waiting, a resolved plan task and zero open bookmarks. That state precedes implementation and diff reviewer selection. The fix checks the flag and relinquishes the slot under one lock. A regression test exercises decisions on either side of the handoff and drops the previous guard after its successor takes ownership.

For revocation, temporarily delayed 500 ms immediately before the revoke RPC so the gateway could send its next event page. All 30 runs failed on op 5. In particular the setup command appends REMOTE.COMMAND.ACCEPTED before returning its receipt. Subscribing from the head after setup gave 30 passes with the same delay, still requiring the very next socket read to observe closure. Both diagnostic delays were removed before shipping.
