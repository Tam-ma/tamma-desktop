-- History stays append-only even under REPLACE conflict resolution, and nothing can be
-- inserted into its past. `INSERT OR REPLACE`, `REPLACE INTO` and `UPDATE OR REPLACE`
-- delete a conflicting row without firing DELETE triggers unless the connection enables
-- `recursive_triggers`, so 0001's guards alone let a committed event be swapped for a new
-- one. BEFORE triggers run ahead of conflict resolution on every connection, whatever its
-- PRAGMAs, so these refuse the insert itself (an upsert or OR IGNORE now fails loudly too).
-- `UPDATE OR REPLACE` is already refused by 0001's BEFORE UPDATE triggers.
--
-- dcb_events: an event may reuse no committed event_id, and an explicit seq must lie above
-- the head, so neither a committed seq nor a gap below the head can be filled. An appended
-- event leaves seq to AUTOINCREMENT (omitted or NULL), which a BEFORE INSERT trigger sees as
-- -1, so the append path passes. The probes are the event_id unique index and max(seq) off
-- the rowid b-tree.
CREATE TRIGGER dcb_events_no_replace BEFORE INSERT ON dcb_events
WHEN EXISTS (SELECT 1 FROM dcb_events WHERE event_id = NEW.event_id)
  OR (NEW.seq > 0 AND NEW.seq <= (SELECT max(seq) FROM dcb_events))
BEGIN SELECT RAISE(ABORT, 'dcb_events is append-only'); END;

-- dcb_event_tags: a tag may only be added to the head event, which is how the append path
-- tags each event straight after inserting it, and never twice. SQLite cannot tell a later
-- transaction from the one that appended the head, so a later transaction can still add a
-- new tag to the head event until the next event is appended; every earlier event's tags
-- are fixed.
CREATE TRIGGER dcb_event_tags_no_replace BEFORE INSERT ON dcb_event_tags
WHEN NEW.seq IS NOT (SELECT max(seq) FROM dcb_events)
  OR EXISTS (
    SELECT 1 FROM dcb_event_tags
    WHERE seq = NEW.seq AND tag_key = NEW.tag_key AND tag_value = NEW.tag_value
)
BEGIN SELECT RAISE(ABORT, 'dcb_event_tags is append-only'); END;
