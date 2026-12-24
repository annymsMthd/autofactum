UPDATE workflow_runs AS run
SET next_event_sequence = observed.next_sequence
FROM (
    SELECT workflow_run.id,
           GREATEST(
               workflow_run.next_event_sequence,
               COALESCE(MAX(event.sequence), 0) + 1
           ) AS next_sequence
    FROM workflow_runs AS workflow_run
    LEFT JOIN run_events AS event ON event.run_id = workflow_run.id
    GROUP BY workflow_run.id
) AS observed
WHERE run.id = observed.id
  AND run.next_event_sequence <> observed.next_sequence;
