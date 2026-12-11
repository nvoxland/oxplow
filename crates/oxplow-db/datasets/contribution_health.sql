SELECT CAST(h.uri AS TEXT) AS uri, h.namespace, h.contribution, h.kind, h.state, h.reason, h.disabled_by, h.consecutive_failures,
       h.last_ok_at, h.last_error, h.mean_ms, h.next_due_at, h.updated_at,
       (SELECT count(*) FROM source('event_dead_letter') d
          JOIN source('event_log') e ON e.seq = d.event_seq
         WHERE d.state = 'pending'
           AND (d.consumer = h.uri
                OR EXISTS (SELECT 1 FROM json_each(e.subject) s WHERE s.value = h.uri))) AS dead_letters,
       ((h.next_due_at IS NULL OR h.next_due_at > strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
        AND NOT (h.kind = 'collector' AND h.state <> 'ok')) AS fresh
FROM (SELECT *, CAST(uri('oxplow/' || kind, kind, namespace || '/' || contribution) AS TEXT) AS uri
        FROM source('contribution_health')) h
