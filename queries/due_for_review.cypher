// Mastered concepts whose review interval has elapsed as of $now (UTC RFC 3339 with Z).
// Anchor is last_correct_at, falling back to mastered_at if last_correct_at is null;
// concepts with neither timestamp are ignored. Returns zero rows if $now is null.
// Ordered by overdue elapsed time descending, then c.id ascending on ties.
MATCH (c:Concept)
WHERE $now IS NOT NULL
  AND c.retired_at IS NULL
  AND c.status = 'mastered'
  AND c.review_interval_days IS NOT NULL
  AND c.review_interval_days >= 1
  AND (c.last_correct_at IS NOT NULL OR c.mastered_at IS NOT NULL)
WITH c,
     CASE
       WHEN c.last_correct_at IS NOT NULL
       THEN duration.inSeconds(c.last_correct_at, datetime($now)).seconds
       ELSE duration.inSeconds(c.mastered_at, datetime($now)).seconds
     END AS elapsed_secs
WITH c, elapsed_secs - c.review_interval_days * 86400 AS overdue_secs
WHERE overdue_secs >= 0
ORDER BY overdue_secs DESC, c.id ASC
RETURN c.id AS id,
       c.name AS name,
       c.status AS status,
       c.review_interval_days AS review_interval_days,
       c.last_correct_at AS last_correct_at,
       c.mastered_at AS mastered_at,
       c.dependents AS dependents
