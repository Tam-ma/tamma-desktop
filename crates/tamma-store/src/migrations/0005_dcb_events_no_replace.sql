-- History stays append-only even under REPLACE conflict resolution. `INSERT OR REPLACE`,
-- `REPLACE INTO` and `UPDATE OR REPLACE` delete a conflicting row without firing DELETE
-- triggers unless the connection enables `recursive_triggers`, so 0001's guards alone let
-- a committed event be swapped for a new one. BEFORE triggers run ahead of conflict
-- resolution on every connection, so refusing any insert that collides with a committed key
-- closes that path whatever the PRAGMAs (an upsert or OR IGNORE now fails loudly as well).
-- `UPDATE OR REPLACE` is already refused by 0001's BEFORE UPDATE triggers.
--
-- An appended event leaves `seq` to AUTOINCREMENT, so NEW.seq is never a committed seq; the
-- two probes are a rowid lookup and the event_id unique index.
CREATE TRIGGER dcb_events_no_replace BEFORE INSERT ON dcb_events
WHEN EXISTS (SELECT 1 FROM dcb_events WHERE seq = NEW.seq)
  OR EXISTS (SELECT 1 FROM dcb_events WHERE event_id = NEW.event_id)
BEGIN SELECT RAISE(ABORT, 'dcb_events is append-only'); END;

CREATE TRIGGER dcb_event_tags_no_replace BEFORE INSERT ON dcb_event_tags
WHEN EXISTS (
    SELECT 1 FROM dcb_event_tags
    WHERE seq = NEW.seq AND tag_key = NEW.tag_key AND tag_value = NEW.tag_value
)
BEGIN SELECT RAISE(ABORT, 'dcb_event_tags is append-only'); END;
