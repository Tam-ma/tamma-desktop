-- First-try pass rate per document type, from the event store.
--
-- Run against a copy of the daemon's database (never the live file):
--   sqlite3 -header -column copy.db < scripts/queries/document-first-try.sql
-- Limit to one workflow by replacing NULL in `scope` with its id ('wf-…').
--
-- A produced document "passed on the first try" when it validated with no repair turn:
-- DOCUMENT.VALIDATE.PASSED.repair_attempts = 0. One that never validated ends with a
-- WORKFLOW.LIFECYCLE.ESCALATED of outcome ValidationExhausted and counts as a miss. Each repair turn
-- is one WORKFLOW.LIFECYCLE.REPAIR_REQUESTED, which names the codes that sent the draft back.

WITH scope(workflow_id) AS (SELECT NULL),
passed AS (
    SELECT json_extract(e.payload, '$.document_type') AS document_type,
           json_extract(e.payload, '$.repair_attempts') AS repairs
    FROM dcb_events e, scope
    WHERE e.type = 'DOCUMENT.VALIDATE.PASSED'
      AND (scope.workflow_id IS NULL OR json_extract(e.payload, '$.workflow_id') = scope.workflow_id)
),
exhausted AS (
    SELECT json_extract(e.payload, '$.document_type') AS document_type
    FROM dcb_events e, scope
    WHERE e.type = 'WORKFLOW.LIFECYCLE.ESCALATED'
      AND json_extract(e.payload, '$.outcome') = 'ValidationExhausted'
      AND (scope.workflow_id IS NULL OR json_extract(e.payload, '$.workflow_id') = scope.workflow_id)
),
docs AS (
    SELECT document_type, repairs = 0 AS first_try, repairs FROM passed
    UNION ALL
    SELECT document_type, 0, NULL FROM exhausted
)
SELECT document_type,
       COUNT(*) AS documents,
       SUM(first_try) AS first_try,
       ROUND(100.0 * SUM(first_try) / COUNT(*), 1) AS first_try_pct,
       SUM(repairs) AS repair_turns
FROM docs
GROUP BY document_type
ORDER BY first_try_pct, document_type;

-- Which codes sent drafts back, per document type (one row per code per repair turn).
WITH scope(workflow_id) AS (SELECT NULL)
SELECT json_extract(e.payload, '$.document_type') AS document_type,
       code.value AS violation_code,
       COUNT(*) AS times,
       COUNT(DISTINCT json_extract(e.payload, '$.run_id') || '/' || json_extract(e.payload, '$.round')
             || '/' || json_extract(e.payload, '$.repair_attempt')) AS repair_turns
FROM dcb_events e, scope, json_each(json_extract(e.payload, '$.violation_codes')) AS code
WHERE e.type = 'WORKFLOW.LIFECYCLE.REPAIR_REQUESTED'
  AND (scope.workflow_id IS NULL OR json_extract(e.payload, '$.workflow_id') = scope.workflow_id)
GROUP BY document_type, violation_code
ORDER BY document_type, times DESC;
