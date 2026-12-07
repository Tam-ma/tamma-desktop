-- First-try pass rate per document type, from the event store.
--
-- Run against a copy of the daemon's database (never the live file):
--   sqlite3 -header -column copy.db < scripts/queries/document-first-try.sql
-- One workflow only: set the one parameter both queries read.
--   sqlite3 -header -column -cmd ".parameter set :workflow_id \"'wf-…'\"" copy.db < scripts/queries/document-first-try.sql
-- Unset, :workflow_id is NULL and every workflow counts.
--
-- A document is one validated draft (DOCUMENT.VALIDATE.PASSED). It passed on the first try when
-- its stage run asked for no repair since the run's previous pass. Each repair turn is one
-- WORKFLOW.LIFECYCLE.REPAIR_REQUESTED, which names the codes that sent the draft back.
--
-- A run that ran out of repairs ends with WORKFLOW.LIFECYCLE.ESCALATED, outcome
-- ValidationExhausted. When the person retries and the run then passes, that is one document,
-- not first try, with every repair turn before and after the retry. A run that never passes
-- after its last exhaustion counts as one document that missed.
--
-- PASSED carries run_id and round since 2026-12; an older pass has neither. Its repair count is
-- then its own repair_attempts, and an exhaustion before it is not folded in.

WITH ev AS (
    SELECT e.seq, e.type, e.payload,
           json_extract(e.payload, '$.run_id') AS run_id
    FROM dcb_events e
    WHERE e.type IN ('DOCUMENT.VALIDATE.PASSED',
                     'WORKFLOW.LIFECYCLE.REPAIR_REQUESTED',
                     'WORKFLOW.LIFECYCLE.ESCALATED')
      AND (:workflow_id IS NULL OR json_extract(e.payload, '$.workflow_id') = :workflow_id)
),
passed AS (
    SELECT seq, run_id,
           json_extract(payload, '$.document_type') AS document_type,
           json_extract(payload, '$.repair_attempts') AS repair_attempts,
           -- The run's previous pass: this document's turns come after it.
           COALESCE((SELECT MAX(q.seq) FROM ev q
                     WHERE q.type = 'DOCUMENT.VALIDATE.PASSED' AND q.run_id = ev.run_id
                       AND q.seq < ev.seq), 0) AS after_seq
    FROM ev
    WHERE type = 'DOCUMENT.VALIDATE.PASSED'
),
repairs AS (
    SELECT seq, run_id FROM ev WHERE type = 'WORKFLOW.LIFECYCLE.REPAIR_REQUESTED'
),
exhausted AS (
    SELECT seq, run_id, json_extract(payload, '$.document_type') AS document_type
    FROM ev
    WHERE type = 'WORKFLOW.LIFECYCLE.ESCALATED'
      AND json_extract(payload, '$.outcome') = 'ValidationExhausted'
),
docs AS (
    SELECT p.document_type,
           CASE WHEN p.run_id IS NULL THEN p.repair_attempts
                ELSE (SELECT COUNT(*) FROM repairs r
                      WHERE r.run_id = p.run_id AND r.seq > p.after_seq AND r.seq < p.seq)
           END AS repair_turns,
           CASE WHEN p.run_id IS NULL THEN p.repair_attempts = 0
                ELSE NOT EXISTS (SELECT 1 FROM repairs r
                                 WHERE r.run_id = p.run_id AND r.seq > p.after_seq AND r.seq < p.seq)
                     AND NOT EXISTS (SELECT 1 FROM exhausted x
                                     WHERE x.run_id = p.run_id AND x.seq > p.after_seq AND x.seq < p.seq)
           END AS first_try
    FROM passed p
    UNION ALL
    -- A run's last exhaustion, when no pass came after it.
    SELECT x.document_type,
           (SELECT COUNT(*) FROM repairs r
            WHERE r.run_id = x.run_id AND r.seq < x.seq
              AND r.seq > COALESCE((SELECT MAX(p.seq) FROM passed p
                                    WHERE p.run_id = x.run_id AND p.seq < x.seq), 0)),
           0
    FROM exhausted x
    WHERE NOT EXISTS (SELECT 1 FROM passed p WHERE p.run_id = x.run_id AND p.seq > x.seq)
      AND x.seq = (SELECT MAX(y.seq) FROM exhausted y WHERE y.run_id = x.run_id)
)
SELECT document_type,
       COUNT(*) AS documents,
       SUM(first_try) AS first_try,
       ROUND(100.0 * SUM(first_try) / COUNT(*), 1) AS first_try_pct,
       SUM(repair_turns) AS repair_turns
FROM docs
GROUP BY document_type
ORDER BY first_try_pct, document_type;

-- Which codes sent drafts back, per document type (one row per code per repair turn).
SELECT json_extract(e.payload, '$.document_type') AS document_type,
       code.value AS violation_code,
       COUNT(*) AS times,
       COUNT(DISTINCT json_extract(e.payload, '$.run_id') || '/' || json_extract(e.payload, '$.round')
             || '/' || json_extract(e.payload, '$.repair_attempt')) AS repair_turns
FROM dcb_events e, json_each(json_extract(e.payload, '$.violation_codes')) AS code
WHERE e.type = 'WORKFLOW.LIFECYCLE.REPAIR_REQUESTED'
  AND (:workflow_id IS NULL OR json_extract(e.payload, '$.workflow_id') = :workflow_id)
GROUP BY document_type, violation_code
ORDER BY document_type, times DESC;
